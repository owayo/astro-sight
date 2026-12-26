//! 消した宣言 (改名を含む) の、別のファイルに残った利用。
//!
//! 変更後の木に無い宣言は、変更したシンボルに現れない。そこで、次の順に求める。
//!
//! 1. 差分のファイルごとに旧新の宣言を比べ、変更前だけにある宣言と、足した宣言を集める ([`Delta`])。
//! 2. 差分全体で突き合わせ、移動を除いた「消した宣言」を決める ([`settle`])。
//! 3. 消した宣言の名前を参照の走査に足し、名前の現れたファイルから利用を読む ([`Removals::read`])。
//! 4. 全部のファイルを読み終えてから、残った名前が消した宣言を指すかを決める ([`Removals::leftovers`])。
//!    同じ範囲 (Go のパッケージ・Swift のモジュール・Rust のモジュール) の別のファイルに同じ名前の宣言が
//!    あるかで、答えが変わるため。
//!
//! 消した宣言を指すと言い切れない利用は、低い確信度にして止めない。利用が残っていない削除と、使い方の
//! 変わらない移動は出さない。呼び出し方を変えて移した関数は、移した先の署名の変更として扱う。
//!
//! 言語ごとの部分は、同じ形の 3 つの関数を持つ。`declarations` は別のファイルから見える宣言を、`read` は
//! ファイルに残った利用を読み、`judge` が利用の行き先を決める。
//!
//! 型の、値を持つメンバーは、シンボルにならず API の差分にも出ないので、[`fields`] が別に追う。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use camino::Utf8Path;
use tree_sitter::{Node, Point};

use crate::engine::calls::EnclosingCallers;
use crate::engine::{diff, parser, symbols};
use crate::language::LangId;
use crate::models::impact::{AffectedSymbol, DiffFile, FileImpact, ImpactedCaller};
use crate::models::location::Range;

use super::declaration::{self, DeclarationChangeInput, LazyOldSide};
use super::python_module_names::bound_names;
use super::swift_targets::{Targets, share_a_target};
use super::test_context::{TestRegions, is_test_file_path};
use super::{NewSideSource, ci_key, collector, constructors, is_safe_diff_path};

pub(super) mod fields;
mod go;
mod js;
mod php;
mod python;
mod rust;
mod swift;

pub(super) use swift::names_inside_the_module as swift_names_inside_the_module;

/// 消した宣言を追う言語。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Tracked {
    Go,
    JavaScript,
    Php,
    Python,
    Rust,
    Swift,
}

impl Tracked {
    /// ほかの言語の別のファイルから見える宣言は、どれも公開 API として `review` の `api.rm` に出る。
    fn of(lang: LangId) -> Option<Self> {
        match lang {
            LangId::Go => Some(Self::Go),
            LangId::Javascript | LangId::Typescript | LangId::Tsx => Some(Self::JavaScript),
            LangId::Php => Some(Self::Php),
            LangId::Python => Some(Self::Python),
            LangId::Rust => Some(Self::Rust),
            LangId::Swift => Some(Self::Swift),
            LangId::C
            | LangId::Cpp
            | LangId::Java
            | LangId::Kotlin
            | LangId::CSharp
            | LangId::Bash
            | LangId::Ruby
            | LangId::Zig
            | LangId::Xojo => None,
        }
    }

    fn lang(self) -> LangId {
        match self {
            Self::Go => LangId::Go,
            Self::JavaScript => LangId::Javascript,
            Self::Php => LangId::Php,
            Self::Python => LangId::Python,
            Self::Rust => LangId::Rust,
            Self::Swift => LangId::Swift,
        }
    }

    /// ファイルの中の、別のファイルから見える宣言。
    fn declarations(self, root: Node<'_>, source: &[u8]) -> Vec<Declaration> {
        match self {
            Self::Go => go::declarations(root, source),
            Self::JavaScript => js::declarations(root, source),
            Self::Php => php::declarations(root, source),
            Self::Python => python::declarations(root, source),
            Self::Rust => rust::declarations(root, source),
            Self::Swift => swift::declarations(root, source),
        }
    }
}

/// 宣言の種類の大きな分け方。同じ名前でも、分け方が違えば代わりにならない。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Category {
    Callable,
    Type,
    Value,
    Module,
}

impl Category {
    fn of(kind: &str) -> Self {
        match kind {
            "function" | "method" => Self::Callable,
            "constant" | "enumerator" | "field" | "variable" => Self::Value,
            "module" => Self::Module,
            _ => Self::Type,
        }
    }
}

/// 版の比較に使う宣言。
#[derive(Clone, Debug)]
struct Declaration {
    /// `ci_key` で正規化した名前。
    name: String,
    /// `AffectedSymbol::kind` に出す種類。
    kind: &'static str,
    /// メンバーを持つ型の名前。
    owner: Option<String>,
    /// 名前の位置。
    at: Point,
    /// 宣言の範囲。
    range: Range,
    /// 公開 API の削除は `api.rm` に出すので、ここでは移動だけを見る。
    is_public: bool,
    /// 別のモジュールからも見えるか (Swift の `package`)。
    crosses_modules: bool,
    /// 関数とメソッドの、呼び出し側に見える部分。
    contract: Option<Contract>,
    rust: rust::Position,
    /// 値を持つメンバーに書いた型 (Swift)。[`fields`] は、自分で比べる。
    ty: Option<String>,
    /// 変更後のファイルに構文エラーがあり、名前の綴りも残っているので、消したと言い切れない。
    is_doubtful: bool,
}

