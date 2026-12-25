//! コンストラクターの引数の並びに、生成の呼び出しの引数を当てはめる。

/// 引数の数の上限。これより多いコンストラクターは当てはめない。
pub(super) const MAX_PARAMETERS: usize = 64;

/// どの引数の名前とも重ならない名前。
const UNKNOWN_NAME: &str = "?";

/// 引数の当てはめ方のうち、言語で違うもの。
#[derive(Clone, Copy, Debug)]
pub(super) struct Rules {
    pub(super) order: Order,
    /// 宣言より多い引数を捨てる (JavaScript・PHP)。
    pub(super) drops_extra: bool,
    /// 足りない引数を未定義の値にする (JavaScript)。
    pub(super) fills_missing: bool,
    /// 前の型 (2 つ目) の値を、新しい型 (1 つ目) がどれも受けるか。
    pub(super) accepts: fn(&str, &str) -> bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Order {
    /// 名前の無い引数を、書いた順に当てる。
    Written,
    /// 必須の引数に先に当て、余りを省略できる引数に当てる (Ruby)。
    RequiredFirst,
    /// 並びとラベルの両方をそろえる (Swift)。
    Labeled,
}

impl Rules {
    /// 引数の過不足を誤りにする言語。
    pub(super) const STRICT: Self = Self {
        order: Order::Written,
        drops_extra: false,
        fills_missing: false,
        accepts: |new, old| new == old,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// 位置でだけ渡す。
    Positional,
    /// 位置でも名前でも渡せる。
    Either,
    /// 名前でだけ渡す。
    Named,
    /// 残りの位置の引数を受ける (`*args`)。
    Rest,
    /// 残りの名前付きの引数を受ける (`**options`)。
    NamedRest,
}

#[derive(Clone, Debug)]
pub(super) struct Parameter {
    pub(super) kind: Kind,
    /// 宣言の中の名前。無ければ `None`。
    pub(super) name: Option<String>,
    /// 名前を付けて渡すときの名前。Swift では外側のラベル。名前で渡せないものは `None`。
    pub(super) label: Option<String>,
    /// 型の綴り。型を書かない言語と、どの型も受け取る引数では `None`。
    pub(super) ty: Option<String>,
    pub(super) optional: bool,
}

impl Parameter {
    /// `kind` が名前で渡せるものなら、宣言の中の名前で渡す引数。
    pub(super) fn new(kind: Kind, name: Option<&str>) -> Self {
        let label = name.filter(|_| matches!(kind, Kind::Either | Kind::Named));
        Self {
            kind,
            name: name.map(str::to_owned),
            label: label.map(str::to_owned),
            ty: None,
            optional: matches!(kind, Kind::Rest | Kind::NamedRest),
        }
    }

    pub(super) fn labeled(mut self, label: Option<&str>) -> Self {
        self.label = label.map(str::to_owned);
        self
    }

    pub(super) fn optional(mut self, optional: bool) -> Self {
        self.optional |= optional;
        self
    }

    pub(super) fn typed(mut self, ty: Option<String>) -> Self {
        self.ty = ty;
        self
    }

    fn gathers(&self) -> bool {
        matches!(self.kind, Kind::Rest | Kind::NamedRest)
    }

    fn takes_closure(&self) -> bool {
        self.ty.as_deref().is_some_and(|ty| ty.contains("->"))
    }
}

/// 呼び出しに書いた引数 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Argument {
    Positional,
    Named(String),
    /// 括弧の後ろに付けたクロージャ (Swift・Kotlin)。
    Trailing,
}

/// 生成の呼び出しに書いた引数。
#[derive(Clone, Debug, Default)]
pub(in crate::engine::impact) struct Arguments {
    pub(super) items: Vec<Argument>,
    /// 位置で渡す数の分からない展開 (`*args`) がある。
    pub(super) more_positional: bool,
    /// 名前の分からない展開 (`**options`) がある。
    pub(super) more_named: bool,
}

impl Arguments {
    /// 引数を何も読み取れない参照 (`Rates.init` をそのまま渡す形など)。
    pub(in crate::engine::impact) fn unknown() -> Self {
        Self {
            more_positional: true,
            more_named: true,
            ..Self::default()
        }
    }

    /// 展開が無く、どの引数を渡したか決まっているか。
    pub(in crate::engine::impact) fn is_known(&self) -> bool {
        !self.more_positional && !self.more_named
    }

    pub(super) fn push(&mut self, name: Option<&str>) {
        self.items.push(name.map_or(Argument::Positional, |name| {
            Argument::Named(name.to_owned())
        }));
    }

