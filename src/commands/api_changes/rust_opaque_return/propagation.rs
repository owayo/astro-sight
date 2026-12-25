//! 変化した名前を、それを参照する宣言へ伝える。
//!
//! 変化は、名前を参照する宣言に届き、届いた宣言の名前の変化になって、さらに伝わる。大きい crate では 1 つの変化が
//! 数十万の参照に、有る条件の組み合わせごとに届くので、名前と有る条件を番号にし、条件の組の結果と、宣言ごとに
//! 決まるもの (変化の種類・変化に入れる名前とその可視範囲) は 1 度だけ求める (Issue #863)。変化は、同じ名前と条件の
//! 分岐を合わせながら増えるだけなので、伝える順で結果は変わらない。

use super::*;

/// 名前の番号。
type Name = u32;
/// 有る条件の番号。
type Condition = u32;
/// 条件の無い (どの設定でも有る) ことの番号。
const ALWAYS: Condition = 0;

/// 旧新の版の、名前とそれを参照する宣言。
pub(super) struct Graph<'s> {
    names: HashMap<&'s str, Name>,
    spelled: Vec<&'s str>,
    /// 名前ごとの、それを参照する宣言。
    references: Vec<Vec<Reference>>,
    declarations: Vec<Node<'s>>,
    /// use 宣言に名前の変化が届いたときに変化に入れる名前 ([`Reference::routed`] の範囲ごと)。
    routed: Vec<Target<'s>>,
    /// module の範囲の印ごとの、子の module の範囲の印 (Issue #381)。宣言は自分の module の範囲の印だけを参照する
    /// ので、範囲の印の変化を子孫の範囲の印へ伝える。
    scope_children: HashMap<Name, Vec<Name>>,
    conditions: std::cell::RefCell<Conditions>,
}

/// 名前を参照する宣言 1 つ。
struct Reference {
    declaration: u32,
    /// 名前が [`Declaration::path_only`] にある。
    path_only: bool,
    /// 名前が [`Declaration::local_names`] にある。
    local: bool,
    /// use 宣言なら、この名前の変化が届いたときに変化に入れる名前の、[`Graph::routed`] の範囲。
    routed: Option<std::ops::Range<u32>>,
}

/// 変化の届く宣言。
struct Node<'s> {
    declaration: &'s Declaration,
    conditions: Condition,
    /// 変化が届いたときの、変化の種類 ([`Dependents::reached`])。
    functions: Functions,
    macros: MacroReach<'s>,
    /// 変化が届いたときに変化に入れる名前。use 宣言は、届いた名前ごとに決まるので空 ([`Reference::routed`])。
    names: Vec<Target<'s>>,
}

/// 変化に入れる名前と、その可視範囲 ([`Declaration::name_scope`])。
type Target<'s> = (Name, Option<&'s [String]>);

/// 伝えた変化。
pub(super) struct Propagated {
    pub(super) changes: ChangedNames,
    /// 意味の変わった項目 (`mod` でない宣言の、印でない名前) の有る条件。
    pub(super) items: Vec<Rc<[AvailabilityAttr]>>,
}

/// 有る条件の番号と、2 つの条件の組の結果。
struct Conditions {
    ids: HashMap<Rc<[AvailabilityAttr]>, Condition>,
    all: Vec<Rc<[AvailabilityAttr]>>,
    exclusive: HashMap<(Condition, Condition), bool>,
    conjunctions: HashMap<(Condition, Condition), Condition>,
}

impl Conditions {
    fn new() -> Self {
        let mut conditions = Self {
            ids: HashMap::new(),
            all: Vec::new(),
            exclusive: HashMap::new(),
            conjunctions: HashMap::new(),
        };
        conditions.id(&[]);
        conditions
    }

    fn id(&mut self, conditions: &[AvailabilityAttr]) -> Condition {
        if let Some(&id) = self.ids.get(conditions) {
            return id;
        }
        let id = self.all.len() as Condition;
        let conditions: Rc<[AvailabilityAttr]> = conditions.into();
        self.all.push(conditions.clone());
        self.ids.insert(conditions, id);
        id
    }

    /// 宣言の条件 `declaration` と変化の条件 `change` が、同時に成り立つ設定が無いか。
    fn exclusive(&mut self, declaration: Condition, change: Condition) -> bool {
        if declaration == ALWAYS && change == ALWAYS {
            return false;
        }
        let all = &self.all;
        *self
            .exclusive
            .entry((declaration, change))
            .or_insert_with(|| {
                let combined: Vec<_> = all[declaration as usize]
                    .iter()
                    .chain(all[change as usize].iter())
                    .cloned()
                    .collect();
                super::super::rust_availability::unsatisfiable(&combined)
            })
    }

    /// 両方が成り立つ条件 ([`conjunction`])。
    fn conjunction(&mut self, declaration: Condition, change: Condition) -> Condition {
        if declaration == ALWAYS || change == ALWAYS {
            return declaration.max(change);
        }
        if let Some(&known) = self.conjunctions.get(&(declaration, change)) {
            return known;
        }
        let both = conjunction(&self.all[declaration as usize], &self.all[change as usize]);
        let id = self.id(&both);
        self.conjunctions.insert((declaration, change), id);
        id
    }
}