#[derive(Clone, Debug)]
struct Contract {
    /// 引数と戻り値。同じ並びなら、呼び出しを直さなくてよい。
    tokens: Vec<String>,
    /// 表示用の宣言。
    signature: String,
    /// 呼び出しの引数を当てはめられる引数の並び (同じ名前の関数をいくつも置ける言語だけ)。
    parameters: Option<constructors::Contract>,
}

impl Declaration {
    fn new(name: Node<'_>, source: &[u8], lang: LangId, kind: &'static str) -> Option<Self> {
        let text = ci_key(lang, name.utf8_text(source).ok()?);
        Some(Self::named(text, name, kind))
    }

    /// `at` に書いた、名前 `name` の宣言。
    fn named(name: String, at: Node<'_>, kind: &'static str) -> Self {
        Self {
            name,
            kind,
            owner: None,
            at: at.start_position(),
            range: at.range().into(),
            is_public: false,
            crosses_modules: false,
            contract: None,
            rust: rust::Position::default(),
            ty: None,
            is_doubtful: false,
        }
    }

    fn owned_by(mut self, owner: Option<String>) -> Self {
        self.owner = owner;
        self
    }

    fn within(mut self, node: Node<'_>) -> Self {
        self.range = node.range().into();
        self
    }

    /// 関数の宣言 `node` の `tokens` を、呼び出し側に見える部分とする。
    fn with_contract(
        mut self,
        node: Node<'_>,
        source: &[u8],
        lang: LangId,
        tokens: Vec<String>,
    ) -> Self {
        let name = node
            .child_by_field_name("name")
            .and_then(|name| name.utf8_text(source).ok());
        let header = name.and_then(|name| declaration::header_of(node, name, source, lang));
        self.contract = Some(Contract {
            // 見出しを読めない宣言も、引数の並びで比べる。
            signature: header.map_or_else(
                || format!("{} {}", self.name, tokens.join(" ")),
                declaration::DeclarationHeader::into_display,
            ),
            tokens,
            parameters: None,
        });
        self
    }

    fn category(&self) -> Category {
        Category::of(self.kind)
    }

    fn is_type(&self) -> bool {
        self.category() == Category::Type
    }

    /// 型の中に書いた型。
    fn is_member_type(&self) -> bool {
        self.owner.is_some() && self.is_type()
    }

    /// 同じ名前の、同じ種類の宣言か。場所は見ない。
    fn is_same_name(&self, other: &Self) -> bool {
        self.name == other.name && self.owner == other.owner && self.category() == other.category()
    }

    fn has_same_contract(&self, other: &Self) -> bool {
        let tokens = |one: &Self| {
            one.contract
                .as_ref()
                .map(|contract| contract.tokens.clone())
        };
        tokens(self) == tokens(other)
    }
}

/// 名前だけで指せる範囲。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    /// パッケージ。読めなければ `None`。
    Go(Option<go::Package>),
    /// ファイルのパス。モジュールは、ターゲットのフォルダから決める。
    Swift(String),
    /// 名前空間。
    Php(String),
    /// モジュールの経路で指すので、同じ名前だけでは指せない。
    ByPath,
}

/// 2 つの場所の宣言を、同じ書き方で指せるか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Relation {
    Same,
    Separate,
    Unknown,
}

impl Place {
    fn of(tracked: Tracked, path: &str, root: Node<'_>, source: &[u8]) -> Self {
        match tracked {
            Tracked::Go => Self::Go(go::package(path, root, source)),
            Tracked::Swift => Self::Swift(path.to_owned()),
            Tracked::Php => Self::Php(php::namespace(root, source)),
            Tracked::JavaScript | Tracked::Python | Tracked::Rust => Self::ByPath,
        }
    }

    fn relation(&self, other: &Self, targets: &Targets<'_>) -> Relation {
        match (self, other) {
            (Self::Go(Some(a)), Self::Go(Some(b))) if a == b => Relation::Same,
            (Self::Go(Some(_)), Self::Go(Some(_))) => Relation::Separate,
            (Self::Swift(a), Self::Swift(b)) => targets.relation(a, b),
            (Self::Php(a), Self::Php(b)) if a == b => Relation::Same,
            (Self::Php(_), Self::Php(_)) => Relation::Separate,
            _ => Relation::Unknown,
        }
    }
}

/// 差分のファイル 1 つの、別のファイルから見える宣言の増減。
pub(super) struct Delta {
    tracked: Tracked,
    /// 影響の結果に出すパス。消したファイルは変更前のパス。
    path: String,
    old_path: String,
    old_place: Place,
    new_place: Place,
    /// 変更前だけにある宣言。
    removed: Vec<Declaration>,
    /// 型の変わった、値を持つメンバー。
    retyped: Vec<Declaration>,
    /// 変更後の版で足した宣言。移動の先になりうる。
    added: Vec<Declaration>,
}

