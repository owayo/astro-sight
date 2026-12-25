//! 見出しに書いた名前の指す先を決める、ファイルの中の宣言と import。
//!
//! 見出しの字句が同じでも、型の別名や import を同時に変えると別の型を指す。関数の中の宣言は、見出しの
//! 名前に効かないので数えない。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

use super::Side;
use super::header::{as_name, is_comment, is_literal};
use super::rules::{Binds, Rules, callable_body, function_value_kinds};

/// 宣言や import 1 つの字句。
type Fragment<'a> = Vec<&'a str>;

/// 名前ごとの、束縛する宣言と import。
#[derive(Default)]
pub(super) struct Bindings<'a> {
    fragments: Vec<Fragment<'a>>,
    named: HashMap<&'a str, Vec<usize>>,
    /// 名前を書かずに持ち込む import (`import a.*`・`#include`)。
    open: Vec<usize>,
}

impl<'a> Bindings<'a> {
    /// `wanted` の名前を束縛するものを、ファイルに並ぶ順に集める。
    pub(super) fn collect(
        lang: LangId,
        rules: &Rules,
        side: Side<'a>,
        wanted: &HashSet<&str>,
    ) -> Self {
        let mut bindings = Self::default();
        let source = side.source;
        let _: ControlFlow<()> = walk_preorder(side.root, Children::Named, |node, _| {
            if is_comment(node) || is_callable(node, lang) {
                return ControlFlow::Continue(Walk::Skip);
            }
            let Some(&(_, binds)) = rules.bindings.iter().find(|(kind, _)| *kind == node.kind())
            else {
                return ControlFlow::Continue(Walk::Descend);
            };
            if node.kind() == "import_statement" && lang != LangId::Python {
                bindings.js_import(node, source, wanted);
                return ControlFlow::Continue(Walk::Skip);
            }
            if !binds_names(node) {
                return ControlFlow::Continue(Walk::Descend);
            }
            let mut names = Vec::new();
            match binds {
                Binds::Field(field) => {
                    let mut cursor = node.walk();
                    for name in node.children_by_field_name(field, &mut cursor) {
                        names.extend(names_in(name, source));
                    }
                }
                Binds::Child(kind) => {
                    let mut cursor = node.walk();
                    let child = node
                        .named_children(&mut cursor)
                        .find(|child| child.kind() == kind);
                    names.extend(child.and_then(|child| names_in(child, source).first().copied()));
                }
                Binds::Every if node.kind() == "import_spec" => {
                    names = go_package_names(node, source);
                }
                Binds::Every => names = names_in(node, source),
            }
            let is_open = matches!(binds, Binds::Every) && imports_any_name(node, lang, source);
            names.retain(|name| wanted.contains(name));
            if is_open || !names.is_empty() {
                bindings.record(names, is_open, words(node, lang, source));
            }
            ControlFlow::Continue(Walk::Descend)
        });
        bindings
    }

    fn record(&mut self, names: Vec<&'a str>, is_open: bool, fragment: Fragment<'a>) {
        let index = self.fragments.len();
        self.fragments.push(fragment);
        for name in names {
            let known = self.named.entry(name).or_default();
            if known.last() != Some(&index) {
                known.push(index);
            }
        }
        if is_open {
            self.open.push(index);
        }
    }

    /// 取り込む名前ごとに分ける。同じ文にほかの名前を足しても、指す先は変わらない。
    fn js_import(&mut self, statement: Node<'a>, source: &'a [u8], wanted: &HashSet<&str>) {
        let from: Fragment<'a> = statement
            .child_by_field_name("source")
            .and_then(|from| from.utf8_text(source).ok())
            .map(|from| from.trim_matches(['\'', '"']))
            .into_iter()
            .collect();
        let _: ControlFlow<()> = walk_preorder(statement, Children::Named, |node, _| {
            let local = match node.kind() {
                "import_specifier" => node
                    .child_by_field_name("alias")
                    .or_else(|| node.child_by_field_name("name")),
                "namespace_import" | "import_require_clause" | "identifier" => Some(node),
                _ => return ControlFlow::Continue(Walk::Descend),
            };
            let mut names = local.map_or_else(Vec::new, |local| names_in(local, source));
            names.retain(|name| wanted.contains(name));
            if !names.is_empty() {
                let mut fragment = from.clone();
                fragment.push(node.kind());
                fragment.extend(leaves(node, source, |_| false));
                self.record(names, false, fragment);
            }
            ControlFlow::Continue(Walk::Skip)
        });
    }