    fn positional(&self) -> usize {
        self.items
            .iter()
            .filter(|item| **item == Argument::Positional)
            .count()
    }

    /// 数の分からない展開を、書いた引数に置き換えたもの。
    fn filled(&self, extra: impl IntoIterator<Item = Argument>) -> Self {
        Self {
            items: self.items.iter().cloned().chain(extra).collect(),
            ..Self::default()
        }
    }
}

/// コンストラクター 1 つの引数の並び。
#[derive(Clone, Debug)]
pub(in crate::engine::impact) struct Contract {
    pub(super) rules: Rules,
    pub(super) parameters: Vec<Parameter>,
}

/// 引数を当てはめた結果。
struct Binding {
    /// 書いた引数ごとの、当たった引数の番号。捨てる引数は `None`。
    targets: Vec<Option<usize>>,
    /// 渡していない必須の引数の番号。
    missing: Vec<usize>,
}

impl Contract {
    /// 引数の無いコンストラクター。
    pub(super) fn empty(rules: Rules) -> Self {
        Self {
            rules,
            parameters: Vec::new(),
        }
    }

    /// `current` のどれも、このコンストラクターの受け付けた `call` を同じ意味で受け付けないことがあるか。
    pub(super) fn is_broken_by(&self, current: &[&Self], call: &Arguments) -> bool {
        self.completions(call, current)
            .iter()
            .any(|call| self.takes(call) && !current.iter().any(|new| new.keeps(self, call)))
    }

    /// メソッドの、先頭の受け手の引数を除く (Python)。
    pub(in crate::engine::impact) fn drop_receiver(&mut self) {
        let takes_position =
            |first: &Parameter| matches!(first.kind, Kind::Positional | Kind::Either);
        if self.parameters.first().is_some_and(takes_position) {
            self.parameters.remove(0);
        }
    }

    /// `old` と同じ引数を、同じ渡し方で受けるか。型と名前は見ない。
    pub(in crate::engine::impact) fn has_shape_of(&self, old: &Self) -> bool {
        let shape =
            |parameter: &Parameter| (parameter.kind, parameter.optional, parameter.label.clone());
        let (new, old) = (self.parameters.iter(), old.parameters.iter());
        new.map(shape).eq(old.map(shape))
    }

    /// `call` の引数を受けうるか。
    pub(in crate::engine::impact) fn may_take(&self, call: &Arguments) -> bool {
        self.completions(call, &[])
            .iter()
            .any(|call| self.takes(call))
    }

    fn takes(&self, call: &Arguments) -> bool {
        self.bind(call).is_some_and(|bound| {
            (self.rules.fills_missing || bound.missing.is_empty())
                && (self.rules.drops_extra || bound.targets.iter().all(Option::is_some))
        })
    }

    /// `old` の受け付けた `call` を、同じ意味で受け付けるか。
    fn keeps(&self, old: &Self, call: &Arguments) -> bool {
        let (Some(before), Some(after)) = (old.bind(call), self.bind(call)) else {
            return false;
        };
        let takes_all = |bound: &Binding| bound.targets.iter().all(Option::is_some);
        if !takes_all(&before) && takes_all(&after) && after.missing.is_empty() {
            // 前は捨てていた引数まで受けるなら、変えた後の並びに合わせて書いた呼び出し。
            return true;
        }
        // JavaScript では、前から渡していない引数は、新しく足りなくなったものではない。
        let was_missing =
            |index: &usize| self.rules.fills_missing && before.missing.contains(index);
        after.missing.iter().all(was_missing)
            && before
                .targets
                .iter()
                .zip(&after.targets)
                .all(|pair| match pair {
                    (None, _) => true,
                    (Some(_), None) => false,
                    (Some(from), Some(to)) => self.has_same_role(old, *from, *to),
                })
    }

    /// `old` の `from` 番目に渡していた値を、`to` 番目が同じ意味で受けるか。
    fn has_same_role(&self, old: &Self, from: usize, to: usize) -> bool {
        let (before, after) = (&old.parameters[from], &self.parameters[to]);
        let keeps_type = |new: &String| {
            let old = before.ty.as_ref();
            old.is_some_and(|old| (self.rules.accepts)(new, old))
        };
        if !after.ty.as_ref().is_none_or(keeps_type) {
            return false;
        }
        // 名前を変えただけなら同じ引数。同じ名前がほかの位置にあれば、並べ替えか途中への追加。
        let remains = |name: &Option<String>, parameters: &[Parameter]| {
            name.is_some() && parameters.iter().any(|other| other.name == *name)
        };
        before.gathers()
            || after.gathers()
            || before.name == after.name
            || !remains(&before.name, &self.parameters) && !remains(&after.name, &old.parameters)
    }