impl Delta {
    pub(super) fn compare(
        input: &DeclarationChangeInput<'_>,
        old_side: &LazyOldSide,
    ) -> Option<Self> {
        let lang = input.lang_id;
        let tracked = Tracked::of(lang).filter(|_| !is_test_file_path(input.file_path))?;
        let is_moved = input.old_file_path != input.file_path;
        let mut added = tracked.declarations(input.root, input.source);
        let new_place = Place::of(tracked, input.file_path, input.root, input.source);
        let mut old_place = new_place.clone();
        let mut is_elsewhere = false;
        let mut removed = Vec::new();
        let mut retyped = Vec::new();
        if (is_moved || !input.facts.deletion_gaps.is_empty())
            && let Some((root, source, _)) = old_side.declarations(input)
        {
            old_place = Place::of(tracked, input.old_file_path, root, source);
            // 経路で指す言語では、ファイルの改名でも指し方が変わる。
            is_elsewhere = match tracked {
                Tracked::Go | Tracked::Php => old_place != new_place,
                Tracked::JavaScript | Tracked::Rust | Tracked::Python => is_moved,
                Tracked::Swift => !share_a_target(input.old_file_path, input.file_path),
            };
            let old = tracked.declarations(root, source);
            if !is_moved {
                retyped = retyped_values(&old, &added);
            }
            removed = missing_declarations(old, if is_elsewhere { &[] } else { &added });
            if tracked == Tracked::Python && !is_moved {
                let bound = bound_names(input.root, input.source).names;
                removed.retain(|old| old.owner.is_some() || !bound.contains_key(&old.name));
            }
            discard_tests(&mut removed, input.old_file_path, root, source, lang);
            mark_public(&mut removed, root, source, tracked);
            discard_tests(&mut retyped, input.old_file_path, root, source, lang);
            if input.root.has_error() {
                retyped.clear();
                // 構文エラーのあるファイルでは、残っている宣言を読み落としうる。
                for declaration in &mut removed {
                    declaration.is_doubtful = has_word(input.source, &declaration.name);
                }
            }
        }
        added.retain(|declaration| {
            is_elsewhere || input.facts.added_lines.contains(&declaration.at.row)
        });
        discard_tests(&mut added, input.file_path, input.root, input.source, lang);
        mark_public(&mut added, input.root, input.source, tracked);
        (!removed.is_empty() || !added.is_empty() || !retyped.is_empty()).then(|| Self {
            tracked,
            path: input.file_path.to_owned(),
            old_path: input.old_file_path.to_owned(),
            old_place,
            new_place,
            removed,
            retyped,
            added,
        })
    }

    /// 消したファイルの宣言。
    pub(super) fn deleted(file: &DiffFile) -> Option<Self> {
        let path = &file.old_path;
        if file.new_path != "/dev/null" || !is_safe_diff_path(path) || is_test_file_path(path) {
            return None;
        }
        let source = file.deleted_old_source.as_deref()?;
        let lang = LangId::from_path(Utf8Path::new(path)).ok()?;
        let tracked = Tracked::of(lang)?;
        let tree = parser::parse_source(source, lang).ok()?;
        let root = tree.root_node();
        let mut removed = tracked.declarations(root, source);
        discard_tests(&mut removed, path, root, source, lang);
        mark_public(&mut removed, root, source, tracked);
        let place = Place::of(tracked, path, root, source);
        (!removed.is_empty()).then(|| Self {
            tracked,
            path: path.clone(),
            old_path: path.clone(),
            old_place: place.clone(),
            new_place: place,
            removed,
            retyped: Vec::new(),
            added: Vec::new(),
        })
    }
}

/// 変更前の宣言 `old` のうち、書いた型が変更後の宣言 `new` と違うもの。同じ名前のものが 1 つずつのときだけ比べる。
fn retyped_values(old: &[Declaration], new: &[Declaration]) -> Vec<Declaration> {
    let only = |list: &'_ [Declaration], one: &Declaration| {
        let mut same = list.iter().filter(|other| one.is_same_name(other));
        let first = same.next().filter(|_| same.next().is_none());
        first.and_then(|first| first.ty.clone())
    };
    let is_retyped = |one: &&Declaration| {
        one.ty.is_some()
            && only(old, one)
                .zip(only(new, one))
                .is_some_and(|(before, after)| before != after)
    };
    old.iter().filter(is_retyped).cloned().collect()
}

/// 変更前の宣言 `old` のうち、変更後の宣言 `new` に無いもの。
fn missing_declarations(old: Vec<Declaration>, new: &[Declaration]) -> Vec<Declaration> {
    type Key<'a> = (&'a [String], Option<&'a str>, &'a str, Category);
    fn key(declaration: &Declaration) -> Key<'_> {
        (
            declaration.rust.modules(),
            declaration.owner.as_deref(),
            &declaration.name,
            declaration.category(),
        )
    }
    let mut kept: HashMap<Key<'_>, Vec<&Declaration>> = HashMap::new();
    for declaration in new {
        kept.entry(key(declaration)).or_default().push(declaration);
    }
    let mut overloads: HashMap<Key<'_>, Vec<&Declaration>> = HashMap::new();
    for declaration in &old {
        overloads
            .entry(key(declaration))
            .or_default()
            .push(declaration);
    }
    let is_missing: Vec<bool> = old
        .iter()
        .map(|declaration| {
            let key = key(declaration);
            let Some(kept) = kept.get(&key) else {
                return true;
            };
            // 同じ名前の関数がいくつかあるとき、残りの並びが変わっていなければ、無くなったものを消した。
            // 並びが変わっていれば、署名の変更として扱う。
            let before = &overloads[&key];
            let is_unchanged =
                |new: &&Declaration| before.iter().any(|old| old.has_same_contract(new));
            before.len() > 1
                && !kept.iter().any(|new| declaration.has_same_contract(new))
                && kept.iter().all(is_unchanged)
        })
        .collect();
    let mut is_missing = is_missing.into_iter();
    let mut old = old;
    old.retain(|_| is_missing.next().unwrap_or(false));
    old
}

fn discard_tests(
    declarations: &mut Vec<Declaration>,
    path: &str,
    root: Node<'_>,
    source: &[u8],
    lang: LangId,
) {
    if !declarations.is_empty() {
        let tests = TestRegions::in_tree(path, root, source, lang);
        declarations.retain(|declaration| !tests.contains(declaration.at));
    }
}

