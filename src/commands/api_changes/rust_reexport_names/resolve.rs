//! 設定ごとの名前解決 (Issue #306・#318)。
//!
//! cfg の原子の真偽の組み合わせ (設定) 1 つについて、比べる名前の依存の範囲の (module, 名前) の束縛を、
//! 名前空間ごとに「未確定・無い・解けた (先と見える範囲)・曖昧・決められない」で求める (rustc の import の
//! 解決と同じく、未確定の named の取り込みがある名前空間では glob の結果を確定させない)。
//!
//! - 宣言と named の取り込み (explicit) が名前を作れば、それが束縛になる (glob を隠す)
//! - explicit が無ければ、glob の先の束縛のうち取り込む module から見えるものを持ち込む。同じ先は見える
//!   範囲を合わせ、違う先は曖昧にする。外部 crate・決められない先の glob、名前を列挙できない項目があれば
//!   決められない
//! - named の取り込みは rustc と同じく、取り込む module から見える先の束縛だけを引き、解いている途中の
//!   取り込み自身を先の候補に数えない。先が決まらなくても、取り込む module から見える束縛を作り得るもの
//!   (たどった先が束縛の元 (宣言・外部 crate・決められないもの) に着くもの) が無ければ、その名前空間には
//!   何も作らない (Issue #705)
//! - 一要素の取り込み (`use serde;`) は名前空間ごとに解く。2018 以降は、型の名前空間の名前を宣言・named の
//!   取り込みが作り得なければ extern prelude の crate (crate root の `extern crate` と manifest の依存) を
//!   指す (glob が違うものを持ち込めば rustc は曖昧さのエラーにする)。経路の先頭の名前も同じ。manifest を
//!   読めなければ、rustc がビルドできる取り込みに求めること (どれかの名前空間で解け、そのどれかは取り込みの
//!   見える範囲で再公開できる) から決める。マクロの名前空間は、写していない textual scope の `macro_rules!`
//!   を指し得るなら決められず、どの名前空間にも解けなければ写していないスコープ (std の prelude など) の
//!   名前なので決められない
//! - 取り込みが作る束縛の見える範囲は、取り込みと先の束縛の狭いほう (外部の項目の束縛も同じ)
//! - 決まるものを繰り返し決め、進まなくなったら、glob だけで回る循環を最小不動点で閉じる (先の決まった
//!   束縛を、循環の中で見える範囲を狭めながら持ち込む)。それでも残る named の取り込みは、その取り込みを
//!   数えない入れ子の解決で先を求める (循環の外の glob が名前を持ち込むもの)。入れ子の中では、rustc と
//!   同じく、未確定の取り込みの名前の glob の束縛を glob の取り込み先へ伝えない。入れ子の解決の仕事には
//!   版ごとの上限があり、超えれば残りの取り込みの先は決められないままにする
//! - module に公開の経路で届くかは、その module を型の名前空間で `pub` に束縛する (module, 名前) から、
//!   正に伝わる最小不動点で求める (確かに届く・届き得る)。名前を列挙できない項目 (マクロ) がその module の
//!   名前を字面に持てば、届き得るとする
//! - 名前を列挙できない項目や場所の分からない module のために決められない名前は、取り込みの作る名前と分けて
//!   [`State::Opaque`] にする (宣言の変化は宣言の報告に任せる)
//! - 束縛を決められない (曖昧な) 名前も、`pub` の束縛を作り得るもの (たどった先が `pub` の束縛の元に着く
//!   もの) が無ければ、crate の外から使えない

use super::super::rust_cfg_predicate::Predicate;
use super::super::rust_dependencies::exports::{Glob, ProviderKind, narrower};
use super::index::{Entry, Index, Key, NAMESPACES, Place, visible};
use crate::engine::rust_edition::RustEdition;
use crate::engine::rust_use_tree::UsePathOrigin;
use std::collections::{BTreeMap, HashMap, HashSet};

/// 束縛の先。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum Target {
    /// module (crate root からの経路)。
    Module(Vec<String>),
    /// module でない宣言 (宣言した module, 名前, 名前を作るもの)。
    Item(Vec<String>, String, Entry),
    /// 外部 crate の項目 (経路)。
    External(Vec<String>),
}

/// 名前を作ったもの。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Via {
    /// 宣言か named の取り込み・`extern crate`。
    Entry(Entry),
    /// glob (スコープの添字, glob の添字)。
    Glob(usize, usize),
}

/// 解けた束縛。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Binding {
    pub(super) target: Target,
    /// 見える範囲 (`pub` は None)。
    pub(super) scope: Option<Vec<String>>,
    pub(super) via: Via,
    /// 取り込み (named・glob) で作った名前か (宣言なら偽)。
    pub(super) imported: bool,
}

/// 名前空間の束縛の状態。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum State {
    Pending,
    Absent,
    Resolved(Binding),
    Ambiguous,
    Unknown,
    /// 束縛を決められないが、`pub` ではない (非公開の取り込みの、外部 crate・決められない先)。
    Hidden,
    /// 名前を列挙できない項目 (マクロ) か、場所の分からない module のために決められない (取り込みではない)。
    Opaque,
    /// 外部 crate の項目 (経路) を、その項目がこの名前空間に有れば束縛する (見える範囲)。旧新で同じなら同じ。
    Foreign(Vec<String>, Option<Vec<String>>),
}

/// module の公開の到達性を決めるもの。
#[derive(Clone, Default)]
pub(super) struct Binders {
    /// module → それを型の名前空間で束縛し得る (module, 名前)。
    pub(super) keys: HashMap<Vec<String>, Vec<Key>>,
    /// module → それを公開し得る、名前を列挙できない項目 (module, スコープの添字, 添字)。
    pub(super) opaque: HashMap<Vec<String>, Vec<Place>>,
}

/// 設定ごとに評価する、比べる範囲の条件 (旧新で原子を共有する)。
#[derive(Default)]
pub(super) struct Conditions {
    /// (module, スコープの添字) → 置き場に着く条件 (OR。読めない節は None)。
    pub(super) placed: HashMap<(Vec<String>, usize), Vec<Option<Predicate>>>,
    /// (module, スコープの添字, 種類 (0: 名前を作るもの, 1: glob, 2: 列挙できない項目, 3: `#[macro_export]`),
    /// 添字) → 自身の有る条件。
    pub(super) own: HashMap<(Vec<String>, usize, u8, usize), Option<Predicate>>,
    /// module → 中身を決められない条件 (場所の分からない宣言、読めない置き場。OR)。
    pub(super) uncertain: HashMap<Vec<String>, Vec<Option<Predicate>>>,
}

/// 3 値の AND。
fn and(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    }
}

/// 3 値の OR (節の並び)。
fn any(clauses: &[Option<Predicate>], config: u64) -> Option<bool> {
    let mut result = Some(false);
    for clause in clauses {
        match clause {
            Some(predicate) if predicate.holds(config) => return Some(true),
            Some(_) => {}
            None => result = None,
        }
    }
    result
}

/// module に公開の経路で届くか (確かに届く, 届き得る)。
type Reach = (bool, bool);

/// 経路の module の部分を解いた結果。
enum ModuleOf {
    Module(Vec<String>),
    /// 外部 crate の module (別名を解いた経路。同じ字面の別名でも先が違えば違う)。
    External(Vec<String>),
    Pending,
    Unknown,
}

/// named の取り込みの先。
#[derive(Clone)]
enum Import {
    Bound(Target, Option<Vec<String>>),
    /// 外部 crate の項目 (経路) の、名前空間の分からない束縛 (と見える範囲)。
    Foreign(Vec<String>, Option<Vec<String>>),
    /// この名前空間には名前を作らない。
    Missing,
    Pending,
    Unknown,
    /// 束縛を決められないが、`pub` ではない (先が `pub` の束縛を作り得ない)。
    Hidden,
}