/// 宣言に届いて伝え終えた変化 (有る条件と、生成項目にまで広げるか)。
#[derive(Clone, Default)]
struct Settled {
    /// 番号の小さい変化のビット。
    few: u64,
    more: Vec<u32>,
}

impl Settled {
    fn number(conditions: Condition, item_macros: bool) -> u32 {
        conditions * 2 + u32::from(item_macros)
    }

    fn contains(&self, change: u32) -> bool {
        match 1u64.checked_shl(change) {
            Some(bit) => self.few & bit != 0,
            None => self.more.contains(&change),
        }
    }

    fn insert(&mut self, change: u32) {
        match 1u64.checked_shl(change) {
            Some(bit) => self.few |= bit,
            None => self.more.push(change),
        }
    }
}

/// 伝える途中の、名前の変化の分岐 ([`Branch`])。
#[derive(Clone)]
struct Reaching {
    conditions: Condition,
    item_macros: bool,
    functions: Functions,
    within: Option<BTreeSet<Vec<String>>>,
    /// 伝える順番を待っているか。
    queued: bool,
}

/// 名前ごとの分岐と、伝える順番を待つ分岐。
struct Pending {
    branches: Vec<Vec<Reaching>>,
    queue: VecDeque<(Name, usize)>,
}

impl Pending {
    /// 名前 `name` の変化を覚える ([`remember_within`])。新しい分岐か、届く範囲の広がった分岐を待ち行列に入れる。
    fn remember(
        &mut self,
        name: Name,
        conditions: Condition,
        functions: &Functions,
        within: Option<&[String]>,
        item_macros: bool,
    ) {
        let branches = &mut self.branches[name as usize];
        let known = branches
            .iter()
            .position(|known| known.conditions == conditions && known.item_macros == item_macros);
        let index = known.unwrap_or(branches.len());
        if known.is_some() {
            let known = &mut branches[index];
            let mut widened = false;
            if known.functions != *functions {
                let merged = known.functions.merge(functions);
                widened |= merged != known.functions;
                known.functions = merged;
            }
            match (&mut known.within, within) {
                (Some(scopes), Some(scope)) if !scopes.contains(scope) => {
                    scopes.insert(scope.to_vec());
                    widened = true;
                }
                (known @ Some(_), None) => {
                    *known = None;
                    widened = true;
                }
                _ => {}
            }
            if !widened || known.queued {
                return;
            }
            known.queued = true;
        } else {
            branches.push(Reaching {
                conditions,
                item_macros,
                functions: functions.clone(),
                within: within.map(|scope| BTreeSet::from([scope.to_vec()])),
                queued: true,
            });
        }
        self.queue.push_back((name, index));
    }
}

impl<'s> Graph<'s> {
    pub(super) fn new(dependents: &Dependents<'s>) -> Self {
        let mut graph = Self {
            names: HashMap::new(),
            spelled: Vec::new(),
            references: Vec::new(),
            declarations: Vec::new(),
            routed: Vec::new(),
            scope_children: HashMap::new(),
            conditions: std::cell::RefCell::new(Conditions::new()),
        };
        for (path, declaration) in dependents.declarations() {
            graph.add(dependents, path, declaration);
        }
        for (parent, children) in &dependents.scope_children {
            let parent = graph.name(parent);
            let children = children.iter().map(|child| graph.name(child)).collect();
            graph.scope_children.insert(parent, children);
        }
        graph
    }

    fn name(&mut self, name: &'s str) -> Name {
        *self.names.entry(name).or_insert_with(|| {
            self.spelled.push(name);
            self.references.push(Vec::new());
            (self.spelled.len() - 1) as Name
        })
    }

    fn add(&mut self, dependents: &Dependents<'s>, path: &str, declaration: &'s Declaration) {
        let index = self.declarations.len() as u32;
        // 型が本体に依存しない関数は、宣言の分の参照だけで変化を受ける (Issue #682)。
        let body = dependents
            .stable(path, declaration)
            .is_none()
            .then_some(&declaration.body_references);
        for name in declaration
            .references
            .iter()
            .chain(body.into_iter().flatten())
        {
            let id = self.name(name);
            let routed = declaration.imports.is_some().then(|| {
                let start = self.routed.len() as u32;
                for target in reached_names(declaration, name) {
                    let target = self.target(declaration, target);
                    self.routed.extend(target);
                }
                start..self.routed.len() as u32
            });
            self.references[id as usize].push(Reference {
                declaration: index,
                path_only: declaration.path_only.contains(name),
                local: declaration.local_names.contains(name),
                routed,
            });
        }
        let names = if declaration.imports.is_some() {
            Vec::new()
        } else {
            declaration
                .names()
                .filter_map(|name| self.target(declaration, name))
                .collect()
        };
        let conditions = self.conditions.get_mut().id(&declaration.conditions);
        self.declarations.push(Node {
            declaration,
            conditions,
            functions: dependents.reached(path, declaration),
            macros: dependents.macro_reach(declaration),
            names,
        });
    }