/// `api.rm` が追う宣言に印を付ける。Go と Swift は、宣言を読むときに付ける。Rust は、クレートの外から
/// 届くかを `review` が決めるので付けない。
fn mark_public(declarations: &mut [Declaration], root: Node<'_>, source: &[u8], tracked: Tracked) {
    match tracked {
        Tracked::Go | Tracked::JavaScript | Tracked::Swift | Tracked::Rust => {}
        Tracked::Python | Tracked::Php => {
            for declaration in declarations {
                // モジュールの変数は `api.rm` に出ない。
                declaration.is_public = declaration.category() != Category::Value
                    && symbols::is_symbol_exported(
                        root,
                        source,
                        tracked.lang(),
                        &declaration.range,
                    );
            }
        }
    }
}

/// `source` に、前後の続かない語 `word` があるか。
fn has_word(source: &[u8], word: &str) -> bool {
    let is_part = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte >= 0x80;
    memchr::memmem::find_iter(source, word.as_bytes()).any(|start| {
        let before = start.checked_sub(1).and_then(|before| source.get(before));
        let after = source.get(start + word.len());
        !before.is_some_and(is_part) && !after.is_some_and(is_part)
    })
}

/// 呼び出し方を変えて、同じ範囲の別のファイルへ移した関数かメソッド。
pub(super) struct Moved {
    /// 移した先のファイル。
    pub(super) path: String,
    pub(super) name: String,
    pub(super) kind: &'static str,
    pub(super) owner: Option<String>,
    pub(super) is_public: bool,
    /// Go のパッケージの名前。
    pub(super) package: Option<String>,
    pub(super) old_signature: String,
    pub(super) new_signature: String,
}

/// 消した宣言 1 つ。
pub(super) struct Removal {
    declaration: Declaration,
    /// [`fields`] が探す、値を持つメンバーなら `None`。
    tracked: Option<Tracked>,
    path: String,
    old_path: String,
    place: Place,
    change: Change,
}

/// 宣言をどう変えたか。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Change {
    Removed,
    /// 名前は同じで、型を変えた。
    Modified,
    /// 列挙子を足した。
    Added,
}

/// 残った利用を探す、消した宣言。
#[derive(Default)]
pub(super) struct Removals {
    items: Vec<Removal>,
    /// 名前から `items` の番号へ。
    by_name: HashMap<String, Vec<usize>>,
    /// この番号からの検索名は、消した宣言のためだけに足した。
    first_name: usize,
}

/// 差分全体の増減から、移動を除いた消した宣言と、呼び出し方を変えた移動を求める。
pub(super) fn settle(deltas: Vec<Delta>, versions: &Versions<'_>) -> (Removals, Vec<Moved>) {
    let mut moves = Vec::new();
    let mut items = Vec::new();
    if deltas
        .iter()
        .all(|delta| delta.removed.is_empty() && delta.retyped.is_empty())
    {
        return (Removals::default(), moves);
    }
    let modules = rust::Resolver::new(versions);
    let targets = Targets::new(versions.dir, versions.new_side);
    for delta in &deltas {
        for declaration in &delta.removed {
            let relation = |other: &Delta, added: &Declaration| match delta.tracked {
                Tracked::Rust => {
                    let old = (delta.old_path.as_str(), declaration);
                    if modules.is_reexported(old, (&other.path, added)) {
                        Relation::Same
                    } else {
                        Relation::Separate
                    }
                }
                // 公開名は、モジュールの経路で指す。
                Tracked::JavaScript => Relation::Separate,
                Tracked::Go | Tracked::Php | Tracked::Python | Tracked::Swift => {
                    delta.old_place.relation(&other.new_place, &targets)
                }
            };
            // 同じ範囲にあると分かる方を先に選ぶ。
            let target = deltas
                .iter()
                .filter(|other| other.tracked == delta.tracked)
                .flat_map(|other| other.added.iter().map(move |added| (other, added)))
                .filter(|(_, added)| declaration.is_same_name(added))
                .map(|(other, added)| (relation(other, added), other, added))
                .filter(|(relation, ..)| *relation != Relation::Separate)
                .min_by_key(|(relation, ..)| *relation != Relation::Same);
            if let Some((relation, other, added)) = target {
                let contracts = declaration.contract.as_ref().zip(added.contract.as_ref());
                let changed = contracts.filter(|(old, new)| old.tokens != new.tokens);
                if let Some((old, new)) = changed {
                    // 移した先を指していても、消した宣言を指していても、直す必要がある。
                    moves.push(Moved {
                        path: other.path.clone(),
                        name: added.name.clone(),
                        kind: added.kind,
                        owner: added.owner.clone(),
                        is_public: added.is_public,
                        package: match &other.new_place {
                            Place::Go(package) => package.as_ref().map(go::Package::name),
                            Place::Swift(_) | Place::Php(_) | Place::ByPath => None,
                        },
                        old_signature: old.signature.clone(),
                        new_signature: new.signature.clone(),
                    });
                }
                // Rust の経路は、再公開した名前を通るものと通らないものがある。
                let is_settled = changed.is_some() || relation == Relation::Same;
                if is_settled && delta.tracked != Tracked::Rust {
                    continue;
                }
            }
            if !declaration.is_public {
                items.push(Removal {
                    declaration: declaration.clone(),
                    tracked: Some(delta.tracked),
                    path: delta.path.clone(),
                    old_path: delta.old_path.clone(),
                    place: delta.old_place.clone(),
                    change: Change::Removed,
                });
            }
        }
    }
    discard_members_of_removed_types(&mut items, &deltas);
    items.extend(deltas.iter().flat_map(|delta| {
        delta.retyped.iter().map(|declaration| Removal {
            declaration: declaration.clone(),
            tracked: Some(delta.tracked),
            path: delta.path.clone(),
            old_path: delta.old_path.clone(),
            place: delta.old_place.clone(),
            change: Change::Modified,
        })
    }));
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, item) in items.iter().enumerate() {
        by_name
            .entry(item.declaration.name.clone())
            .or_default()
            .push(index);
    }
    let removals = Removals {
        items,
        by_name,
        first_name: 0,
    };
    (removals, moves)
}