/// 解いている named の取り込み ((module, 名前), 名前を作るもの)。
type Importer<'k> = (&'k Key, Entry);

/// 循環を閉じるときに足す持ち込み ((名前, 名前空間), 先, 見える範囲, glob)。
type CandidateUpdate = ((Key, usize), Target, Option<Vec<String>>, Via);

/// 循環を閉じるときに足す外部の項目 ((名前, 名前空間), 経路, 見える範囲)。
type ForeignUpdate = ((Key, usize), Vec<String>, Option<Vec<String>>);

/// glob だけで回る循環を閉じるための、未確定の名前空間の中身。
struct Soft {
    candidates: BTreeMap<Target, (Option<Vec<String>>, Via)>,
    /// 名前空間の分からない外部の項目 (経路 → 見える範囲)。
    foreign: BTreeMap<Vec<String>, Option<Vec<String>>>,
    unknown: bool,
    /// 決められない持ち込みがあるが、どれも `pub` にならない。
    hidden: bool,
    /// 名前を列挙できない項目がこの名前を作り得る。
    opaque: bool,
    ambiguous: bool,
    /// 未確定の持ち込み元 (先の (module, 名前), glob の見える範囲, glob)。
    sources: Vec<(Key, Option<Vec<String>>, Via)>,
}

/// 1 つの版の、1 つの設定の名前解決。
pub(super) struct Resolver<'a, 'p> {
    index: &'a Index<'p>,
    conditions: &'a Conditions,
    keys: &'a [Key],
    binders: &'a Binders,
    config: u64,
    states: HashMap<Key, [State; 3]>,
    reach: HashMap<Vec<String>, Reach>,
    /// 先の候補に数えない named の取り込み (入れ子の解決で、その取り込みの先を求めているもの)。
    ignored: Option<(Key, Entry)>,
    /// 入れ子の解決で、無視した取り込みの (module, 名前) の名前空間のうち、入れ子にしたとき未確定だったもの。
    /// その名前の glob の束縛は、glob の取り込み先へ伝えない。
    gate: [bool; 3],
    /// 入れ子の解決の仕事の上限を超えた (進まなくなったとはみなさない)。
    over: bool,
    /// 入れ子の解決で決めた named の取り込みの先 ((module, 名前), 名前を作るもの, 名前空間)。
    decided: HashMap<(Key, Entry, usize), Import>,
}

impl<'a, 'p> Resolver<'a, 'p> {
    /// 版 `index` の設定 `config` で、`keys` (依存の先から並べたもの) を解き、`binders` の module の公開の
    /// 到達性を求める。
    pub(super) fn run(
        index: &'a Index<'p>,
        conditions: &'a Conditions,
        keys: &'a [Key],
        binders: &'a Binders,
        config: u64,
    ) -> Self {
        let pending = || [State::Pending, State::Pending, State::Pending];
        let mut resolver = Self {
            index,
            conditions,
            keys,
            binders,
            config,
            states: keys.iter().map(|key| (key.clone(), pending())).collect(),
            reach: HashMap::new(),
            ignored: None,
            gate: [false; 3],
            over: false,
            decided: HashMap::new(),
        };
        resolver.settle();
        for states in resolver.states.values_mut() {
            for state in states.iter_mut() {
                if *state == State::Pending {
                    *state = State::Unknown;
                }
            }
        }
        resolver.compute_reach();
        resolver
    }

    /// 決まるものを繰り返し決める。進まなくなったら glob だけで回る循環を閉じ、それでも残る named の取り込みの
    /// 先を入れ子の解決で求める (入れ子の解決の中では、さらに入れ子にしない)。入れ子の解決の仕事を使い切れば、
    /// 残りは未確定のままにする (途中で止めた解決の循環は閉じない)。
    fn settle(&mut self) {
        loop {
            if self.step() {
                continue;
            }
            if self.over {
                return;
            }
            if self.close_cycles() {
                continue;
            }
            if self.ignored.is_none() && self.decide_stalled_imports() {
                continue;
            }
            return;
        }
    }

    /// 未確定の名前空間を 1 巡し、決まるものを決める。決めたものがあれば真。入れ子の解決では、1 巡ごとに
    /// (module, 名前) の数だけ仕事を使う。
    fn step(&mut self) -> bool {
        if self.ignored.is_some() && !self.index.spend_nested(self.keys.len()) {
            self.over = true;
            return false;
        }
        let mut progress = false;
        for key in self.keys {
            for namespace in 0..NAMESPACES.len() {
                if self.states[key][namespace] != State::Pending {
                    continue;
                }
                let next = self.compute(key, namespace);
                if next != State::Pending {
                    if let Some(states) = self.states.get_mut(key) {
                        states[namespace] = next;
                    }
                    progress = true;
                }
            }
        }
        progress
    }

    /// 進まなくなった named の取り込みの先を、その取り込みを数えない入れ子の解決で求める (rustc は取り込みを
    /// 解くとき、解いている途中の取り込み自身を先の候補に数えない)。循環の外の glob が名前を持ち込むなら
    /// (`use super::*;` の先で親の取り込みを待つ module の、別の glob の名前)、その束縛が先になる。同じ取り込み
    /// の名前空間は 1 回の入れ子でまとめて求める。入れ子の解決は 1 回ごとに (module, 名前) の数だけ仕事を
    /// 使い、使い切れば残りの取り込みの先は決められないままにする。決めたものがあれば真。
    fn decide_stalled_imports(&mut self) -> bool {
        let mut stalled: BTreeMap<(Key, Entry), Vec<usize>> = BTreeMap::new();
        for key in self.keys {
            for namespace in 0..NAMESPACES.len() {
                if self.states[key][namespace] != State::Pending {
                    continue;
                }
                let bit = NAMESPACES[namespace];
                for &entry in self.index.entries(key) {
                    let (_, provider) = self.index.provider(&key.0, entry);
                    if provider.namespaces & bit == 0
                        || self.entry_present(&key.0, entry) != Some(true)
                        || self.decided.contains_key(&(key.clone(), entry, namespace))
                    {
                        continue;
                    }
                    if matches!(
                        self.import_of((key, entry), namespace),
                        Some(Import::Pending)
                    ) {
                        stalled
                            .entry((key.clone(), entry))
                            .or_default()
                            .push(namespace);
                    }
                }
            }
        }
        let mut found = Vec::new();
        for ((key, entry), namespaces) in stalled {
            if !self.index.spend_nested(self.keys.len()) {
                break;
            }
            let gate =
                std::array::from_fn(|namespace| self.states[&key][namespace] == State::Pending);
            let mut nested = Resolver {
                index: self.index,
                conditions: self.conditions,
                keys: self.keys,
                binders: self.binders,
                config: self.config,
                states: self.states.clone(),
                reach: HashMap::new(),
                ignored: Some((key.clone(), entry)),
                gate,
                over: false,
                decided: self.decided.clone(),
            };
            nested.settle();
            for namespace in namespaces {
                match nested.import_of((&key, entry), namespace) {
                    Some(Import::Pending) | None => {}
                    Some(import) => found.push(((key.clone(), entry, namespace), import)),
                }
            }
        }
        let progress = !found.is_empty();
        self.decided.extend(found);
        progress
    }

