//! ファイルに現れた名前のうち、別のファイルの関数を指さないと構文だけで言い切れる位置。
//!
//! 変えた関数と同じ綴りの変数・引数・メンバー・自前の関数を、impact と API の差分の呼び出しから外すために
//! 使う。言い切れない形は残す。構文エラーのあるファイルでは何も決めない。`refs` の出現一覧は変えない。
//! 言語ごとの規則は、その言語のモジュールに書く。

use std::collections::{HashMap, HashSet};
use std::ops::{ControlFlow, Range};

use tree_sitter::{Node, Point};

use super::callable_contract::{Side, declaration_body};
use super::name_ranges::{Bound, NameRanges};
use super::swift_scope;
use super::tree_walk::{Children, Walk, walk_preorder};
use crate::language::{LangId, normalize_identifier};
use crate::models::symbol::{Symbol, SymbolKind};

mod c;
mod csharp;
mod java;
mod js;
mod kotlin;
mod php;
mod ruby;
mod rust;
#[cfg(test)]
mod tests;
mod zig;

/// 変えた関数。旧新とも関数かメソッドの名前だけに作る。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChangedFunction<'a> {
    pub(crate) name: &'a str,
    /// 型に属さない関数か。
    pub(crate) is_free: bool,
    /// Kotlin のパッケージか PHP の名前空間。無いか、読み取れなければ `None`。
    pub(crate) place: Option<&'a str>,
}

/// 関数を宣言した所。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Home {
    /// 型に属さない関数か。
    is_free: bool,
    /// Kotlin のパッケージか PHP の名前空間。
    place: Option<String>,
}

/// 旧新とも関数かメソッドの名前と、それを宣言した所。
#[derive(Default)]
pub(crate) struct ChangedFunctions(HashMap<String, Home>);

impl ChangedFunctions {
    /// `changed` は、新しい側で変えた宣言。プロパティや enum の case を関数に書き換えた変更では、`.open` の
    /// ような呼び出しでない利用が壊れるので、旧新の両方が関数の名前だけを集める。
    pub(crate) fn of<'n>(
        lang: LangId,
        new: Side<'_>,
        changed: impl IntoIterator<Item = &'n Symbol>,
        old: impl FnOnce() -> Option<Side<'n>>,
    ) -> Self {
        if !decides(lang) {
            return Self::default();
        }
        let changed = changed.into_iter().filter(|symbol| {
            lang != LangId::Rust || rust::is_weak_keyword(&normalize_identifier(lang, &symbol.name))
        });
        // 名前 → どの宣言にも当てはまる所。関数でない宣言も変えていれば `None`。
        let mut found: HashMap<&str, Option<Home>> = HashMap::new();
        let level = FileLevel::read(lang, new);
        for symbol in changed {
            let home = level.home(new, symbol);
            found
                .entry(&symbol.name)
                .and_modify(|known| {
                    *known = known.take().zip(home.clone()).map(|(known, home)| Home {
                        is_free: known.is_free && home.is_free,
                        place: known
                            .place
                            .filter(|place| home.place.as_ref() == Some(place)),
                    });
                })
                .or_insert(home);
        }
        found.retain(|_, home| home.is_some());
        let Some(old) = (!found.is_empty()).then(old).flatten() else {
            return Self::default();
        };
        let level = FileLevel::read(lang, old);
        let mut before: HashMap<&str, Vec<Home>> = HashMap::new();
        for symbol in old.symbols {
            if found.contains_key(symbol.name.as_str())
                && let Some(home) = level.home(old, symbol)
            {
                before.entry(&symbol.name).or_default().push(home);
            }
        }
        let homes = found.into_iter().filter_map(|(name, home)| {
            let (home, before) = (home?, before.get(name)?);
            let is_free = home.is_free && before.iter().any(|before| before.is_free);
            let was_here = |place: &String| {
                let mut before = before.iter();
                before.any(|before| before.place.as_ref() == Some(place))
            };
            let place = home.place.filter(|place| is_free && was_here(place));
            let name = normalize_identifier(lang, name).into_owned();
            Some((name, Home { is_free, place }))
        });
        Self(homes.collect())
    }

    /// `name` は、[`normalize_identifier`] を通した名前。
    pub(crate) fn get<'a>(&'a self, name: &'a str) -> Option<ChangedFunction<'a>> {
        let home = self.0.get(name)?;
        Some(ChangedFunction {
            name,
            is_free: home.is_free,
            place: home.place.as_deref(),
        })
    }

    /// 別のファイルへ移した関数を加える。
    pub(crate) fn insert(&mut self, name: String, is_free: bool) {
        let home = Home {
            is_free,
            place: None,
        };
        self.0.insert(name, home);
    }
}