/// 型ごと消したメンバーは、型の利用だけを出す。
fn discard_members_of_removed_types(items: &mut Vec<Removal>, deltas: &[Delta]) {
    let is_kept = |tracked: Option<Tracked>, name: &str| {
        let mut added = deltas
            .iter()
            .filter(|delta| Some(delta.tracked) == tracked)
            .flat_map(|delta| &delta.added);
        added.any(|added| added.category() == Category::Type && added.name == name)
    };
    let gone: HashSet<(Option<Tracked>, String, Option<String>)> = items
        .iter()
        .filter(|item| item.declaration.category() == Category::Type)
        .filter(|item| !is_kept(item.tracked, &item.declaration.name))
        .map(|item| {
            (
                item.tracked,
                item.declaration.name.clone(),
                item.package_directory(),
            )
        })
        .collect();
    // 公開の型は `api.rm` に出る。
    let public: HashSet<(Option<Tracked>, &str)> = deltas
        .iter()
        .flat_map(|delta| delta.removed.iter().map(|one| (Some(delta.tracked), one)))
        .filter(|(tracked, one)| one.is_type() && !is_kept(*tracked, &one.name))
        .map(|(tracked, one)| (tracked, one.name.as_str()))
        .collect();
    items.retain(|item| {
        let Some(owner) = item.declaration.owner.clone() else {
            return true;
        };
        let is_value = item.declaration.category() == Category::Value;
        !(is_value && public.contains(&(item.tracked, owner.as_str())))
            && !gone.contains(&(item.tracked, owner, item.package_directory()))
    });
}

impl Removals {
    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(super) fn len(&self) -> usize {
        self.items.len()
    }

    /// 参照の走査とは別に探した、値を持つメンバーを足す。
    pub(super) fn add_fields(&mut self, items: Vec<Removal>) {
        self.items.extend(items);
    }

    /// 参照の走査で探す名前。`count` は、ほかの変更のために探す名前の数。
    pub(super) fn search_names(&mut self, count: usize) -> Vec<String> {
        self.first_name = count;
        self.items
            .iter()
            .flat_map(|item| {
                let owner = item.declaration.owner.clone();
                owner.into_iter().chain([item.declaration.name.clone()])
            })
            .collect()
    }

    /// 検索名 `symbol` は、消した宣言のためだけに探すか。
    pub(super) fn is_only_reason(&self, symbol: usize) -> bool {
        !self.is_empty() && symbol >= self.first_name
    }

    /// `path` のファイルから読む名前。`is_present` は、その名前がファイルに現れるか。
    pub(super) fn wanted(
        &self,
        lang: LangId,
        path: &str,
        source: &[u8],
        is_present: impl Fn(&str) -> bool,
    ) -> Wanted {
        let mut wanted = Wanted::default();
        let Some(tracked) = Tracked::of(lang).filter(|_| !is_test_file_path(path)) else {
            return wanted;
        };
        let mut checked = HashSet::new();
        for item in &self.items {
            let Declaration { name, owner, .. } = &item.declaration;
            if item.tracked != Some(tracked) || !item.may_reach(path) {
                continue;
            }
            let has_name = is_present(name);
            let has_owner = owner.as_deref().is_none_or(&is_present);
            let is_read = match tracked {
                // 継承と埋め込みも見るので、所有型だけが現れるファイルも読む。
                Tracked::Go
                | Tracked::JavaScript
                | Tracked::Php
                | Tracked::Python
                | Tracked::Swift => has_name || has_owner,
                // `new` のようなメソッドはどのファイルにもあるので、使っていそうなファイルに絞る。
                Tracked::Rust => has_name && (has_owner || rust::may_call_method(source, name)),
            };
            if is_read {
                wanted.names.extend(has_name.then(|| name.clone()));
                wanted.names.extend(owner.clone().filter(|_| has_owner));
            } else if has_name && checked.insert(name) && rust::may_declare(source, name) {
                wanted.declared_elsewhere.insert(name.clone());
            }
        }
        wanted
    }

    /// ファイルに残った利用と、同じ名前の宣言を読む。
    pub(super) fn read(
        &self,
        wanted: &Wanted,
        file: &SourceFile<'_, '_>,
        seen: &SeenNames,
    ) -> Option<FileUses> {
        let is_wanted = |name: &str| wanted.names.contains(name);
        let mut content = match Tracked::of(file.lang)? {
            Tracked::Go => Content::Go(go::read(file, &is_wanted)),
            Tracked::JavaScript => Content::JavaScript(js::read(file, &is_wanted)),
            Tracked::Php => Content::Php(php::read(file, &is_wanted)),
            Tracked::Python => Content::Python(python::read(file, &is_wanted, seen)),
            Tracked::Rust => Content::Rust(rust::read(file, &is_wanted, seen)),
            Tracked::Swift => Content::Swift(swift::read(file, &is_wanted)),
        };
        let sites = match &mut content {
            Content::Go(file) => file.sites(),
            Content::JavaScript(file) => file.sites(),
            Content::Php(file) => file.sites(),
            Content::Python(file) => file.sites(),
            Content::Rust(file) => file.sites(),
            Content::Swift(file) => file.sites(),
        };
        if !sites.is_empty() {
            let tests = TestRegions::in_tree(file.path, file.root, file.source, file.lang);
            let callers = EnclosingCallers::collect(file.root, file.source, file.lang);
            for site in sites {
                site.is_test = tests.contains(site.at);
                site.caller = callers.at(site.at.row, site.at.column).map(str::to_owned);
            }
        }
        Some(FileUses {
            path: file.path.to_owned(),
            names: wanted.names.clone(),
            declared_elsewhere: BTreeSet::new(),
            content: Some(content),
        })
    }