    /// 入れ子の解決で、glob の持ち込み元 `source` の名前空間 `namespace` を持ち込まないか。rustc は named の
    /// 取り込みが未確定の間、同じ module の同じ名前の glob の束縛を glob の取り込み先へ伝えない
    /// (`NameResolution::determined_decl`)。無視した取り込みのほかに名前を作り得るもの (宣言・named の取り込み)
    /// があれば、その名前は glob の束縛ではないので伝える。
    fn gated(&self, source: &Key, namespace: usize) -> bool {
        self.gate[namespace]
            && self.ignored.as_ref().is_some_and(|(key, ignored)| {
                key == source
                    && !self.index.entries(source).iter().any(|&entry| {
                        entry != *ignored
                            && self.index.provider(&source.0, entry).1.namespaces
                                & NAMESPACES[namespace]
                                != 0
                            && self.entry_present(&source.0, entry) != Some(false)
                    })
            })
    }

    /// (module, 名前) の名前を作るもの `entry` が named の取り込みなら、名前空間 `namespace` に作る束縛
    /// (入れ子の解決で決めたものを優先する)。取り込みでなければ None。
    fn import_of(&self, (key, entry): Importer, namespace: usize) -> Option<Import> {
        let (_, provider) = self.index.provider(&key.0, entry);
        let ProviderKind::Use {
            module: path,
            item,
            origin,
        } = &provider.kind
        else {
            return None;
        };
        if !self.decided.is_empty()
            && let Some(import) = self.decided.get(&(key.clone(), entry, namespace))
        {
            return Some(import.clone());
        }
        Some(self.import(&key.0, path, item, *origin, namespace, (key, entry)))
    }

    /// 名前を作るもの `entry` ((module, 名前) `key` の) を、解いている途中として数えないか。
    fn ignores(&self, key: &Key, entry: Entry, also: Option<Importer>) -> bool {
        also.is_some_and(|(other, ignored)| other == key && ignored == entry)
            || self
                .ignored
                .as_ref()
                .is_some_and(|(other, ignored)| other == key && *ignored == entry)
    }

    /// (module, 名前) の名前空間 `namespace` (添字) の状態。比べる範囲に無ければ決められない。
    pub(super) fn state(&self, key: &Key, namespace: usize) -> &State {
        const UNKNOWN: State = State::Unknown;
        self.states
            .get(key)
            .map_or(&UNKNOWN, |states| &states[namespace])
    }

    /// module `module` に公開の経路で届くか。
    pub(super) fn reach(&self, module: &[String]) -> Reach {
        if module.is_empty() {
            return (true, true);
        }
        self.reach.get(module).copied().unwrap_or((false, false))
    }

    /// 名前 `key` が名前空間 `namespace` で crate の外から使えるか (決められなければ None)。
    pub(super) fn presence(&self, key: &Key, namespace: usize) -> Option<bool> {
        let (definite, possible) = self.reach(&key.0);
        match self.state(key, namespace) {
            State::Resolved(binding) => {
                if binding.scope.is_some() {
                    Some(false)
                } else if definite {
                    Some(true)
                } else if possible {
                    None
                } else {
                    Some(false)
                }
            }
            State::Absent | State::Hidden => Some(false),
            State::Foreign(_, scope) if scope.is_some() => Some(false),
            State::Pending
            | State::Ambiguous
            | State::Unknown
            | State::Opaque
            | State::Foreign(..) => {
                (!possible || !self.can_bind(key, namespace, None, None)).then_some(false)
            }
        }
    }

    /// (module, 名前) の名前空間 `namespace` に、`viewer` (None は crate の外) から見える束縛ができ得るか
    /// (Issue #705)。束縛は名前を作るもの (宣言・named の取り込み・`extern crate`)・glob・名前を列挙できない
    /// 項目のどれかが作り、その見える範囲より広くならない。取り込みの先の束縛は、取り込む module と viewer の
    /// 両方から見えなければならないので、先へは viewer をその共通の祖先に狭めてたどる。`ignore` の取り込み
    /// (解いている途中のもの) は数えない。たどった先が束縛の元 (宣言・外部 crate・決められないもの) に
    /// 着かない循環は、何も作らない (最小不動点)。
    fn can_bind(
        &self,
        key: &Key,
        namespace: usize,
        viewer: Option<&[String]>,
        ignore: Option<Importer>,
    ) -> bool {
        let bit = NAMESPACES[namespace];
        let mut seen: HashSet<(Key, Option<Vec<String>>)> = HashSet::new();
        let mut stack = vec![(key.clone(), viewer.map(<[String]>::to_vec))];
        while let Some((key, viewer)) = stack.pop() {
            if !seen.insert((key.clone(), viewer.clone())) {
                continue;
            }
            let shown = |scope: &Option<Vec<String>>| match &viewer {
                None => scope.is_none(),
                Some(viewer) => visible(scope, viewer),
            };
            match self.state(&key, namespace) {
                State::Resolved(binding) => {
                    if shown(&binding.scope) {
                        return true;
                    }
                    continue;
                }
                State::Foreign(_, scope) => {
                    if shown(scope) {
                        return true;
                    }
                    continue;
                }
                State::Absent => continue,
                State::Hidden if viewer.is_none() => continue,
                _ => {}
            }
            let (module, name) = &key;
            if self.uncertain(module) != Some(false) {
                return true;
            }
            // 先の束縛は、この module (取り込むところ) と viewer の両方から見えなければならない。
            let next = viewer
                .as_deref()
                .map(|viewer| common_prefix(viewer, module));
            for &entry in self.index.entries(&key) {
                let (_, provider) = self.index.provider(module, entry);
                if provider.namespaces & bit == 0
                    || self.entry_present(module, entry) == Some(false)
                    || !shown(&provider.scope)
                    || self.ignores(&key, entry, ignore)
                {
                    continue;
                }
                let ProviderKind::Use {
                    module: path,
                    item,
                    origin,
                } = &provider.kind
                else {
                    return true;
                };
                let target = if item.is_empty() {
                    // 先の名前の無い取り込み (`use crate as x;`) は型の名前空間の module を作る。
                    if namespace == 0 {
                        return true;
                    }
                    continue;
                } else if path.is_empty() && *origin == UsePathOrigin::Bare {
                    let Some(scope) = self.bare_scope(module) else {
                        return true;
                    };
                    // 一要素の取り込みは、スコープの外の名前も指し得る。
                    if self.single_escapes(&(scope.clone(), item.clone()), namespace, module) {
                        return true;
                    }
                    scope
                } else {
                    match self.module_of(module, path, *origin, Some((&key, entry))) {
                        ModuleOf::Module(target) => target,
                        ModuleOf::External(_) | ModuleOf::Pending | ModuleOf::Unknown => {
                            return true;
                        }
                    }
                };
                stack.push(((target, item.clone()), next.clone()));
            }
            for (scope_index, position, glob) in self.index.globs(module) {
                if !shown(&glob.scope)
                    || self.own_present(module, scope_index, 1, position) == Some(false)
                    || self.glob_skips(module, glob, namespace, name)
                {
                    continue;
                }
                match self.module_of(module, &glob.module, glob.origin, None) {
                    ModuleOf::Module(source) => {
                        let source = (source, name.clone());
                        if !self.gated(&source, namespace) {
                            stack.push((source, next.clone()));
                        }
                    }
                    ModuleOf::External(_) | ModuleOf::Pending | ModuleOf::Unknown => return true,
                }
            }
            if self.index.opaque_affecting(module, name).into_iter().any(
                |(scope_index, position)| {
                    self.own_present(module, scope_index, 2, position) != Some(false)
                },
            ) {
                return true;
            }
        }
        false
    }