/// 1 つのファイルの、型に属さない宣言を書ける所に直に書いたもの。
struct FileLevel {
    lang: LangId,
    /// ノードの番号 → `places` の番号。
    nodes: HashMap<usize, usize>,
    /// Kotlin のパッケージか PHP の名前空間。
    places: Vec<Option<String>>,
}

impl FileLevel {
    fn read(lang: LangId, side: Side<'_>) -> Self {
        let kinds = file_level_kinds(lang);
        let place = match lang {
            // 名前の無いパッケージの宣言は、ほかのファイルから名前だけで取り込める。
            LangId::Kotlin => {
                Some(kotlin::package(side.root, side.source)).filter(|name| !name.is_empty())
            }
            LangId::Php => Some(String::new()),
            _ => None,
        };
        let mut level = Self {
            lang,
            nodes: HashMap::new(),
            places: vec![place],
        };
        if kinds.is_empty() {
            return level;
        }
        let _: ControlFlow<()> = walk_preorder(side.root, Children::Named, |node, _| {
            if lang == LangId::Php && node.kind() == "namespace_definition" {
                level.places.push(Some(php::namespace(node, side.source)));
            }
            level.nodes.insert(node.id(), level.places.len() - 1);
            let is_level = kinds.contains(&node.kind());
            ControlFlow::Continue(if is_level { Walk::Descend } else { Walk::Skip })
        });
        level
    }

    /// `symbol` が関数かメソッドなら、宣言した所。
    fn home(&self, side: Side<'_>, symbol: &Symbol) -> Option<Home> {
        let point = |at: &crate::models::location::Point| Point::new(at.line, at.column);
        let (start, end) = (point(&symbol.range.start), point(&symbol.range.end));
        let declaration = side.root.descendant_for_point_range(start, end)?;
        let is_function = matches!(symbol.kind, SymbolKind::Function | SymbolKind::Method)
            // `const convert = (value) => value;`
            || declaration.kind() == "variable_declarator"
                && declaration_body(declaration, self.lang).is_some();
        if !is_function {
            return None;
        }
        let place = self
            .nodes
            .get(&declaration.id())
            .filter(|_| !c::is_qualified(declaration));
        Some(Home {
            is_free: place.is_some(),
            place: place.and_then(|&index| self.places[index].clone()),
        })
    }
}

/// 参照の位置から決める規則のある言語か。Go・Python は、それぞれのスコープの判定で決める。Bash の関数と変数は、
/// 綴りで分かれない。
fn decides(lang: LangId) -> bool {
    match lang {
        LangId::C
        | LangId::Cpp
        | LangId::Java
        | LangId::CSharp
        | LangId::Kotlin
        | LangId::Php
        | LangId::Ruby
        | LangId::Zig
        | LangId::Javascript
        | LangId::Typescript
        | LangId::Tsx
        | LangId::Rust
        | LangId::Swift => true,
        LangId::Go | LangId::Python | LangId::Bash | LangId::Xojo => false,
    }
}

