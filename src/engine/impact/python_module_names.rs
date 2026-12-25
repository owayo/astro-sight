//! Python のモジュールの直下で束縛する名前。

use std::collections::HashMap;

use tree_sitter::Node;

/// 直下の文の中で、宣言の並ぶ節。関数とクラスの中には入らない。
const BLOCKS: &[&str] = &[
    "block",
    "elif_clause",
    "else_clause",
    "except_clause",
    "except_group_clause",
    "finally_clause",
    "for_statement",
    "if_statement",
    "try_statement",
    "while_statement",
    "with_statement",
];

/// `scope` の直下の文を、`if` や `try` の中も含めて順に渡す。
pub(super) fn visit_statements<'tree>(scope: Node<'tree>, mut visit: impl FnMut(Node<'tree>)) {
    let mut open = vec![scope];
    while let Some(node) = open.pop() {
        for child in super::removed::children(node) {
            if BLOCKS.contains(&child.kind()) {
                open.push(child);
            } else if child.kind() == "decorated_definition" {
                if let Some(definition) = child.child_by_field_name("definition") {
                    visit(definition);
                }
            } else {
                visit(child);
            }
        }
    }
}

/// 代入文 `statement` の左辺の名前。
pub(super) fn assigned_names(statement: Node<'_>) -> Vec<Node<'_>> {
    let children = super::removed::children;
    let mut names = Vec::new();
    let mut assignment = children(statement).into_iter().next();
    while let Some(node) = assignment.filter(|node| node.kind() == "assignment") {
        let mut open: Vec<_> = node.child_by_field_name("left").into_iter().collect();
        while let Some(target) = open.pop() {
            match target.kind() {
                "identifier" => names.push(target),
                "pattern_list" | "tuple_pattern" | "list_pattern" => open.extend(children(target)),
                _ => {}
            }
        }
        assignment = node.child_by_field_name("right");
    }
    names
}

/// 名前を束縛する文の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Binder {
    Function,
    Class,
    Variable,
    /// `from … import …`。
    From,
    /// `from . import …`・`from .rates import …`。
    Relative,
    /// `import …`。
    Module,
}

/// モジュールの直下で束縛する名前。
#[derive(Default)]
pub(crate) struct Bound {
    /// 名前と、最後に束縛する文の種類。
    pub(crate) names: HashMap<String, Binder>,
    /// `from … import *` の、書いてあるモジュール。
    pub(crate) wildcards: Vec<String>,
    /// 見える文のほかに、名前を足しうる (`__getattr__`・`globals()`・`sys.modules`)。
    pub(crate) is_open: bool,
}

pub(crate) fn bound_names(root: Node<'_>, source: &[u8]) -> Bound {
    let mut bound = Bound::default();
    let text = |node: Node<'_>| node.utf8_text(source).unwrap_or_default().to_owned();
    visit_statements(root, |statement| match statement.kind() {
        kind @ ("function_definition" | "class_definition") => {
            let binder = match kind {
                "class_definition" => Binder::Class,
                _ => Binder::Function,
            };
            let name = statement.child_by_field_name("name").map(text);
            bound.names.extend(name.map(|name| (name, binder)));
        }
        "expression_statement" => {
            let names = assigned_names(statement).into_iter().map(text);
            bound
                .names
                .extend(names.map(|name| (name, Binder::Variable)));
        }
        "import_from_statement" | "import_statement" => {
            let module = statement.child_by_field_name("module_name");
            let binder = match module.map(|module| module.kind()) {
                None => Binder::Module,
                Some("relative_import") => Binder::Relative,
                Some(_) => Binder::From,
            };
            let mut cursor = statement.walk();
            for name in statement.children_by_field_name("name", &mut cursor) {
                let local = name.child_by_field_name("alias").map(text);
                let name = text(name);
                let first = name.split('.').next().unwrap_or_default().to_owned();
                bound.names.insert(local.unwrap_or(first), binder);
            }
            let is_wildcard = super::removed::children(statement)
                .iter()
                .any(|child| child.kind() == "wildcard_import");
            bound
                .wildcards
                .extend(module.filter(|_| is_wildcard).map(text));
        }
        _ => {}
    });
    bound.is_open = bound.names.contains_key("__getattr__")
        || [
            &b"globals("[..],
            b"locals(",
            b"vars(",
            b"exec(",
            b"setattr(",
            b"__dict__",
            b"sys.modules",
        ]
        .iter()
        .any(|word| memchr::memmem::find(source, word).is_some());
    bound
}
