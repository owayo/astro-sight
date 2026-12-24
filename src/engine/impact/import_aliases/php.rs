//! PHP の `use function Demo\convert as conv;`。

use std::ops::{ControlFlow, Range};

use tree_sitter::Node;

use super::{AliasImport, Changed, Position, Sources, Uses, is_type};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

pub(super) const IMPORTS: &[&str] = &["namespace_use_declaration"];

/// 名前を持つ、関数・型・定数の宣言。
const FUNCTIONS: &[&str] = &["function_definition"];
const TYPES: &[&str] = &[
    "class_declaration",
    "interface_declaration",
    "trait_declaration",
    "enum_declaration",
];
const CONSTANTS: &[&str] = &["const_element"];

/// 取り込んだ宣言を指さない名前の、親のノード。変数・修飾した名前・ラベル・メソッドの別名。
const OTHER_NAMES: &[&str] = &[
    "variable_name",
    "qualified_name",
    "relative_name",
    "namespace_name",
    "goto_statement",
    "named_label_statement",
    "use_as_clause",
];

/// `use` が取り込むもの。同じ名前の関数・型・定数は別の宣言で、使う位置も違う。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Function,
    Type,
    Constant,
}

pub(super) struct Origin {
    kind: Kind,
    /// 先頭の `\` を除いた名前空間。
    namespace: String,
}

pub(super) fn read<'a>(
    ancestors: &[Node<'_>],
    name: Node<'_>,
    source: &'a [u8],
) -> Option<AliasImport<'a>> {
    let mut outer = ancestors.iter().rev().copied();
    let mut clause = outer.next()?;
    let mut inner = None;
    if clause.kind() == "qualified_name" {
        inner = clause.child_by_field_name("prefix");
        clause = outer.next()?;
    }
    if clause.kind() != "namespace_use_clause" {
        return None;
    }
    let alias = clause
        .child_by_field_name("alias")
        .filter(|alias| *alias != name)?;
    // `use Demo\{function convert as conv, Rates as R};` では、名前空間の前半を外側に書く。
    let mut statement = outer.next()?;
    let mut prefix = None;
    if statement.kind() == "namespace_use_group" {
        statement = outer.next()?;
        prefix = child(statement, "namespace_name");
    }
    let origin = Origin {
        kind: kind(clause)
            .or_else(|| kind(statement))
            .unwrap_or(Kind::Type),
        namespace: prefix
            .into_iter()
            .chain(inner)
            .map(|path| namespace(path, source))
            .collect::<Vec<_>>()
            .join("\\"),
    };
    let text = |node: Node<'_>| node.utf8_text(source).ok();
    let (local, imported) = (text(alias)?, text(name)?);
    (!origin.is_same_name(local, imported)).then(|| AliasImport {
        local: local.into(),
        scope: scope(statement, outer.next()),
        origin: super::Origin::Php(origin),
    })
}

impl Origin {
    pub(super) fn uses(&self, changed: &Changed<'_>, sources: &mut Sources<'_>) -> Option<Uses> {
        let imports = |kind: &&str| match self.kind {
            Kind::Function => *kind == "function",
            Kind::Type => is_type(kind),
            Kind::Constant => *kind == "constant",
        };
        if changed.context.lang_id != LangId::Php || !changed.kinds.iter().any(imports) {
            return None;
        }
        let is_same_namespace = sources.changed(changed).is_none_or(|(tree, source, _)| {
            let declared = namespaces(tree.root_node(), source, self.kind, changed.name);
            declared.is_empty()
                || declared
                    .iter()
                    .any(|namespace| namespace.eq_ignore_ascii_case(&self.namespace))
        });
        is_same_namespace.then_some(Uses {
            call: self.kind == Kind::Function,
            member: false,
            name: self.kind != Kind::Function,
        })
    }

    /// 関数と型の名前は、大文字と小文字を区別しない。
    pub(super) fn is_same_name(&self, left: &str, right: &str) -> bool {
        match self.kind {
            Kind::Function | Kind::Type => left.eq_ignore_ascii_case(right),
            Kind::Constant => left == right,
        }
    }
}