    /// module `module` の glob が、型の名前空間に自分の経路の先頭の名前 `name` を持ち込まない場面か (持ち込めば
    /// 自分の解決に依る。Rust ではそうならない)。経路は型の名前空間で解くので、値・マクロの名前空間には持ち込み
    /// 得る (`mod foo { pub fn foo() {} } pub use foo::*;` の関数 `foo`)。
    fn glob_skips(&self, module: &[String], glob: &Glob, namespace: usize, name: &str) -> bool {
        if namespace != 0 || glob.module.first().map(String::as_str) != Some(name) {
            return false;
        }
        match glob.origin {
            UsePathOrigin::Bare => self.bare_scope(module).as_deref() == Some(module),
            UsePathOrigin::Global => {
                self.index.edition == Some(RustEdition::E2015) && module.is_empty()
            }
            UsePathOrigin::Anchored => module.is_empty(),
        }
    }

    /// module `module` の名前を列挙できない項目 (スコープの添字, 添字) が有るか。
    pub(super) fn opaque_present(
        &self,
        module: &[String],
        scope_index: usize,
        position: usize,
    ) -> Option<bool> {
        self.own_present(module, scope_index, 2, position)
    }

    /// module `module` の glob (スコープの添字, 添字) が有るか。
    pub(super) fn glob_present(
        &self,
        module: &[String],
        scope_index: usize,
        position: usize,
    ) -> Option<bool> {
        self.own_present(module, scope_index, 1, position)
    }

    /// module `module` の glob の経路 `path` (起点 `origin`) の先。crate の module なら `Some(Some(module))`、
    /// 外部 crate なら `Some(None)`、決められなければ None。
    pub(super) fn glob_module(
        &self,
        module: &[String],
        path: &[String],
        origin: UsePathOrigin,
    ) -> Option<Option<Vec<String>>> {
        match self.module_of(module, path, origin, None) {
            ModuleOf::Module(target) => Some(Some(target)),
            ModuleOf::External(_) => Some(None),
            ModuleOf::Pending | ModuleOf::Unknown => None,
        }
    }

    /// 経路 `path` が、この設定で enum (variant の名前を持つ擬似的な module) か (その名前を束縛する宣言で決める。
    /// cfg で分けて module にもなる名前を混ぜない)。
    pub(super) fn is_enum(&self, path: &[String]) -> bool {
        self.enum_entry(path).is_some()
    }

    /// この設定で経路 `path` の名前を束縛する enum の宣言 (enum でなければ None)。
    pub(super) fn enum_entry(&self, path: &[String]) -> Option<Entry> {
        let (last, parent) = path.split_last()?;
        match self.state(&(parent.to_vec(), last.clone()), 0) {
            State::Resolved(Binding {
                via: Via::Entry(entry),
                ..
            }) if matches!(
                self.index.provider(parent, *entry).1.kind,
                ProviderKind::Declared("enum")
            ) =>
            {
                Some(*entry)
            }
            _ => None,
        }
    }

    /// 版の索引。
    pub(super) fn index(&self) -> &'a Index<'p> {
        self.index
    }

    /// 名前を作るもの・glob・列挙できない項目 (`kind`) が有るか。
    fn own_present(
        &self,
        module: &[String],
        scope_index: usize,
        kind: u8,
        position: usize,
    ) -> Option<bool> {
        let placed = self
            .conditions
            .placed
            .get(&(module.to_vec(), scope_index))
            .and_then(|clauses| any(clauses, self.config));
        let own = self
            .conditions
            .own
            .get(&(module.to_vec(), scope_index, kind, position))
            .and_then(|predicate| predicate.as_ref().map(|p| p.holds(self.config)));
        and(placed, own)
    }

    /// (module, 名前) の名前を作るもの `entry` が有るか。
    fn entry_present(&self, module: &[String], entry: Entry) -> Option<bool> {
        match entry {
            Entry::Provider(scope_index, position) => {
                self.own_present(module, scope_index, 0, position)
            }
            Entry::Exported(module_index, scope_index, position) => {
                let placed = self.index.exported_scope(module_index);
                self.own_present(placed, scope_index, 3, position)
            }
        }
    }

    /// module `module` の中身が、この設定で決められないか (Some(false) なら決められる)。
    pub(super) fn uncertain(&self, module: &[String]) -> Option<bool> {
        match self.conditions.uncertain.get(module) {
            None => Some(false),
            Some(clauses) => any(clauses, self.config),
        }
    }

    fn compute(&self, key: &Key, namespace: usize) -> State {
        let (module, name) = key;
        if self.uncertain(module) != Some(false) {
            return State::Opaque;
        }
        let bit = NAMESPACES[namespace];
        let mut explicit: Vec<Binding> = Vec::new();
        // 決められない explicit (有るか読めない、先を解けない) は、`pub` なら決められず、`pub` でなければ
        // 非公開の束縛か、無い (glob に任せる) かのどちらか。
        let (mut pending, mut unknown, mut hidden) = (false, false, false);
        let mut foreign: Vec<(Vec<String>, Option<Vec<String>>)> = Vec::new();
        for &entry in self.index.entries(key) {
            let (_, provider) = self.index.provider(module, entry);
            if provider.namespaces & bit == 0 || self.ignores(key, entry, None) {
                continue;
            }
            let mut undecided = || {
                if provider.scope.is_none() {
                    unknown = true;
                } else {
                    hidden = true;
                }
            };
            match self.entry_present(module, entry) {
                Some(false) => continue,
                None => {
                    undecided();
                    continue;
                }
                Some(true) => {}
            }
            match &provider.kind {
                ProviderKind::Declared(kind) => {
                    // enum は variant の名前を持つ擬似的な module としても経路に使う。
                    let target = if matches!(*kind, "module" | "enum") {
                        let mut child = module.clone();
                        child.push(name.clone());
                        Target::Module(child)
                    } else {
                        Target::Item(module.clone(), name.clone(), entry)
                    };
                    explicit.push(Binding {
                        target,
                        scope: provider.scope.clone(),
                        via: Via::Entry(entry),
                        imported: false,
                    });
                }
                ProviderKind::ExternCrate(crate_name) => explicit.push(Binding {
                    target: if crate_name == "self" {
                        Target::Module(Vec::new())
                    } else {
                        Target::External(vec![crate_name.clone()])
                    },
                    scope: provider.scope.clone(),
                    via: Via::Entry(entry),
                    imported: true,
                }),
                ProviderKind::Use { .. } => match self.import_of((key, entry), namespace) {
                    Some(Import::Bound(target, target_scope)) => explicit.push(Binding {
                        target,
                        scope: narrower(provider.scope.clone(), target_scope),
                        via: Via::Entry(entry),
                        imported: true,
                    }),
                    Some(Import::Foreign(path, target_scope)) => {
                        foreign.push((path, narrower(provider.scope.clone(), target_scope)));
                    }
                    Some(Import::Missing) | None => {}
                    Some(Import::Pending) => pending = true,
                    Some(Import::Unknown) => undecided(),
                    // 先が `pub` の束縛を作り得なければ、取り込みも `pub` の名前を作らない。
                    Some(Import::Hidden) => hidden = true,
                },
            }
        }
        if !explicit.is_empty() {
            // 決められない `pub` の explicit (`cfg_attr` で export するマクロなど) が同じ項目を公開し得る
            // なら、`pub` でない束縛は決められない。
            return match merge_explicit(explicit) {
                State::Resolved(binding) if unknown && binding.scope.is_some() => State::Unknown,
                merged => merged,
            };
        }
        if pending {
            return State::Pending;
        }
        if unknown {
            return State::Unknown;
        }
        let globbed = match self.soft(key, namespace) {
            None => return State::Pending,
            Some(soft) if !soft.sources.is_empty() => return State::Pending,
            Some(soft) => soft.finish(),
        };
        let not_public = |state: &State| match state {
            State::Absent | State::Hidden => true,
            State::Resolved(binding) => binding.scope.is_some(),
            _ => false,
        };
        // 外部の項目がこの名前空間に有ればそれが名前を作り (glob を隠す)、無ければ glob の結果。
        if let Some((path, scope)) = foreign.first().cloned() {
            let same = foreign
                .iter()
                .all(|other| other.0 == path && other.1 == scope);
            return match globbed {
                State::Absent if same && !hidden => State::Foreign(path, scope),
                // glob が同じ外部の項目を持ち込むなら、項目が無い設定では glob も何も持ち込まない。
                State::Foreign(ref globbed_path, _) if same && !hidden && *globbed_path == path => {
                    State::Foreign(path, scope)
                }
                ref other
                    if scope.is_some()
                        && not_public(other)
                        && foreign.iter().all(|f| f.1.is_some()) =>
                {
                    State::Hidden
                }
                _ => State::Unknown,
            };
        }
        if !hidden {
            return globbed;
        }
        // 非公開の explicit が名前を作るなら非公開、作らないなら glob の結果。glob の結果も `pub` でなければ
        // どちらでも `pub` ではない。
        if not_public(&globbed) {
            State::Hidden
        } else {
            State::Unknown
        }
    }