/// 型に属さない関数の宣言を囲みうるもの。型に属さない関数が無いか、書いた場所では決められない言語は空。
fn file_level_kinds(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::C | LangId::Cpp => &[
            "translation_unit",
            "namespace_definition",
            "declaration_list",
            "linkage_specification",
            "template_declaration",
            "preproc_if",
            "preproc_ifdef",
            "preproc_else",
            "preproc_elif",
            "preproc_elifdef",
        ],
        LangId::Kotlin | LangId::Swift => &["source_file"],
        LangId::Php => &["program", "namespace_definition", "compound_statement"],
        // 直下の `def` だけが、どこからも名前だけで呼べる。
        LangId::Ruby => &["program"],
        LangId::Javascript | LangId::Typescript | LangId::Tsx => &[
            "program",
            "export_statement",
            "lexical_declaration",
            "variable_declaration",
        ],
        LangId::Rust => &["source_file", "mod_item", "declaration_list"],
        LangId::Java
        | LangId::CSharp
        | LangId::Zig
        | LangId::Go
        | LangId::Python
        | LangId::Bash
        | LangId::Xojo => &[],
    }
}

/// 1 つのファイルの判定。
#[derive(Default)]
pub(crate) struct OwnBindings {
    /// 関数もメソッドも指さない位置。
    not_callable: HashSet<Point>,
    /// 型に属さない関数を指さない位置。メンバーか、ファイル自身の関数を指す。
    not_free: HashSet<Point>,
    /// 修飾の無い関数の名前の位置と、それを書いた場所の番号。
    unqualified: HashMap<Point, usize>,
    /// 型に属さない関数を宣言した位置と、その場所の番号。
    declared: HashMap<Point, usize>,
    places: Vec<Place>,
}

impl OwnBindings {
    /// 位置 `at` の名前が、`changed` を指さないと言い切れるか。
    pub(crate) fn excludes(&self, changed: ChangedFunction<'_>, at: Point) -> bool {
        if self.not_callable.contains(&at) {
            return true;
        }
        if !changed.is_free {
            return false;
        }
        let place = |index: &usize| &self.places[*index];
        self.not_free.contains(&at)
            || changed.place.is_some_and(|changed_place| {
                let written = self.unqualified.get(&at).map(place);
                let declared = self.declared.get(&at).map(place);
                written.is_some_and(|place| !place.may_reach(changed.name, changed_place))
                    || declared.is_some_and(|place| place.name != changed_place)
            })
    }
}

/// 修飾の無い名前を解く場所。Kotlin ではファイル、PHP では `namespace` の区切り 1 つ。
#[derive(Default)]
struct Place {
    /// パッケージか名前空間。
    name: String,
    imports: Vec<Import>,
    /// 条件の付かない、自前の関数の、小文字にした名前 (PHP)。
    functions: HashSet<String>,
    /// 名前がここに無いとき、名前空間の無い関数を指す (PHP)。
    falls_back: bool,
}

/// 関数を名前だけで呼べるようにする import。
enum Import {
    /// 取り込んだ関数の、置き場所・名前・ファイルの中での名前。
    One {
        place: String,
        name: String,
        local: String,
    },
    /// 置き場所の中の全部 (`import demo.*`)。
    All(String),
}

impl Place {
    /// ここに書いた修飾の無い `name` が、`place` の関数を指しうるか。
    fn may_reach(&self, name: &str, place: &str) -> bool {
        if self.name == place {
            return true;
        }
        // PHP の関数の名前は、大文字と小文字を区別しない。
        let is_name = |written: &String| written.eq_ignore_ascii_case(name);
        let is_imported = self.imports.iter().any(|import| match import {
            Import::One {
                place: from,
                name: imported,
                local,
            } => is_name(local) && is_name(imported) && from == place,
            Import::All(from) => from == place,
        });
        is_imported
            || self.falls_back
                && place.is_empty()
                && !self.functions.contains(&name.to_ascii_lowercase())
    }
}