    /// 宣言 `declaration` の名前 `name` の番号と可視範囲 (変化にしない名前なら None)。
    fn target(&mut self, declaration: &'s Declaration, name: &'s str) -> Option<Target<'s>> {
        (!unnamed(name)).then(|| (self.name(name), declaration.name_scope(name)))
    }

    /// 変化 `changes` を、参照する宣言へ伝える。届いた宣言の名前は、宣言の有る条件と届いた変化の条件の両方が
    /// 成り立つ条件 ([`conjunction`]) で変わる: 条件の付いた変化 (cfg の付いた auto trait の impl など) が、条件の無い
    /// 宣言 (自身の名前を参照する型の宣言や再公開) を経ても全ての設定の変化に広がらない (Issue #687)。届いた use
    /// 宣言の束縛名は、束縛を名指せる module の範囲 ([`Imports::within`]) の宣言にだけ届ける (Issue #697)。
    pub(super) fn propagate(&self, changes: ChangedNames) -> Propagated {
        let mut conditions = self.conditions.borrow_mut();
        let mut pending = Pending {
            branches: vec![Vec::new(); self.spelled.len()],
            queue: VecDeque::new(),
        };
        // どの宣言にも現れない名前は、伝わらない。
        let mut propagated = ChangedNames::new();
        for (name, branches) in changes {
            let Some(&id) = self.names.get(name.as_str()) else {
                propagated.insert(name, branches);
                continue;
            };
            for branch in branches {
                pending
                    .queue
                    .push_back((id, pending.branches[id as usize].len()));
                pending.branches[id as usize].push(Reaching {
                    conditions: conditions.id(&branch.conditions),
                    item_macros: branch.item_macros,
                    functions: branch.functions,
                    within: branch.within,
                    queued: true,
                });
            }
        }
        let mut items: BTreeSet<Condition> = BTreeSet::new();
        // use 宣言でなければ、同じ変化がほかの名前から届いても、変化に入れる名前は同じ。
        let mut settled = vec![Settled::default(); self.declarations.len()];
        while let Some((name, index)) = pending.queue.pop_front() {
            let branch = &mut pending.branches[name as usize][index];
            branch.queued = false;
            let branch = branch.clone();
            // module の範囲の印の変化は、子の module の範囲にも及ぶ (Issue #381)。
            for &child in self.scope_children.get(&name).into_iter().flatten() {
                pending.remember(
                    child,
                    branch.conditions,
                    &branch.functions,
                    None,
                    branch.item_macros,
                );
            }
            let change = Settled::number(branch.conditions, branch.item_macros);
            for reference in &self.references[name as usize] {
                let settled = &mut settled[reference.declaration as usize];
                if settled.contains(change) {
                    continue;
                }
                let node = &self.declarations[reference.declaration as usize];
                if !branch.reaches(node.declaration, reference) {
                    continue;
                }
                let names = match &reference.routed {
                    Some(range) => &self.routed[range.start as usize..range.end as usize],
                    None => {
                        settled.insert(change);
                        node.names.as_slice()
                    }
                };
                if conditions.exclusive(node.conditions, branch.conditions) {
                    continue;
                }
                let both = conditions.conjunction(node.conditions, branch.conditions);
                if !node.declaration.module
                    && names
                        .iter()
                        .any(|(name, _)| !self.spelled[*name as usize].starts_with('@'))
                {
                    items.insert(both);
                }
                // 束縛の可視範囲を、参照する側への伝播にも引き継ぐ。
                let macros = if branch.item_macros {
                    node.macros
                } else {
                    MacroReach::None
                };
                for &(name, within) in names {
                    macros.each(within, |within, item_macros| {
                        pending.remember(name, both, &node.functions, within, item_macros);
                    });
                }
            }
        }
        for (name, branches) in pending.branches.into_iter().enumerate() {
            if !branches.is_empty() {
                let branches = branches.into_iter().map(|branch| Branch {
                    conditions: conditions.all[branch.conditions as usize].clone(),
                    functions: branch.functions,
                    within: branch.within,
                    item_macros: branch.item_macros,
                });
                propagated.insert(self.spelled[name].to_owned(), branches.collect());
            }
        }
        Propagated {
            changes: propagated,
            items: items
                .into_iter()
                .map(|id| conditions.all[id as usize].clone())
                .collect(),
        }
    }
}

impl Reaching {
    /// この分岐の変化が、名前を `reference` の形で参照する宣言 `declaration` に届くか (有る条件は見ない)。
    fn reaches(&self, declaration: &Declaration, reference: &Reference) -> bool {
        (self.item_macros || declaration.name != ITEM_MACROS)
            // 可視範囲が分かる束縛の変化は、範囲と子孫の外の宣言に届かない。
            && within_reaches(self.within.as_ref(), declaration.place.as_deref())
            && (self.functions == Functions::No || !reference.path_only)
            // 局所の値の束縛だけの名前には、局所の束縛を経ずに済む変化は届かない (Issue #682)。
            && !(reference.local
                && self.functions.bypasses(
                    declaration
                        .function
                        .as_ref()
                        .and_then(|place| place.module.as_deref()),
                ))
    }
}