    /// glob で持ち込むもの (explicit の無い名前空間)。glob の先の module が未確定なら None。
    fn soft(&self, key: &Key, namespace: usize) -> Option<Soft> {
        let (module, name) = key;
        let mut soft = Soft {
            candidates: BTreeMap::new(),
            foreign: BTreeMap::new(),
            unknown: false,
            hidden: false,
            opaque: false,
            ambiguous: false,
            sources: Vec::new(),
        };
        for (scope_index, position, glob) in self.index.globs(module) {
            if self.glob_skips(module, glob, namespace, name) {
                continue;
            }
            // `pub` でない glob の決められない持ち込みは、`pub` の名前を作らない。
            let public = glob.scope.is_none();
            let undecided = |soft: &mut Soft| {
                if public {
                    soft.unknown = true;
                } else {
                    soft.hidden = true;
                }
            };
            let via = Via::Glob(scope_index, position);
            // 先の名前がこの名前空間に無ければ、glob の有無を問わず何も持ち込まない (glob の条件は、名前を
            // 持ち込み得るときだけ組んである)。入れ子の解決で伝えない glob の束縛も持ち込まない。
            let found = self.module_of(module, &glob.module, glob.origin, None);
            if let ModuleOf::Module(target) = &found {
                let source = (target.clone(), name.clone());
                if self.gated(&source, namespace)
                    || *self.state(&source, namespace) == State::Absent
                {
                    continue;
                }
            }
            match self.own_present(module, scope_index, 1, position) {
                Some(false) => continue,
                None => {
                    undecided(&mut soft);
                    continue;
                }
                Some(true) => {}
            }
            match found {
                ModuleOf::Module(target) => {
                    let source = (target, name.clone());
                    match self.state(&source, namespace) {
                        State::Resolved(binding) => {
                            if visible(&binding.scope, module) {
                                soft.add(
                                    binding.target.clone(),
                                    narrower(binding.scope.clone(), glob.scope.clone()),
                                    via,
                                );
                            }
                        }
                        // 名前空間の分からない外部の項目は、そのまま持ち込む (項目が無ければ何も持ち込まない)。
                        State::Foreign(path, scope) => {
                            if visible(scope, module) {
                                soft.add_foreign(
                                    path.clone(),
                                    narrower(scope.clone(), glob.scope.clone()),
                                );
                            }
                        }
                        State::Absent => {}
                        State::Pending => soft.sources.push((source, glob.scope.clone(), via)),
                        State::Ambiguous => soft.ambiguous = true,
                        State::Unknown | State::Opaque => undecided(&mut soft),
                        State::Hidden => soft.hidden = true,
                    }
                }
                ModuleOf::External(_) | ModuleOf::Unknown => undecided(&mut soft),
                ModuleOf::Pending => return None,
            }
        }
        // 項目の位置のマクロは、字面に名前があれば、その名前を作り得る (glob を隠す名前も)。
        if self
            .index
            .opaque_affecting(module, name)
            .into_iter()
            .any(|(scope_index, position)| {
                self.own_present(module, scope_index, 2, position) != Some(false)
            })
        {
            soft.opaque = true;
        }
        Some(soft)
    }

    /// 進まなくなった未確定の名前空間のうち、glob だけで回る循環を最小不動点で閉じる。閉じたものがあれば真。
    fn close_cycles(&mut self) -> bool {
        let mut soft: BTreeMap<(Key, usize), Soft> = BTreeMap::new();
        for key in self.keys {
            for namespace in 0..NAMESPACES.len() {
                if self.states[key][namespace] != State::Pending {
                    continue;
                }
                // explicit が未確定なら閉じない (glob を隠すかが決まらない)。
                if !self.explicit_settled(key, namespace) {
                    continue;
                }
                if let Some(found) = self.soft(key, namespace) {
                    soft.insert((key.clone(), namespace), found);
                }
            }
        }
        // 閉じられない未確定のものから持ち込むものは、閉じない。
        loop {
            let blocked: Vec<(Key, usize)> = soft
                .iter()
                .filter(|((_, namespace), found)| {
                    found
                        .sources
                        .iter()
                        .any(|(source, _, _)| !soft.contains_key(&(source.clone(), *namespace)))
                })
                .map(|(key, _)| key.clone())
                .collect();
            if blocked.is_empty() {
                break;
            }
            for key in blocked {
                soft.remove(&key);
            }
        }
        if soft.is_empty() {
            return false;
        }
        loop {
            let mut candidates: Vec<CandidateUpdate> = Vec::new();
            let mut foreign: Vec<ForeignUpdate> = Vec::new();
            let mut flags: Vec<((Key, usize), bool, bool, bool)> = Vec::new();
            for ((key, namespace), found) in &soft {
                for (source, glob_scope, via) in &found.sources {
                    let Some(from) = soft.get(&(source.clone(), *namespace)) else {
                        continue;
                    };
                    for (target, (scope, _)) in &from.candidates {
                        if visible(scope, &key.0) {
                            candidates.push((
                                (key.clone(), *namespace),
                                target.clone(),
                                narrower(scope.clone(), glob_scope.clone()),
                                *via,
                            ));
                        }
                    }
                    for (path, scope) in &from.foreign {
                        if visible(scope, &key.0) {
                            foreign.push((
                                (key.clone(), *namespace),
                                path.clone(),
                                narrower(scope.clone(), glob_scope.clone()),
                            ));
                        }
                    }
                    if from.unknown || from.ambiguous || from.hidden || from.opaque {
                        // `pub` でない glob の先の決められないものは、`pub` にならない。
                        let public = glob_scope.is_none();
                        let undecided = from.unknown || from.opaque;
                        flags.push((
                            (key.clone(), *namespace),
                            undecided && public,
                            from.ambiguous,
                            from.hidden || (undecided && !public),
                        ));
                    }
                }
            }
            let mut changed = false;
            for (slot, unknown, ambiguous, hidden) in flags {
                if let Some(found) = soft.get_mut(&slot) {
                    changed |= (unknown && !found.unknown)
                        || (ambiguous && !found.ambiguous)
                        || (hidden && !found.hidden);
                    found.unknown |= unknown;
                    found.ambiguous |= ambiguous;
                    found.hidden |= hidden;
                }
            }
            for (slot, target, scope, via) in candidates {
                if let Some(found) = soft.get_mut(&slot) {
                    changed |= found.add(target, scope, via);
                }
            }
            for (slot, path, scope) in foreign {
                if let Some(found) = soft.get_mut(&slot) {
                    changed |= found.add_foreign(path, scope);
                }
            }
            if !changed {
                break;
            }
        }
        for ((key, namespace), found) in soft {
            if let Some(states) = self.states.get_mut(&key) {
                states[namespace] = found.finish();
            }
        }
        true
    }