    /// 引数を当てはめる。名前の合わない引数と、2 重に渡した引数があれば `None`。
    fn bind(&self, call: &Arguments) -> Option<Binding> {
        let targets = match self.rules.order {
            Order::Labeled => self.bind_labels(call)?,
            Order::Written | Order::RequiredFirst => self.bind_positions(call)?,
        };
        let missing = (0..self.parameters.len())
            .filter(|index| !self.parameters[*index].optional && !targets.contains(&Some(*index)))
            .collect();
        Some(Binding { targets, missing })
    }

    /// 名前付きの引数を、1 つのハッシュにして位置で受けるか。Ruby で、名前で受ける引数が無いとき。
    fn takes_hash(&self) -> bool {
        let takes_names =
            |p: &Parameter| matches!(p.kind, Kind::Named | Kind::Either | Kind::NamedRest);
        self.rules.order == Order::RequiredFirst && !self.parameters.iter().any(takes_names)
    }

    fn bind_positions(&self, call: &Arguments) -> Option<Vec<Option<usize>>> {
        let find = |kind: Kind| self.parameters.iter().position(|p| p.kind == kind);
        let named = call.items.iter().any(|i| matches!(i, Argument::Named(_)));
        let as_hash = named && self.takes_hash();
        let count = call.positional();
        let positions = self.positions(count + usize::from(as_hash));
        let mut taken: Vec<_> = positions.iter().flatten().copied().collect();
        let mut next = positions.iter().copied();
        let mut targets = Vec::with_capacity(call.items.len());
        for item in &call.items {
            let target = match item {
                Argument::Positional => next.next().flatten(),
                Argument::Named(_) if as_hash => positions.last().copied().flatten(),
                Argument::Named(name) => {
                    let label = Some(name.as_str());
                    let index = self
                        .parameters
                        .iter()
                        .position(|p| p.label.as_deref() == label)
                        .or_else(|| find(Kind::NamedRest))?;
                    if taken.contains(&index) && !self.parameters[index].gathers() {
                        return None;
                    }
                    Some(index)
                }
                Argument::Trailing => {
                    let free = |index: &usize| !taken.contains(index);
                    Some(self.closure_target((0..self.parameters.len()).filter(free))?)
                }
            };
            taken.extend(target);
            targets.push(target);
        }
        Some(targets)
    }

    /// 名前の無い `count` 個の引数が当たる位置。
    fn positions(&self, count: usize) -> Vec<Option<usize>> {
        let indexes = |kinds: &'static [Kind]| {
            let parameters = self.parameters.iter().enumerate();
            parameters.filter_map(move |(index, p)| kinds.contains(&p.kind).then_some(index))
        };
        let rest = indexes(&[Kind::Rest]).next();
        let mut found: Vec<_> = if self.rules.order == Order::RequiredFirst {
            let positional: Vec<_> = indexes(&[Kind::Positional]).collect();
            let optional = positional
                .iter()
                .filter(|index| self.parameters[**index].optional)
                .count();
            let mut spare = count.saturating_sub(positional.len() - optional);
            let gathered = spare.saturating_sub(optional);
            let mut found = Vec::with_capacity(count);
            for (index, parameter) in self.parameters.iter().enumerate() {
                match parameter.kind {
                    Kind::Positional if !parameter.optional => found.push(Some(index)),
                    Kind::Positional if spare > 0 => {
                        spare -= 1;
                        found.push(Some(index));
                    }
                    Kind::Rest => found.extend(std::iter::repeat_n(Some(index), gathered)),
                    Kind::Positional | Kind::Either | Kind::Named | Kind::NamedRest => {}
                }
            }
            found.truncate(count);
            found
        } else {
            indexes(&[Kind::Positional, Kind::Either])
                .take(count)
                .map(Some)
                .collect()
        };
        found.resize(count, rest);
        found
    }

    fn bind_labels(&self, call: &Arguments) -> Option<Vec<Option<usize>>> {
        let mut targets = Vec::with_capacity(call.items.len());
        let mut next = 0;
        let mut gathering = None;
        for item in &call.items {
            let index = match item {
                Argument::Positional if gathering.is_some() => gathering?,
                Argument::Trailing => self.closure_target(next..self.parameters.len())?,
                Argument::Positional | Argument::Named(_) => {
                    let label = match item {
                        Argument::Named(label) => Some(label.as_str()),
                        Argument::Positional | Argument::Trailing => None,
                    };
                    let mut index = next;
                    while self.parameters.get(index)?.label.as_deref() != label {
                        if !self.parameters[index].optional {
                            return None;
                        }
                        index += 1;
                    }
                    index
                }
            };
            gathering = (self.parameters[index].kind == Kind::Rest).then_some(index);
            next = index + 1;
            targets.push(Some(index));
        }
        Some(targets)
    }