    /// 読み終えた全部のファイルから、残った利用を決める。
    pub(super) fn leftovers(
        &self,
        mut files: Vec<FileUses>,
        versions: &Versions<'_>,
    ) -> Vec<Leftover> {
        // 並列に読んだ順に結果が左右されないようにする。
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let mut declared_elsewhere = BTreeSet::new();
        let (mut go, mut php, mut python, mut rust, mut swift) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut js = Vec::new();
        for file in files {
            let FileUses {
                path,
                names,
                declared_elsewhere: declared,
                content,
            } = file;
            declared_elsewhere.extend(declared);
            match content {
                Some(Content::Go(content)) => go.push(Read::new(path, names, content)),
                Some(Content::JavaScript(content)) => js.push(Read::new(path, names, content)),
                Some(Content::Php(content)) => php.push(Read::new(path, names, content)),
                Some(Content::Python(content)) => python.push(Read::new(path, names, content)),
                Some(Content::Rust(content)) => rust.push(Read::new(path, names, content)),
                Some(Content::Swift(content)) => swift.push(Read::new(path, names, content)),
                None => {}
            }
        }
        let mut found = Found {
            removals: self,
            leftovers: BTreeMap::new(),
        };
        go::judge(self, &go, &mut found);
        js::judge(self, &js, versions, &mut found);
        php::judge(self, &php, &mut found);
        python::judge(self, &python, versions, &mut found);
        rust::judge(self, &rust, &declared_elsewhere, versions, &mut found);
        swift::judge(self, &swift, versions, &mut found);
        found.finish()
    }

    fn named(&self, tracked: Tracked, name: &str) -> impl Iterator<Item = (usize, &Removal)> {
        let found = self.by_name.get(name).into_iter().flatten();
        found
            .map(|&index| (index, &self.items[index]))
            .filter(move |(_, item)| item.tracked == Some(tracked))
    }
}

impl Removal {
    /// Go のパッケージのフォルダ。
    fn package_directory(&self) -> Option<String> {
        match &self.place {
            Place::Go(package) => package
                .as_ref()
                .map(|package| package.directory().to_owned()),
            Place::Swift(_) | Place::Php(_) | Place::ByPath => None,
        }
    }

    /// `path` のファイルから、消した宣言を指しえたか。ファイルの中身を読まずに決める。
    fn may_reach(&self, path: &str) -> bool {
        match self.tracked {
            Some(Tracked::Go) => self.package_directory().as_deref() == Some(directory(path)),
            Some(Tracked::Rust) => self.declaration.rust.may_reach(&self.old_path, path),
            Some(Tracked::JavaScript | Tracked::Php | Tracked::Python | Tracked::Swift) | None => {
                true
            }
        }
    }
}

/// ファイルから読む名前。
#[derive(Default)]
pub(super) struct Wanted {
    names: BTreeSet<String>,
    /// 構文解析しないファイルにある、同じ名前の Rust の関数。
    declared_elsewhere: BTreeSet<String>,
}

impl Wanted {
    pub(super) fn contains(&self, name: &str) -> bool {
        self.names.contains(name)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// 構文解析しないファイルから分かったこと。
    pub(super) fn without_reading(&mut self, path: &str) -> Option<FileUses> {
        let declared_elsewhere = std::mem::take(&mut self.declared_elsewhere);
        (!declared_elsewhere.is_empty()).then(|| FileUses {
            path: path.to_owned(),
            names: BTreeSet::new(),
            declared_elsewhere,
            content: None,
        })
    }
}

/// 参照の走査が、消した宣言の名前について分かったこと。
#[derive(Default)]
pub(super) struct SeenNames {
    /// ローカルの束縛を指す位置。
    pub(super) bound: HashSet<Point>,
    /// 識別子の節が無い位置 (属性の文字列に書いた経路と、書式の文字列の中の名前)。
    pub(super) in_text: Vec<(String, Point)>,
}

/// 構文解析したファイル。
pub(super) struct SourceFile<'a, 'tree> {
    pub(super) path: &'a str,
    pub(super) lang: LangId,
    pub(super) root: Node<'tree>,
    pub(super) source: &'a [u8],
}

impl SourceFile<'_, '_> {
    fn text(&self, node: Node<'_>) -> &str {
        node.utf8_text(self.source).unwrap_or_default()
    }
}

/// 名前の現れた位置。
#[derive(Clone, Debug)]
struct Site {
    at: Point,
    is_test: bool,
    /// 囲む関数。
    caller: Option<String>,
}

impl Site {
    fn of(node: Node<'_>) -> Self {
        Self::at(node.start_position())
    }

    fn at(at: Point) -> Self {
        Self {
            at,
            is_test: false,
            caller: None,
        }
    }
}

/// ファイル 1 つから読んだこと。
pub(super) struct FileUses {
    path: String,
    /// 探す名前のうち、ファイルに現れたもの。
    names: BTreeSet<String>,
    declared_elsewhere: BTreeSet<String>,
    content: Option<Content>,
}

enum Content {
    Go(go::File),
    JavaScript(js::File),
    Php(php::File),
    Python(python::File),
    Rust(rust::File),
    Swift(swift::File),
}

/// 言語ごとの読み取りの結果。
struct Read<T> {
    path: String,
    names: BTreeSet<String>,
    content: T,
}

impl<T> Read<T> {
    fn new(path: String, names: BTreeSet<String>, content: T) -> Self {
        Self {
            path,
            names,
            content,
        }
    }