    /// (module, 名前) の名前空間の explicit (宣言・named の取り込み) が決まっていて、名前を作らないか。
    fn explicit_settled(&self, key: &Key, namespace: usize) -> bool {
        let (module, _) = key;
        let bit = NAMESPACES[namespace];
        for &entry in self.index.entries(key) {
            let (_, provider) = self.index.provider(module, entry);
            if provider.namespaces & bit == 0
                || self.entry_present(module, entry) == Some(false)
                || self.ignores(key, entry, None)
            {
                continue;
            }
            if !matches!(
                self.import_of((key, entry), namespace),
                Some(Import::Missing)
            ) {
                return false;
            }
        }
        true
    }

    /// module `module` で書いた経路 `path` (起点 `origin`) の module。経路が名前の取り込み `importer` のものなら、
    /// rustc と同じく、経路の先頭の名前はその取り込み自身を除いて解く (`use anyhow::anyhow;` の先頭は crate)。
    fn module_of(
        &self,
        module: &[String],
        path: &[String],
        origin: UsePathOrigin,
        importer: Option<Importer>,
    ) -> ModuleOf {
        match origin {
            UsePathOrigin::Anchored => self.walk(Vec::new(), path),
            UsePathOrigin::Global => match self.index.edition {
                Some(RustEdition::E2015) => self.walk(Vec::new(), path),
                // `::name` は extern prelude の crate だけを指す。crate root の `extern crate` が入れた名前なら、
                // その先 (`extern crate self as name;` は crate root)。
                Some(RustEdition::E2018OrLater) => match path.split_first() {
                    Some((head, rest)) => match self.root_extern_crate(head) {
                        Some(Some(target)) => self.follow(&target, rest),
                        Some(None) => ModuleOf::External(path.to_vec()),
                        None => ModuleOf::Unknown,
                    },
                    None => ModuleOf::External(Vec::new()),
                },
                None => ModuleOf::Unknown,
            },
            UsePathOrigin::Bare => {
                let Some(scope) = self.bare_scope(module) else {
                    return ModuleOf::Unknown;
                };
                let Some((head, rest)) = path.split_first() else {
                    return ModuleOf::Module(scope);
                };
                let key = (scope, head.clone());
                let modern = self.index.edition != Some(RustEdition::E2015);
                // 2018 以降、スコープの宣言・named の取り込みが作り得ない先頭の名前が extern prelude の crate なら、
                // その crate (glob が違うものを持ち込めば rustc は曖昧さのエラーにする)。
                if modern
                    && !self.local_explicit(&key, importer)
                    && let Some(Some(target)) = self.extern_prelude_crate(head)
                {
                    return self.follow(&target, rest);
                }
                match self.state(&key, 0) {
                    State::Resolved(binding) => self.follow(&binding.target, rest),
                    // スコープに無い先頭の名前は、2018 以降は外部 crate (extern prelude)。
                    State::Absent if modern => match self.extern_prelude_crate(head) {
                        Some(Some(target)) => self.follow(&target, rest),
                        _ => ModuleOf::External(path.to_vec()),
                    },
                    State::Pending => ModuleOf::Pending,
                    State::Absent
                    | State::Ambiguous
                    | State::Unknown
                    | State::Hidden
                    | State::Opaque
                    | State::Foreign(..) => ModuleOf::Unknown,
                }
            }
        }
    }

    /// 束縛の先 `target` から、名前 `rest` を型の名前空間の module として順にたどる。
    fn follow(&self, target: &Target, rest: &[String]) -> ModuleOf {
        match target {
            Target::Module(module) => self.walk(module.clone(), rest),
            Target::External(external) => {
                ModuleOf::External(external.iter().chain(rest).cloned().collect())
            }
            Target::Item(..) => ModuleOf::Unknown,
        }
    }

    /// module `module` で、先頭が識別子の経路を読むスコープ (2015 は crate root、2018 以降は今の module。
    /// crate root の外で edition が分からなければ None)。
    fn bare_scope(&self, module: &[String]) -> Option<Vec<String>> {
        match self.index.edition {
            _ if module.is_empty() => Some(Vec::new()),
            Some(RustEdition::E2015) => Some(Vec::new()),
            Some(RustEdition::E2018OrLater) => Some(module.to_vec()),
            None => None,
        }
    }

    /// module `start` から、名前 `rest` を型の名前空間の module として順にたどる。
    fn walk(&self, start: Vec<String>, rest: &[String]) -> ModuleOf {
        let mut current = start;
        for (position, segment) in rest.iter().enumerate() {
            match self.state(&(current.clone(), segment.clone()), 0) {
                State::Resolved(binding) => match &binding.target {
                    Target::Module(next) => current = next.clone(),
                    Target::External(external) => {
                        return ModuleOf::External(
                            external
                                .iter()
                                .chain(&rest[position + 1..])
                                .cloned()
                                .collect(),
                        );
                    }
                    Target::Item(..) => return ModuleOf::Unknown,
                },
                State::Pending => return ModuleOf::Pending,
                State::Absent
                | State::Ambiguous
                | State::Unknown
                | State::Hidden
                | State::Opaque
                | State::Foreign(..) => {
                    return ModuleOf::Unknown;
                }
            }
        }
        ModuleOf::Module(current)
    }

    /// module `module` の named の取り込み `path::item` (起点 `origin`。取り込み自身は `importer`) が名前空間
    /// `namespace` に作る束縛。
    fn import(
        &self,
        module: &[String],
        path: &[String],
        item: &str,
        origin: UsePathOrigin,
        namespace: usize,
        importer: Importer,
    ) -> Import {
        // 先の名前の無い取り込み (`use crate as x;`) は、経路の module そのもの。
        if item.is_empty() {
            return match self.module_of(module, path, origin, Some(importer)) {
                ModuleOf::Module(target) if namespace == 0 => {
                    Import::Bound(Target::Module(target), None)
                }
                ModuleOf::External(external) if namespace == 0 => {
                    Import::Bound(Target::External(external), None)
                }
                ModuleOf::Module(_) | ModuleOf::External(_) => Import::Missing,
                ModuleOf::Pending => Import::Pending,
                ModuleOf::Unknown => Import::Unknown,
            };
        }
        // 一要素の取り込み (`use item as x;`) は、名前空間ごとにスコープの名前か、スコープの外の名前。スコープの
        // 名前は取り込み自身を数えないので、`pub use serde;` は外部 crate の `serde` を指す。
        if path.is_empty() && origin == UsePathOrigin::Bare {
            let Some(scope) = self.bare_scope(module) else {
                return Import::Unknown;
            };
            let key = (scope, item.to_owned());
            return match self.single(&key, namespace, importer) {
                Import::Missing => self.unmodeled(&key, namespace, importer),
                found => found,
            };
        }
        // 2018 以降の `use ::item;` は extern prelude の crate。crate root の `extern crate` が入れた名前なら、
        // その先 (extern prelude の名前は型の名前空間にだけある)。
        if path.is_empty()
            && origin == UsePathOrigin::Global
            && self.index.edition == Some(RustEdition::E2018OrLater)
        {
            match self.root_extern_crate(item) {
                Some(Some(target)) if namespace == 0 => return Import::Bound(target, None),
                Some(Some(_)) => return Import::Missing,
                None => return Import::Unknown,
                Some(None) => {}
            }
        }
        match self.module_of(module, path, origin, Some(importer)) {
            ModuleOf::Module(target) => {
                self.lookup(&(target, item.to_owned()), namespace, importer)
            }
            // 外部 crate の項目の名前空間は分からない (型には有るとみなす)。項目は別名を解いた経路で示す。
            ModuleOf::External(mut full) => {
                full.push(item.to_owned());
                if namespace == 0 {
                    Import::Bound(Target::External(full), None)
                } else {
                    Import::Foreign(full, None)
                }
            }
            ModuleOf::Pending => Import::Pending,
            ModuleOf::Unknown => Import::Unknown,
        }
    }