    /// 後ろに付けたクロージャの当たる引数。関数の型が無ければ、最後の引数とみなす。
    fn closure_target(&self, free: impl Iterator<Item = usize>) -> Option<usize> {
        let free: Vec<_> = free.collect();
        let closures = free.iter().rev();
        closures
            .copied()
            .find(|index| self.parameters[*index].takes_closure())
            .or_else(|| free.last().copied())
    }

    /// 位置で渡せる引数の数。残りをまとめて受ける引数は数えない。
    fn width(&self) -> usize {
        let positional = |p: &&Parameter| matches!(p.kind, Kind::Positional | Kind::Either);
        self.parameters.iter().filter(positional).count()
    }

    /// `call` の数の分からない展開を補った、このコンストラクターを呼びうる書き方。
    fn completions(&self, call: &Arguments, current: &[&Self]) -> Vec<Arguments> {
        if !call.more_positional && !call.more_named {
            return vec![call.clone()];
        }
        if self.rules.order == Order::Labeled {
            let all: Vec<_> = (0..self.parameters.len()).collect();
            let selections = self.selections(&all);
            return selections
                .into_iter()
                .map(|chosen| {
                    call.filled(chosen.into_iter().map(|index| self.labeled_argument(index)))
                })
                .collect();
        }
        let has = |kind: Kind| self.parameters.iter().any(|p| p.kind == kind);
        let given = call.positional();
        let mut most = given;
        if call.more_positional {
            most = most.max(self.width());
            if has(Kind::Rest) {
                // 残りをまとめて受けていれば、変えた後の宣言で余るまで渡せた。
                let widths = current.iter().map(|new| new.width());
                most = most.max(widths.max().unwrap_or_default()) + 1;
            }
        }
        // まとめて受けていた名前付きの引数は、新しい引数の名前か、知らない名前のことがある。
        let parameters = current.iter().flat_map(|new| &new.parameters);
        let labels = parameters.filter_map(|parameter| parameter.label.as_deref());
        let gathers = has(Kind::NamedRest) || self.takes_hash();
        let gathered = labels.chain([UNKNOWN_NAME]).filter(|_| gathers);
        let gathered: Vec<_> = gathered
            .map(|name| Argument::Named(name.to_owned()))
            .collect();
        let mut found = Vec::new();
        for count in given..=most {
            let filled = call.filled(std::iter::repeat_n(Argument::Positional, count - given));
            if !call.more_named {
                found.push(filled);
                continue;
            }
            let Some(bound) = self.bind(&filled) else {
                continue;
            };
            let free: Vec<_> = (0..self.parameters.len())
                .filter(|index| {
                    self.parameters[*index].label.is_some()
                        && !bound.targets.contains(&Some(*index))
                })
                .collect();
            let chosen = self.selections(&free);
            let named = |chosen: &[usize]| {
                let labels = chosen.iter().map(|index| self.labeled_argument(*index));
                labels.collect::<Vec<_>>()
            };
            found.extend(chosen.iter().map(|chosen| filled.filled(named(chosen))));
            // 先頭は、必須の引数だけを渡す書き方。
            let required = named(&chosen[0]);
            let extra = gathered.iter().cloned();
            found.extend(extra.map(|extra| filled.filled(required.iter().cloned().chain([extra]))));
        }
        found
    }

    /// `free` の引数の渡し方。必須のものだけ、全部、必須のものと省略できるもの 1 つずつ。
    fn selections(&self, free: &[usize]) -> Vec<Vec<usize>> {
        let is_required = |index: &usize| !self.parameters[*index].optional;
        let mut found = vec![
            free.iter().copied().filter(is_required).collect(),
            free.to_vec(),
        ];
        for one in free.iter().filter(|index| !is_required(index)) {
            let chosen = free
                .iter()
                .copied()
                .filter(|index| is_required(index) || index == one);
            found.push(chosen.collect());
        }
        found
    }

    fn labeled_argument(&self, index: usize) -> Argument {
        let label = self.parameters[index].label.clone();
        label.map_or(Argument::Positional, Argument::Named)
    }
}