    /// 型の名前 `owner` が現れるファイルか。
    fn mentions(&self, owner: &str) -> bool {
        self.names.contains(owner)
    }
}

/// 残った利用 1 つ。
pub(super) struct Leftover {
    removal: usize,
    path: String,
    line: usize,
    caller: Option<String>,
    is_certain: bool,
}

/// 残った利用を、消した宣言と行ごとに 1 つにまとめる。
struct Found<'a> {
    removals: &'a Removals,
    /// (消した宣言, ファイル, 行) → (囲む関数, 確かか)
    leftovers: BTreeMap<(usize, String, usize), (Option<String>, bool)>,
}

impl Found<'_> {
    /// 同じファイルの中の残りと、テストの中の利用は出さない (署名の変更と同じ)。
    fn add(&mut self, removal: usize, path: &str, site: &Site, is_certain: bool) {
        let item = &self.removals.items[removal];
        if site.is_test || item.path == path {
            return;
        }
        let is_certain = is_certain && !item.declaration.is_doubtful;
        let key = (removal, path.to_owned(), site.at.row);
        let entry = self
            .leftovers
            .entry(key)
            .or_insert_with(|| (site.caller.clone(), is_certain));
        entry.1 |= is_certain;
    }

    fn finish(self) -> Vec<Leftover> {
        self.leftovers
            .into_iter()
            .map(|((removal, path, line), (caller, is_certain))| Leftover {
                removal,
                path,
                line,
                caller,
                is_certain,
            })
            .collect()
    }
}

/// 残った利用を、変更したファイルごとの影響に加える。
pub(super) struct Impacts<'a> {
    removals: &'a Removals,
    by_path: BTreeMap<String, Vec<Leftover>>,
    /// まだ出していない、差分のファイル。
    pending: &'a [DiffFile],
}

impl<'a> Impacts<'a> {
    pub(super) fn new(
        removals: &'a Removals,
        leftovers: Vec<Leftover>,
        diff_files: &'a [DiffFile],
    ) -> Self {
        let mut by_path: BTreeMap<String, Vec<Leftover>> = BTreeMap::new();
        for leftover in leftovers {
            let path = &removals.items[leftover.removal].path;
            by_path.entry(path.clone()).or_default().push(leftover);
        }
        Self {
            removals,
            by_path,
            pending: diff_files,
        }
    }

    /// `impact` のファイルから消した宣言と、残った利用を足す。
    pub(super) fn add_to(&mut self, impact: &mut FileImpact) {
        let Some(leftovers) = self.by_path.remove(&impact.path) else {
            return;
        };
        // Go と TypeScript の型別名は変更の一覧に既にある。利用行だけを足す。
        let modified_types: HashSet<_> = impact
            .affected_symbols
            .iter()
            .filter(|symbol| {
                symbol.change_type == "modified"
                    && symbol.kind == "type"
                    && symbol.qualified_name.is_none()
            })
            .map(|symbol| symbol.name.clone())
            .collect();
        // Python の代入などは import とファイル直下の宣言の両方から同じ利用が届く。
        let mut added = HashSet::new();
        for leftover in &leftovers {
            let removal = &self.removals.items[leftover.removal];
            let declaration = &removal.declaration;
            if removal.change == Change::Modified
                && declaration.kind == "type"
                && declaration.owner.is_none()
                && modified_types.contains(&declaration.name)
            {
                continue;
            }
            if added.insert((
                declaration.at,
                &declaration.name,
                &declaration.owner,
                declaration.kind,
                removal.change,
            )) {
                let owner = declaration.owner.as_ref();
                impact.affected_symbols.push(AffectedSymbol {
                    qualified_name: owner.map(|owner| format!("{owner}.{}", declaration.name)),
                    change_evidence: None,
                    name: declaration.name.clone(),
                    kind: declaration.kind.to_owned(),
                    change_type: match removal.change {
                        Change::Added => "added".to_owned(),
                        Change::Modified => "modified".to_owned(),
                        Change::Removed => "removed".to_owned(),
                    },
                });
            }
        }
        for is_certain in [true, false] {
            for leftover in leftovers
                .iter()
                .filter(|left| left.is_certain == is_certain)
            {
                let removal = &self.removals.items[leftover.removal];
                let name = &removal.declaration.name;
                let is_same_line = |caller: &ImpactedCaller| {
                    caller.path == leftover.path && caller.line == leftover.line
                };
                let mut certain = impact.impacted_callers.iter();
                let is_blocking = is_certain || collector::confidence_filter_disabled();
                if !is_blocking
                    && certain.any(|caller| is_same_line(caller) && caller.symbols.contains(name))
                {
                    continue;
                }
                let callers = if is_blocking {
                    &mut impact.impacted_callers
                } else {
                    &mut impact.low_confidence_callers
                };
                let index = callers.iter().position(is_same_line).unwrap_or_else(|| {
                    callers.push(ImpactedCaller {
                        path: leftover.path.clone(),
                        name: leftover.caller.clone().unwrap_or_else(|| name.clone()),
                        line: leftover.line,
                        symbols: Vec::new(),
                        confidence: (!is_blocking).then(|| "low".to_owned()),
                        removed_symbols: Vec::new(),
                        stale_symbols: Vec::new(),
                    });
                    callers.len() - 1
                });
                let caller = &mut callers[index];
                let unfixed = match removal.change {
                    Change::Added => Some(&mut caller.stale_symbols),
                    Change::Modified => None,
                    Change::Removed => Some(&mut caller.removed_symbols),
                };
                for names in [Some(&mut caller.symbols), unfixed].into_iter().flatten() {
                    if !names.contains(name) {
                        names.push(name.clone());
                        names.sort_unstable();
                    }
                }
            }
        }
        for callers in [
            &mut impact.impacted_callers,
            &mut impact.low_confidence_callers,
        ] {
            callers.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
        }
    }