    /// 一要素の取り込み `importer` が、スコープの名前 `key` として名前空間 `namespace` に作る束縛 (rustc の
    /// `ScopeSet::All` の、写したスコープの分)。2015 はスコープ (crate root) の名前だけ。2018 以降は:
    ///
    /// - 型の名前空間: スコープの宣言・named の取り込みが作り得ない名前が extern prelude の crate なら、その
    ///   crate (glob が違うものを持ち込めば rustc は曖昧さのエラーにする)。スコープに名前が無ければ extern
    ///   prelude の crate。manifest を読めなければ推測する ([`Self::infer_extern_crate`])
    /// - マクロの名前空間: スコープに名前が無く、写していない textual scope の `macro_rules!` か macro_use
    ///   prelude のマクロであり得るなら決められない
    fn single(&self, key: &Key, namespace: usize, importer: Importer) -> Import {
        if self.index.edition == Some(RustEdition::E2015) {
            return self.lookup(key, namespace, importer);
        }
        match namespace {
            0 => {
                let prelude = self.extern_prelude_crate(&key.1);
                if let Some(Some(target)) = &prelude
                    && !self.local_explicit(key, Some(importer))
                {
                    return Import::Bound(target.clone(), None);
                }
                match (self.lookup(key, namespace, importer), prelude) {
                    (Import::Missing, Some(Some(target))) => Import::Bound(target, None),
                    (local @ (Import::Missing | Import::Hidden | Import::Unknown), None) => {
                        self.infer_extern_crate(key, local, importer)
                    }
                    (local, _) => local,
                }
            }
            2 => match self.lookup(key, namespace, importer) {
                Import::Missing if self.index.may_be_textual_macro(&importer.0.0, &key.1) => {
                    Import::Unknown
                }
                local => local,
            },
            _ => self.lookup(key, namespace, importer),
        }
    }

    /// 一要素の取り込み `importer` が名前空間 `namespace` に名前を作らないとき (Missing)。ビルドできる取り込みは
    /// どれかの名前空間で解けるので、ほかの名前空間も作らなければ、写していないスコープ (std の prelude・
    /// 組み込みの型など) の名前として決められない。ほかの名前空間で解けるなら、名前を作らない。
    fn unmodeled(&self, key: &Key, namespace: usize, importer: Importer) -> Import {
        let (_, provider) = self.index.provider(&importer.0.0, importer.1);
        let mut pending = false;
        for other in (0..NAMESPACES.len()).filter(|&other| other != namespace) {
            // 同じ `use` のほかの取り込み (同じスコープで export したマクロの、crate root の名前) が解ける。
            if provider.namespaces & NAMESPACES[other] == 0 {
                return Import::Missing;
            }
            match self.single(key, other, importer) {
                Import::Missing => {}
                Import::Pending => pending = true,
                _ => return Import::Missing,
            }
        }
        if pending {
            Import::Pending
        } else {
            Import::Unknown
        }
    }

    /// manifest を読めないときの、一要素の取り込み `importer` の型の名前空間 (スコープの束縛は `local`)。
    /// rustc がビルドできる取り込みに求めること (どれかの名前空間で解け、そのどれかの束縛は取り込みの見える
    /// 範囲以上に見える) をほかの名前空間の束縛が満たすなら同じ名前の crate は無いとみなし (`local` のまま)、
    /// どれも満たさなければ外部 crate を指す。スコープの束縛が決められないなら決められず、`pub` でない
    /// 取り込みの、`pub` でない束縛は、どちらでも `pub` にならない。
    fn infer_extern_crate(&self, key: &Key, local: Import, importer: Importer) -> Import {
        let (_, provider) = self.index.provider(&importer.0.0, importer.1);
        let public = provider.scope.is_none();
        match local {
            Import::Unknown => return Import::Unknown,
            Import::Hidden if !public => return Import::Hidden,
            _ => {}
        }
        let (mut pending, mut unknown) = (false, false);
        for (namespace, &bit) in NAMESPACES.iter().enumerate().skip(1) {
            // 同じ `use` のほかの取り込み (同じスコープで export したマクロの、`pub` の名前) が再公開する。
            if provider.namespaces & bit == 0 {
                return local;
            }
            match self.single(key, namespace, importer) {
                Import::Missing => {}
                Import::Bound(_, scope) => {
                    if reexportable(&scope, &provider.scope) {
                        return local;
                    }
                }
                // 外部の項目は、この名前空間に有るかが分からない。
                Import::Foreign(_, scope) => {
                    unknown |= reexportable(&scope, &provider.scope);
                }
                Import::Pending => pending = true,
                Import::Hidden if public => {}
                Import::Unknown | Import::Hidden => unknown = true,
            }
        }
        if pending {
            Import::Pending
        } else if unknown {
            Import::Unknown
        } else {
            Import::Bound(Target::External(vec![key.1.clone()]), None)
        }
    }

    /// 2018 以降の extern prelude の crate `name` の先 (crate root の `extern crate` が入れる名前と、manifest の
    /// 依存と sysroot の crate)。`Some(None)` は無い、None は決められない (manifest を読めない、crate root の
    /// `extern crate` の有無を決められない)。
    fn extern_prelude_crate(&self, name: &str) -> Option<Option<Target>> {
        if let Some(target) = self.root_extern_crate(name)? {
            return Some(Some(target));
        }
        let names = self.index.extern_prelude.as_ref()?;
        Some(
            names
                .contains(name)
                .then(|| Target::External(vec![name.to_owned()])),
        )
    }

    /// crate root の `extern crate` が extern prelude に入れる名前 `name` の先 (`extern crate self as name;` は
    /// crate root)。`Some(None)` は無い、None は有るかを決められない。
    fn root_extern_crate(&self, name: &str) -> Option<Option<Target>> {
        let root = (Vec::new(), name.to_owned());
        let mut undecided = false;
        for &entry in self.index.entries(&root) {
            let (_, provider) = self.index.provider(&root.0, entry);
            let ProviderKind::ExternCrate(crate_name) = &provider.kind else {
                continue;
            };
            match self.entry_present(&root.0, entry) {
                Some(true) => {
                    return Some(Some(if crate_name == "self" {
                        Target::Module(Vec::new())
                    } else {
                        Target::External(vec![crate_name.clone()])
                    }));
                }
                None => undecided = true,
                Some(false) => {}
            }
        }
        (!undecided).then_some(None)
    }

    /// スコープ `key` の型の名前空間に、宣言・named の取り込み・`extern crate` (`importer` を除く) か、中身を
    /// 決められない module のために、名前ができ得るか (できれば extern prelude の crate より先になる)。
    fn local_explicit(&self, key: &Key, importer: Option<Importer>) -> bool {
        self.uncertain(&key.0) != Some(false)
            || self.index.entries(key).iter().any(|&entry| {
                self.index.provider(&key.0, entry).1.namespaces & NAMESPACES[0] != 0
                    && self.entry_present(&key.0, entry) != Some(false)
                    && !self.ignores(key, entry, importer)
            })
    }

