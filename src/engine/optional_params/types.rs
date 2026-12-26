//! 関数の見出しに書いた型が、同じ変更で別のものになっていないか。
//!
//! 引数を足しただけに見えても、`type Label = string` を `number` に変えていれば、今までの呼び出しは壊れる。

use std::collections::{BTreeSet, HashMap};
use std::ops::ControlFlow;

use camino::Utf8Path;
use tree_sitter::{Node, Tree};

use super::{Side, node_of};
use crate::engine::callable_contract::declaration_body;
use crate::engine::parser;
use crate::engine::refs::is_identifier_kind;
use crate::engine::symbols::extract_symbols;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;
use crate::models::symbol::{Symbol, SymbolKind};

type Nodes<'a> = HashMap<&'a str, Vec<Node<'a>>>;

/// ファイルに書いた、型の宣言と import。名前で引く。
#[derive(Default)]
pub(super) struct Types<'a> {
    /// 型の宣言と別名。
    declared: Nodes<'a>,
    imported: Nodes<'a>,
}

impl<'a> Types<'a> {
    pub(super) fn read(lang: LangId, side: Side<'a>) -> Self {
        let mut found = Self::default();
        for symbol in side.symbols {
            if is_type(symbol.kind)
                && let Some(node) = node_of(side, symbol)
            {
                found.declared.entry(&symbol.name).or_default().push(node);
            }
        }
        let _: ControlFlow<()> = walk_preorder(side.root, Children::Named, |node, _| {
            let kinds = Aliases::of(lang);
            if kinds.declared.contains(&node.kind()) {
                for name in alias_names(node, side.source) {
                    found.declared.entry(name).or_default().push(node);
                }
            } else if kinds.imported.contains(&node.kind()) {
                for name in identifiers(node, None, side.source) {
                    found.imported.entry(name).or_default().push(node);
                }
            } else {
                // 関数の中の宣言は、見出しに書けない。
                let is_body = declaration_body(node, lang).flatten().is_some();
                return ControlFlow::Continue(if is_body { Walk::Skip } else { Walk::Descend });
            }
            ControlFlow::Continue(Walk::Skip)
        });
        found
    }

    fn nodes(&self, name: &str) -> impl Iterator<Item = Node<'a>> {
        let maps = [&self.declared, &self.imported];
        maps.into_iter()
            .filter_map(move |nodes| nodes.get(name))
            .flatten()
            .copied()
    }
}

fn texts<'a>(nodes: impl Iterator<Item = Node<'a>>, source: &'a [u8]) -> Vec<&'a [u8]> {
    nodes.map(|node| &source[node.byte_range()]).collect()
}

/// `path` のファイルに宣言した型を、`lang` の関数の見出しに書けるか。
pub(crate) fn may_declare_types(lang: LangId, path: &str) -> bool {
    LangId::from_path(Utf8Path::new(path)).is_ok_and(|declaring| {
        lang == declaring
            || matches!(
                (lang, declaring),
                (LangId::Typescript, LangId::Tsx)
                    | (LangId::Tsx, LangId::Typescript)
                    | (LangId::Kotlin, LangId::Java)
                    | (LangId::Cpp, LangId::C)
            )
    })
}

/// `path` のファイルを `old` から `new` に変えたときに、宣言の変わった型と別名の名前。構文を読めなければ `None`。
pub(crate) fn changed_types(path: &str, old: &[u8], new: &[u8]) -> Option<BTreeSet<String>> {
    let declaring = LangId::from_path(Utf8Path::new(path)).ok()?;
    let parse = |source: &[u8]| {
        let tree = parser::parse_source(source, declaring).ok()?;
        let symbols = extract_symbols(tree.root_node(), source, declaring).ok()?;
        (!tree.root_node().has_error()).then_some((tree, symbols))
    };
    let (old_file, new_file) = (parse(old)?, parse(new)?);
    let read = |file: &'_ (Tree, Vec<Symbol>), source| {
        let side = Side {
            root: file.0.root_node(),
            source,
            symbols: &file.1,
        };
        let types = Types::read(declaring, side);
        let texts = types.declared.iter().map(|(name, nodes)| {
            let texts = texts(nodes.iter().copied(), source);
            let texts = texts.into_iter().map(<[u8]>::to_owned);
            ((*name).to_owned(), texts.collect::<Vec<_>>())
        });
        texts.collect::<HashMap<_, _>>()
    };
    let (old, new) = (read(&old_file, old), read(&new_file, new));
    let names = old.keys().chain(new.keys());
    let changed = names.filter(|name| old.get(*name) != new.get(*name));
    Some(changed.cloned().collect())
}