    fn of(&self, name: &str) -> impl Iterator<Item = &Fragment<'a>> {
        let indices = self.named.get(name).map_or(&[][..], Vec::as_slice);
        indices.iter().map(|&index| &self.fragments[index])
    }

    /// 宣言 `own` と、見出しに書いた `names` の指す先が同じか。`assumed` は、標準の注釈とみなした名前。
    pub(super) fn agree(&self, new: &Self, own: &str, names: &[&str], assumed: &[&str]) -> bool {
        self.of(own).eq(new.of(own))
            && names.iter().all(|name| self.of(name).eq(new.of(name)))
            && (names.iter().all(|name| *name == own) || self.open().eq(new.open()))
            && assumed
                .iter()
                .all(|name| self.of(name).next().is_none() && new.of(name).next().is_none())
    }

    fn open(&self) -> impl Iterator<Item = &Fragment<'a>> {
        self.open.iter().map(|&index| &self.fragments[index])
    }
}

/// 中の宣言が、見出しの名前に効かない関数か。
fn is_callable(node: Node<'_>, lang: LangId) -> bool {
    callable_body(node, lang).is_some() || function_value_kinds(lang).contains(&node.kind())
}

/// 表の種別のうち、名前を束縛しない書き方を除く。
fn binds_names(node: Node<'_>) -> bool {
    match node.kind() {
        // 宣言を公開する文の名前は、宣言が束縛する。
        "export_statement" => node.child_by_field_name("declaration").is_none(),
        // `struct s value` は、型の利用。
        "class_specifier" | "struct_specifier" | "enum_specifier" | "union_specifier" => {
            node.child_by_field_name("body").is_some()
        }
        // Swift の extension は、型を宣言しない。
        "class_declaration" => {
            let mut cursor = node.walk();
            !node
                .children(&mut cursor)
                .any(|child| child.kind() == "extension")
        }
        _ => true,
    }
}

/// 名前を書かずに、どの名前でも持ち込みうる import か。
fn imports_any_name(node: Node<'_>, lang: LangId, source: &[u8]) -> bool {
    let has_child = |kind: &str| {
        let mut cursor = node.walk();
        node.children(&mut cursor).any(|child| child.kind() == kind)
    };
    match node.kind() {
        "import_declaration" => lang == LangId::Swift || has_child("asterisk"),
        "import_header" => source[node.byte_range()].contains(&b'*'),
        "import_from_statement" => has_child("wildcard_import"),
        "import_spec" => node
            .child_by_field_name("name")
            .is_some_and(|name| name.kind() == "dot"),
        "using_directive" => node.child_by_field_name("name").is_none(),
        "using_declaration" => has_child("namespace"),
        "preproc_include" | "using_namespace_declaration" => true,
        "call" => node.child_by_field_name("method").is_some_and(|method| {
            matches!(
                &source[method.byte_range()],
                b"require"
                    | b"require_relative"
                    | b"load"
                    | b"include"
                    | b"extend"
                    | b"prepend"
                    | b"using"
            )
        }),
        _ => false,
    }
}

/// Go の import が束縛するパッケージの名前。別名が無ければ、経路のどの語かは中を読まないと分からない。
fn go_package_names<'a>(spec: Node<'a>, source: &'a [u8]) -> Vec<&'a str> {
    if let Some(name) = spec.child_by_field_name("name") {
        return names_in(name, source);
    }
    spec.child_by_field_name("path")
        .and_then(|path| path.utf8_text(source).ok())
        .into_iter()
        .flat_map(|path| path.split(|c: char| !(c.is_alphanumeric() || c == '_')))
        .filter(|word| !word.is_empty())
        .collect()
}

fn names_in<'a>(node: Node<'a>, source: &'a [u8]) -> Vec<&'a str> {
    let mut names = Vec::new();
    let _: ControlFlow<()> = walk_preorder(node, Children::Named, |node, _| {
        if is_comment(node) {
            return ControlFlow::Continue(Walk::Skip);
        }
        if node.child_count() == 0 {
            names.extend(node.utf8_text(source).ok().and_then(as_name));
        }
        ControlFlow::Continue(Walk::Descend)
    });
    names
}

/// 宣言の字句。型の宣言は見出しだけで、メンバーは別に数える。
fn words<'a>(node: Node<'a>, lang: LangId, source: &'a [u8]) -> Fragment<'a> {
    let body = node.child_by_field_name("body");
    leaves(node, source, |inner| {
        Some(inner) == body || inner.kind().ends_with("_body") || is_callable(inner, lang)
    })
}

fn leaves<'a>(
    node: Node<'a>,
    source: &'a [u8],
    mut skips: impl FnMut(Node<'a>) -> bool,
) -> Fragment<'a> {
    let mut words = Vec::new();
    let _: ControlFlow<()> = walk_preorder(node, Children::All, |inner, depth| {
        if is_comment(inner) || (depth > 0 && skips(inner)) {
            return ControlFlow::Continue(Walk::Skip);
        }
        if inner.child_count() == 0 || is_literal(inner.kind()) {
            // 読めない綴りは、どの宣言とも同じにしない。
            words.push(inner.utf8_text(source).unwrap_or("\u{fffd}"));
            return ControlFlow::Continue(Walk::Skip);
        }
        ControlFlow::Continue(Walk::Descend)
    });
    words
}