    /// module `importer` に置いた一要素の取り込みの、スコープの名前 `source` が、名前空間 `namespace` にスコープ
    /// の外の名前 (extern prelude の crate、写していない textual scope のマクロ、写していないスコープの名前) の
    /// 束縛を作り得るか。
    fn single_escapes(&self, source: &Key, namespace: usize, importer: &[String]) -> bool {
        let modern = self.index.edition != Some(RustEdition::E2015);
        let prelude = if modern {
            self.extern_prelude_crate(&source.1)
        } else {
            Some(None)
        };
        if namespace == 0 && prelude != Some(None) {
            return true;
        }
        if namespace == 2 && modern && self.index.may_be_textual_macro(importer, &source.1) {
            return true;
        }
        // crate でなく、確かに有る宣言・`extern crate` も名前を作らなければ、どの名前空間にも解けず、写して
        // いないスコープの名前かもしれない。
        !matches!(prelude, Some(Some(_)))
            && !self.index.entries(source).iter().any(|&entry| {
                matches!(
                    self.index.provider(&source.0, entry).1.kind,
                    ProviderKind::Declared(_) | ProviderKind::ExternCrate(_)
                ) && self.entry_present(&source.0, entry) == Some(true)
            })
    }

    /// crate の module の (module, 名前) の名前空間の束縛を、取り込み `importer` の先として引く。crate の module
    /// の名前は索引で全て分かる (分からない module は決められない状態になる) ので、無ければ取り込みは名前を
    /// 作らない (この設定ではビルドできない)。rustc と同じく、取り込む module から見えない束縛は引かず、
    /// 先が決まらなくても、取り込む module から見える束縛を (取り込み自身を数えずに) 作り得なければ、何も
    /// 作らない (Issue #705)。
    fn lookup(&self, key: &Key, namespace: usize, importer: Importer) -> Import {
        let viewer = importer.0.0.as_slice();
        match self.state(key, namespace) {
            State::Resolved(binding) => {
                if visible(&binding.scope, viewer) {
                    Import::Bound(binding.target.clone(), binding.scope.clone())
                } else {
                    Import::Missing
                }
            }
            State::Foreign(path, scope) => {
                if visible(scope, viewer) {
                    Import::Foreign(path.clone(), scope.clone())
                } else {
                    Import::Missing
                }
            }
            State::Absent => Import::Missing,
            state @ (State::Pending
            | State::Ambiguous
            | State::Unknown
            | State::Hidden
            | State::Opaque) => {
                if !self.can_bind(key, namespace, Some(viewer), Some(importer)) {
                    Import::Missing
                } else if *state == State::Pending {
                    Import::Pending
                } else if !self.can_bind(key, namespace, None, Some(importer)) {
                    Import::Hidden
                } else {
                    Import::Unknown
                }
            }
        }
    }

    /// 束縛の決まった後で、比べる範囲の module の公開の到達性を求める。
    fn compute_reach(&mut self) {
        let mut modules: Vec<Vec<String>> = self.binders.keys.keys().cloned().collect();
        modules.extend(
            self.binders
                .opaque
                .keys()
                .filter(|module| !self.binders.keys.contains_key(*module))
                .cloned(),
        );
        for module in &modules {
            self.reach.insert(module.clone(), (false, false));
        }
        loop {
            let mut changed = false;
            for module in &modules {
                let mut next = self.reach(module);
                // マクロが字面に名前を持てば、その module を公開し得る。
                for (placed, scope_index, position) in
                    self.binders.opaque.get(module).into_iter().flatten()
                {
                    if self.own_present(placed, *scope_index, 2, *position) != Some(false) {
                        next.1 |= self.reach(placed).1;
                    }
                }
                for binder in self.binders.keys.get(module).into_iter().flatten() {
                    let (definite, possible) = self.reach(&binder.0);
                    match self.state(binder, 0) {
                        State::Resolved(binding) => {
                            if binding.target == Target::Module(module.clone())
                                && binding.scope.is_none()
                            {
                                next.0 |= definite;
                                next.1 |= possible;
                            }
                        }
                        State::Absent => {}
                        _ => next.1 |= possible,
                    }
                }
                if next != self.reach(module) {
                    self.reach.insert(module.clone(), next);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }
}

impl Soft {
    /// 先 `target` を見える範囲 `scope` で足す (同じ先は広いほう)。変わったら真。
    fn add(&mut self, target: Target, scope: Option<Vec<String>>, via: Via) -> bool {
        match self.candidates.get_mut(&target) {
            None => {
                self.candidates.insert(target, (scope, via));
                true
            }
            Some((known, _)) => {
                let wider = wider(known.clone(), scope);
                if *known != wider {
                    *known = wider;
                    true
                } else {
                    false
                }
            }
        }
    }

    /// 名前空間の分からない外部の項目 `path` を見える範囲 `scope` で足す (同じ項目は広いほう)。変わったら真。
    fn add_foreign(&mut self, path: Vec<String>, scope: Option<Vec<String>>) -> bool {
        match self.foreign.get_mut(&path) {
            None => {
                self.foreign.insert(path, scope);
                true
            }
            Some(known) => {
                let wider = wider(known.clone(), scope);
                if *known != wider {
                    *known = wider;
                    true
                } else {
                    false
                }
            }
        }
    }

    fn finish(self) -> State {
        if self.ambiguous || self.candidates.len() > 1 {
            return State::Ambiguous;
        }
        if self.unknown {
            return State::Unknown;
        }
        if self.opaque {
            // 先の決まった持ち込みと重なれば、マクロが隠すかもしれない (取り込みの名前)。
            return if self.candidates.is_empty() && self.foreign.is_empty() && !self.hidden {
                State::Opaque
            } else {
                State::Unknown
            };
        }
        if self.hidden {
            // 先の決まった持ち込みと重なれば曖昧かもしれないが、どれも `pub` でなければ `pub` ではない。
            return if self.candidates.values().all(|(scope, _)| scope.is_some())
                && self.foreign.values().all(Option::is_some)
            {
                State::Hidden
            } else {
                State::Unknown
            };
        }
        if !self.foreign.is_empty() {
            // 外部の項目がこの名前空間に有るかは分からないので、ほかの先と重なれば決められない。
            return match (self.candidates.is_empty(), self.foreign.len()) {
                (true, 1) => match self.foreign.into_iter().next() {
                    Some((path, scope)) => State::Foreign(path, scope),
                    None => State::Unknown,
                },
                _ => State::Unknown,
            };
        }
        match self.candidates.into_iter().next() {
            Some((target, (scope, via))) => State::Resolved(Binding {
                target,
                scope,
                via,
                imported: true,
            }),
            None => State::Absent,
        }
    }
}

/// 見える範囲 `binding` の束縛を、見える範囲 `import` の取り込みで再公開できるか (rustc と同じく、束縛が
/// 取り込み以上に見えるか)。
fn reexportable(binding: &Option<Vec<String>>, import: &Option<Vec<String>>) -> bool {
    match import {
        None => binding.is_none(),
        Some(import) => visible(binding, import),
    }
}

/// 2 つの見える範囲の広いほう (共通の祖先)。
fn wider(a: Option<Vec<String>>, b: Option<Vec<String>>) -> Option<Vec<String>> {
    match (a, b) {
        (None, _) | (_, None) => None,
        (Some(a), Some(b)) => Some(common_prefix(&a, &b)),
    }
}

/// 2 つの module の共通の祖先 (両方から見える範囲のうち最も狭いもの)。
fn common_prefix(a: &[String], b: &[String]) -> Vec<String> {
    a.iter()
        .zip(b)
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x.clone())
        .collect()
}

/// explicit な束縛をまとめる (同じ先は広い見える範囲、違う先は曖昧)。
fn merge_explicit(bindings: Vec<Binding>) -> State {
    let mut merged: Option<Binding> = None;
    for binding in bindings {
        match &mut merged {
            None => merged = Some(binding),
            Some(known) if known.target == binding.target => {
                known.scope = wider(known.scope.clone(), binding.scope);
                known.imported &= binding.imported;
            }
            Some(_) => return State::Ambiguous,
        }
    }
    merged.map_or(State::Absent, State::Resolved)
}