/// 変えたファイルで、`name` を宣言している名前空間。読めなければ空。
fn namespaces(root: Node<'_>, source: &[u8], kind: Kind, name: &str) -> Vec<String> {
    let declarations = match kind {
        Kind::Function => FUNCTIONS,
        Kind::Type => TYPES,
        Kind::Constant => CONSTANTS,
    };
    let mut current = None;
    let mut found = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
        if node.kind() == "namespace_definition" {
            let path = node.child_by_field_name("name");
            current = Some(path.map_or(String::new(), |path| namespace(path, source)));
        } else if declarations.contains(&node.kind())
            && node
                .child_by_field_name("name")
                .or_else(|| node.named_child(0))
                .is_some_and(|declared| declared.utf8_text(source) == Ok(name))
        {
            found.push(current.clone());
        }
        ControlFlow::Continue(Walk::Descend)
    });
    if current.is_none() && root.has_error() {
        // 名前空間の宣言を読み落としているかもしれない。
        return Vec::new();
    }
    found.into_iter().map(Option::unwrap_or_default).collect()
}

/// 別名と同じ綴りの識別子 `node` の使われ方。変えた宣言を指さない名前なら `None`。
pub(super) fn position(node: Node<'_>, parent: Node<'_>) -> Option<Position> {
    let is = |field: &str| parent.child_by_field_name(field) == Some(node);
    match parent.kind() {
        kind if OTHER_NAMES.contains(&kind) => None,
        "function_call_expression" if is("function") => Some(Position::Call),
        // 宣言・メンバー・名前付き引数の名前。
        _ if is("name") => None,
        kind if CONSTANTS.contains(&kind) && parent.named_child(0) == Some(node) => None,
        // `R::RATE` の `RATE`。
        "class_constant_access_expression" if parent.named_child(0) != Some(node) => None,
        _ => Some(Position::Name),
    }
}

/// `use` の種類を決める語。
fn kind(node: Node<'_>) -> Option<Kind> {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .find_map(|child| match child.kind() {
            "function" => Some(Kind::Function),
            "const" => Some(Kind::Constant),
            _ => None,
        })
}

/// `block` の `use` の届く範囲。名前空間を 1 つのファイルに 2 つ書くと、別名は引き継がれない。
fn scope(statement: Node<'_>, block: Option<Node<'_>>) -> Range<usize> {
    let block = block.unwrap_or(statement);
    let mut scope = block.byte_range();
    let mut cursor = block.walk();
    for node in block.named_children(&mut cursor) {
        if node.kind() != "namespace_definition" {
            continue;
        }
        if node.start_byte() > statement.start_byte() {
            scope.end = node.start_byte();
            break;
        }
        scope.start = node.start_byte();
    }
    scope
}

fn child<'tree>(node: Node<'tree>, kind: &str) -> Option<Node<'tree>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find(|child| child.kind() == kind)
}

fn namespace(path: Node<'_>, source: &[u8]) -> String {
    let mut cursor = path.walk();
    path.named_children(&mut cursor)
        .filter(|child| child.kind() == "name")
        .filter_map(|name| name.utf8_text(source).ok())
        .collect::<Vec<_>>()
        .join("\\")
}

#[cfg(test)]
pub(super) fn node_kinds() -> Vec<&'static str> {
    [IMPORTS, FUNCTIONS, TYPES, CONSTANTS, OTHER_NAMES]
        .concat()
        .into_iter()
        .chain([
            "class_constant_access_expression",
            "function_call_expression",
            "name",
            "namespace_definition",
            "namespace_use_clause",
            "namespace_use_group",
        ])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;

    #[test]
    fn php_declarations_belong_to_the_namespace_above_them() {
        for (source, kind, expected) in [
            (
                "namespace Demo;\nfunction convert() {}\n",
                Kind::Function,
                &["Demo"][..],
            ),
            ("function convert() {}\n", Kind::Function, &[""]),
            (
                "namespace Demo\\Shop {\n    if (true) { function convert() {} }\n}\nnamespace {\n    function convert() {}\n}\n",
                Kind::Function,
                &["Demo\\Shop", ""],
            ),
            // 同じ名前の型・メソッド・定数は、関数ではない。
            (
                "namespace A;\nclass convert { function convert() {} const convert = 1; }\nnamespace B;\nfunction convert() {}\n",
                Kind::Function,
                &["B"],
            ),
            (
                "namespace A;\ninterface convert {}\nfunction convert() {}\n",
                Kind::Type,
                &["A"],
            ),
            (
                "namespace A;\nconst convert = 1, other = convert;\n",
                Kind::Constant,
                &["A"],
            ),
            // 名前空間を読めないファイル。
            (
                "namespace ;\nfunction convert() {}\nfunction broken( {\n",
                Kind::Function,
                &[],
            ),
        ] {
            let source = format!("<?php\n{source}");
            let tree = parser::parse_source(source.as_bytes(), LangId::Php).unwrap();
            assert_eq!(
                namespaces(tree.root_node(), source.as_bytes(), kind, "convert"),
                expected,
                "{source}"
            );
        }
    }
}