/// `root` のファイルに現れた、`is_wanted` の名前の判定を集める。
pub(crate) fn read(
    root: Node<'_>,
    source: &[u8],
    lang: LangId,
    is_wanted: &dyn Fn(&str) -> bool,
) -> OwnBindings {
    let visit: fn(&mut Reader<'_, '_>, Node<'_>, &[Node<'_>]) = match lang {
        LangId::C | LangId::Cpp => c::visit,
        LangId::Java => java::visit,
        LangId::CSharp => csharp::visit,
        LangId::Kotlin => kotlin::visit,
        LangId::Php => php::visit,
        LangId::Ruby => ruby::visit,
        LangId::Zig => zig::visit,
        LangId::Rust if rust::is_any_wanted(is_wanted) => rust::visit,
        LangId::Javascript | LangId::Typescript | LangId::Tsx => js::visit,
        LangId::Swift => {
            let names = swift_scope::names(root, source, is_wanted);
            return OwnBindings {
                not_callable: names.non_functions,
                not_free: names.members,
                ..OwnBindings::default()
            };
        }
        // [`decides`] でないもの。
        LangId::Go | LangId::Python | LangId::Rust | LangId::Bash | LangId::Xojo => {
            return OwnBindings::default();
        }
    };
    if root.has_error() {
        return OwnBindings::default();
    }
    let mut reader = Reader {
        source,
        lang,
        is_wanted,
        found: OwnBindings::default(),
        bare: Vec::new(),
        variables: HashMap::new(),
        own_functions: HashSet::new(),
        class_functions: HashMap::new(),
        class_calls: Vec::new(),
        receivers: Vec::new(),
        objects: HashMap::new(),
        plain_members: HashMap::new(),
        writes: js::Writes::default(),
    };
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        visit(&mut reader, node, &ancestors);
        ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    reader.finish()
}

/// 変数として読むかもしれない裸の名前。
struct Bare<'s> {
    name: &'s str,
    at: Point,
    start: usize,
    /// 外側の変数を引き継ぐ範囲の始まり。
    scope_start: usize,
}