/// 関数の宣言 `declaration` の見出しに出る名前。同じファイルの型の宣言に出る名前も、たどって足す。変更前と
/// 宣言の違う型があれば `None`。
pub(super) fn unchanged_mentions<'a>(
    lang: LangId,
    (declaration, container): (Node<'a>, Option<&str>),
    (old, old_types): (Side<'a>, &Types<'a>),
    (new, new_types): (Side<'a>, &Types<'a>),
) -> Option<BTreeSet<String>> {
    let body = declaration_body(declaration, lang).flatten();
    let mut open: Vec<&str> = identifiers(declaration, body, new.source)
        .into_iter()
        .collect();
    let mut found = BTreeSet::new();
    while let Some(name) = open.pop() {
        // 自分の型は、引数を足したこと自体で変わる。
        if Some(name) == container || !found.insert(name.to_owned()) {
            continue;
        }
        if texts(old_types.nodes(name), old.source) != texts(new_types.nodes(name), new.source) {
            return None;
        }
        for node in new_types.nodes(name) {
            open.extend(identifiers(node, None, new.source));
        }
    }
    Some(found)
}

fn is_type(kind: SymbolKind) -> bool {
    match kind {
        SymbolKind::Class
        | SymbolKind::Struct
        | SymbolKind::Enum
        | SymbolKind::Union
        | SymbolKind::Interface
        | SymbolKind::Trait
        | SymbolKind::Type => true,
        SymbolKind::Function
        | SymbolKind::Method
        | SymbolKind::Macro
        | SymbolKind::Constant
        | SymbolKind::Variable
        | SymbolKind::Module
        | SymbolKind::Import
        | SymbolKind::Field
        | SymbolKind::Parameter => false,
    }
}

/// シンボルにならないことのある宣言。
struct Aliases {
    /// 型の別名。
    declared: &'static [&'static str],
    imported: &'static [&'static str],
}

impl Aliases {
    fn of(lang: LangId) -> Self {
        let (declared, imported): (&[&str], &[&str]) = match lang {
            LangId::Typescript | LangId::Tsx => {
                (&["type_alias_declaration"], &["import_statement"])
            }
            LangId::Kotlin => (&["type_alias"], &["import_header"]),
            LangId::Swift => (&["typealias_declaration"], &[]),
            LangId::CSharp => (&[], &["using_directive"]),
            LangId::C | LangId::Cpp => (
                &["alias_declaration", "type_definition"],
                &["using_declaration"],
            ),
            // 見出しに型を書かないか、別名の宣言が無い。
            LangId::Javascript
            | LangId::Ruby
            | LangId::Java
            | LangId::Php
            | LangId::Python
            | LangId::Go
            | LangId::Rust
            | LangId::Zig
            | LangId::Bash
            | LangId::Xojo => (&[], &[]),
        };
        Self { declared, imported }
    }
}

/// 型の別名の宣言 `alias` が付ける名前。
fn alias_names<'a>(alias: Node<'a>, source: &'a [u8]) -> BTreeSet<&'a str> {
    let mut cursor = alias.walk();
    // `typedef struct s { … } s_t, *s_p;`
    let declarators: Vec<_> = alias
        .children_by_field_name("declarator", &mut cursor)
        .collect();
    if !declarators.is_empty() {
        let names = declarators.into_iter();
        return names
            .flat_map(|declarator| identifiers(declarator, None, source))
            .collect();
    }
    let name = alias.child_by_field_name("name").or_else(|| {
        let mut children = alias.named_children(&mut cursor);
        children.find(|child| is_identifier_kind(child.kind()))
    });
    let name = name.and_then(|name| name.utf8_text(source).ok());
    name.into_iter().collect()
}

/// `node` の中の、`skipped` を除いた識別子。
fn identifiers<'a>(
    node: Node<'a>,
    skipped: Option<Node<'a>>,
    source: &'a [u8],
) -> BTreeSet<&'a str> {
    let mut found = BTreeSet::new();
    let _: ControlFlow<()> = walk_preorder(node, Children::Named, |node, _| {
        if Some(node) == skipped {
            return ControlFlow::Continue(Walk::Skip);
        }
        if is_identifier_kind(node.kind()) {
            found.extend(node.utf8_text(source));
        }
        ControlFlow::Continue(Walk::Descend)
    });
    found
}