    /// 差分の順で `path` のファイルより前にある、変更したシンボルの無いファイルから消した宣言の影響。`path` が
    /// `None` なら、残りの全部。
    pub(super) fn before(&mut self, path: Option<&str>) -> Vec<FileImpact> {
        fn shown_path(file: &DiffFile) -> &str {
            if file.new_path == "/dev/null" {
                &file.old_path
            } else {
                &file.new_path
            }
        }
        let end = path.map_or(Some(self.pending.len()), |path| {
            let mut files = self.pending.iter();
            files.position(|file| shown_path(file) == path)
        });
        let Some(end) = end else {
            return Vec::new();
        };
        let (files, pending) = self.pending.split_at(end);
        self.pending = pending;
        let mut impacts = Vec::new();
        for file in files {
            let path = shown_path(file);
            if self.by_path.contains_key(path) {
                let mut impact = FileImpact {
                    path: path.to_owned(),
                    hunks: file.hunks.clone(),
                    affected_symbols: Vec::new(),
                    signature_changes: Vec::new(),
                    impacted_callers: Vec::new(),
                    low_confidence_callers: Vec::new(),
                    informational_callers: Vec::new(),
                };
                self.add_to(&mut impact);
                impacts.push(impact);
            }
        }
        impacts
    }
}

/// 差分の前後。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Side {
    Old,
    New,
}

/// 変更前と変更後のファイル。
pub(super) struct Versions<'a> {
    dir: &'a Path,
    new_side: &'a NewSideSource,
    diff_files: &'a [DiffFile],
    sections: &'a diff::FileSections<'a>,
}

impl<'a> Versions<'a> {
    pub(super) fn new(
        dir: &'a Path,
        new_side: &'a NewSideSource,
        diff_files: &'a [DiffFile],
        sections: &'a diff::FileSections<'a>,
    ) -> Self {
        Self {
            dir,
            new_side,
            diff_files,
            sections,
        }
    }

    /// `side` の版の `path`。その版に無いファイルと読めないファイルは `None`。
    pub(super) fn read(&self, side: Side, path: &str) -> Option<Vec<u8>> {
        let read_new = |path: &str| {
            let source = self.new_side.read_checked(self.dir, path)?;
            Some(source.to_vec())
        };
        if side == Side::New {
            return read_new(path);
        }
        let mut files = self.diff_files.iter();
        if let Some(file) = files.find(|file| file.old_path == path) {
            if file.new_path == "/dev/null" {
                return file.deleted_old_source.clone();
            }
            let new = read_new(&file.new_path)?;
            let section = self.sections.get(&file.new_path);
            return diff::reconstruct_old_source(&section, &file.new_path, &new)
                .map(|old| old.source);
        }
        let is_added = self.diff_files.iter().any(|file| file.new_path == path);
        (!is_added).then(|| read_new(path)).flatten()
    }
}

/// `/` 区切りのパスの、ファイルの名前を除いた部分。
pub(super) fn directory(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(directory, _)| directory)
}

pub(super) fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .collect()
}

/// 空白をそろえた綴り。
fn compact(node: Node<'_>, source: &[u8]) -> String {
    let words = node.utf8_text(source).unwrap_or_default();
    words.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 読んだファイルに書いた、型の継承元・プロトコル・トレイト。
#[derive(Default)]
struct Inheritance<'a>(HashMap<&'a str, BTreeSet<&'a str>>);

/// 型 `ty` が、消したメンバーの持ち主を継承するか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kinship {
    /// 持ち主か、それを継承する型。
    Related,
    /// 継承元を辿り切っても着かない。
    Unrelated,
    /// 宣言を読んでいない型から先が分からない。
    Unknown,
}

impl<'a> Inheritance<'a> {
    /// 型 `ty` の宣言。`parent` が `None` なら、継承元の無い宣言。
    fn add(&mut self, ty: &'a str, parent: Option<&'a str>) {
        self.0.entry(ty).or_default().extend(parent);
    }

    /// `ty` と、辿れる継承元。
    fn ancestors<'s>(&'s self, ty: &'s str) -> BTreeSet<&'s str> {
        let mut found = BTreeSet::new();
        let mut open = vec![ty];
        while let Some(ty) = open.pop() {
            if found.insert(ty)
                && let Some(parents) = self.0.get(ty)
            {
                open.extend(parents.iter().copied());
            }
        }
        found
    }

    fn kinship(&self, ty: &str, owner: &str) -> Kinship {
        let ancestors = self.ancestors(ty);
        if ancestors.contains(owner) {
            Kinship::Related
        } else if ancestors.iter().all(|ty| self.0.contains_key(ty)) {
            Kinship::Unrelated
        } else {
            Kinship::Unknown
        }
    }
}

/// 型の名前が 1 つに決まる変数の型。同じ名前の宣言がいくつかあって型が違えば `None`。
struct LocalTypes<T = String>(HashMap<String, Option<T>>);

impl<T> Default for LocalTypes<T> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<T: PartialEq> LocalTypes<T> {
    fn add(&mut self, name: &str, ty: Option<T>) {
        match self.0.get_mut(name) {
            Some(known) if *known != ty => *known = None,
            Some(_) => {}
            None => {
                self.0.insert(name.to_owned(), ty);
            }
        }
    }

    /// `name` の変数の型。外側の `None` は、変数が無いとき。
    fn get(&self, name: &str) -> Option<Option<&T>> {
        self.0.get(name).map(Option::as_ref)
    }
}