/// 走査しながら集めるもの。
struct Reader<'s, 'w> {
    source: &'s [u8],
    lang: LangId,
    is_wanted: &'w dyn Fn(&str) -> bool,
    found: OwnBindings,
    bare: Vec<Bare<'s>>,
    /// 探す名前の、変数か引数として見える範囲。
    variables: HashMap<&'s str, NameRanges<Bound>>,
    /// ファイルのどこでも、裸の名前が指す自前の関数。
    own_functions: HashSet<&'s str>,
    /// クラスの始まり → 本体に直に書いたインスタンスメソッド (Ruby)。
    class_functions: HashMap<usize, HashSet<&'s str>>,
    /// インスタンスメソッドの本体に直に書いた呼び出しと、そのクラスの始まり (Ruby)。
    class_calls: Vec<(&'s str, Point, usize)>,
    /// `row.convert` の `convert` と、`row` (JavaScript・TypeScript)。
    receivers: Vec<((&'s str, Point), Bare<'s>)>,
    /// 宣言した名前の見える範囲と、入る値 (JavaScript・TypeScript)。
    objects: HashMap<&'s str, NameRanges<js::Object<'s>>>,
    /// 型と、探す名前のメンバー → 関数を入れられない型か (TypeScript)。
    plain_members: HashMap<(&'s str, &'s str), bool>,
    /// 宣言の後の代入 (JavaScript・TypeScript)。
    writes: js::Writes<'s>,
}

impl<'s> Reader<'s, '_> {
    fn text(&self, node: Node<'_>) -> &'s str {
        node.utf8_text(self.source).unwrap_or_default()
    }

    /// 探す名前なら、その綴り。
    fn wanted(&self, node: Node<'_>) -> Option<&'s str> {
        Some(self.text(node)).filter(|name| (self.is_wanted)(name))
    }

    fn not_callable(&mut self, name: Node<'_>) {
        if self.wanted(name).is_some() {
            self.found.not_callable.insert(name.start_position());
        }
    }

    fn not_free(&mut self, name: Node<'_>) {
        if self.wanted(name).is_some() {
            self.found.not_free.insert(name.start_position());
        }
    }

    /// 変数か引数の宣言 `name`。`range` の中の裸の名前は、それを指す。
    fn variable(&mut self, name: Node<'_>, range: Range<usize>) {
        if let Some(text) = self.wanted(name) {
            self.found.not_callable.insert(name.start_position());
            let ranges = self.variables.entry(text).or_default();
            ranges.add(range, Bound::Variable);
        }
    }

    /// 変えた関数を指すかもしれない宣言 `name`。`range` の中の裸の名前は、外側の変数を指さない。
    fn unknown(&mut self, name: Node<'_>, range: Range<usize>) {
        if let Some(text) = self.wanted(name) {
            let ranges = self.variables.entry(text).or_default();
            ranges.add(range, Bound::Unknown);
        }
    }

    fn bare(&mut self, name: Node<'_>, scope_start: usize) {
        if let Some(text) = self.wanted(name) {
            self.bare.push(Bare {
                name: text,
                at: name.start_position(),
                start: name.start_byte(),
                scope_start,
            });
        }
    }

    /// `value` に `name` と同じ綴りがあるか。変えた関数を入れた変数かもしれない。
    fn mentions(&self, value: Option<Node<'_>>, name: Node<'_>) -> bool {
        value.is_some_and(|value| {
            let value = self.source.get(value.byte_range()).unwrap_or_default();
            memchr::memmem::find(value, self.text(name).as_bytes()).is_some()
        })
    }

    fn finish(mut self) -> OwnBindings {
        for (name, range) in std::mem::take(&mut self.writes.assignable) {
            let bound = if self.writes.may_replace(name) {
                Bound::Unknown
            } else {
                Bound::Variable
            };
            self.variables.entry(name).or_default().add(range, bound);
        }
        self.variables.values_mut().for_each(NameRanges::sort);
        self.objects.values_mut().for_each(NameRanges::sort);
        for bare in &self.bare {
            let ranges = self.variables.get(bare.name);
            match ranges.and_then(|ranges| ranges.bound(bare.scope_start, bare.start)) {
                Some(Bound::Variable) => {
                    self.found.not_callable.insert(bare.at);
                }
                Some(Bound::Unknown) => {}
                None if !self.own_functions.contains(bare.name)
                    || self.writes.may_replace(bare.name) => {}
                // Zig の関数は、型の中に書いたものも、裸の名前では外から指せない。
                None if self.lang == LangId::Zig => {
                    self.found.not_callable.insert(bare.at);
                }
                None => {
                    self.found.not_free.insert(bare.at);
                }
            }
        }
        for (name, at, class) in &self.class_calls {
            let functions = self.class_functions.get(class);
            if functions.is_some_and(|functions| functions.contains(name)) {
                self.found.not_free.insert(*at);
            }
        }
        for ((member, at), receiver) in &self.receivers {
            let ranges = self.objects.get(receiver.name);
            let is_plain = match ranges.and_then(|ranges| ranges.bound(0, receiver.start)) {
                Some(js::Object::Literal) => !self.writes.may_fill(receiver.name, member),
                Some(js::Object::Typed(ty)) => {
                    self.plain_members.get(&(ty, *member)) == Some(&true)
                }
                Some(js::Object::Unknown) | None => false,
            };
            if is_plain {
                self.found.not_callable.insert(*at);
            }
        }
        self.found
    }
}

fn is_field(parent: Node<'_>, field: &str, child: Node<'_>) -> bool {
    parent.child_by_field_name(field) == Some(child)
}

/// コメントを除いた、名前のある子。
fn named_children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .collect()
}

/// `kinds` のうち、いちばん内側の祖先。
fn enclosing<'t>(ancestors: &[Node<'t>], kinds: &[&str]) -> Option<Node<'t>> {
    ancestors
        .iter()
        .rev()
        .find(|node| kinds.contains(&node.kind()))
        .copied()
}
