//! C と C++。変数は、宣言子の終わりからブロックの終わりまで、同じ名前の関数を隠す。
//!
//! C++ の自前の関数は、多重定義と、引数の型の名前空間を探す規則 (ADL) があるので決めない。

use tree_sitter::Node;

use super::{Reader, named_children};
use crate::language::LangId;

/// 変数の見える範囲を決めるもの。
pub(super) const SCOPES: &[&str] = &[
    "compound_statement",
    "for_statement",
    "if_statement",
    "while_statement",
    "switch_statement",
    "translation_unit",
];

/// 別の構成では、中の宣言が無くなりうるもの。
pub(super) const CONDITIONS: &[&str] = &[
    "preproc_if",
    "preproc_ifdef",
    "preproc_else",
    "preproc_elif",
    "preproc_elifdef",
];

/// 初期値が無くても、変数の宣言だと分かる型。typedef した型では、関数の宣言かもしれない。
pub(super) const VALUE_TYPES: &[&str] = &[
    "primitive_type",
    "sized_type_specifier",
    "struct_specifier",
    "union_specifier",
    "enum_specifier",
];

pub(super) const PARAMETERS: &[&str] = &["parameter_declaration", "optional_parameter_declaration"];

pub(super) fn visit(reader: &mut Reader<'_, '_>, node: Node<'_>, ancestors: &[Node<'_>]) {
    let parent = ancestors.last().copied();
    match node.kind() {
        "field_identifier" => reader.not_free(node),
        "identifier" => {
            let is_qualified = parent.is_some_and(|parent| {
                matches!(parent.kind(), "qualified_identifier" | "template_function")
            });
            if !is_qualified {
                reader.bare(node, 0);
            }
        }
        "enumerator" => {
            if let Some(name) = node.child_by_field_name("name") {
                reader.not_callable(name);
            }
        }
        kind if PARAMETERS.contains(&kind) => {
            // 本体の無い宣言にも、引数の名前を書ける。
            if let Some(name) = node.child_by_field_name("declarator").and_then(variable) {
                reader.not_callable(name);
            }
        }
        "function_definition" => {
            let declarator = function_declarator(node);
            let list =
                declarator.and_then(|declarator| declarator.child_by_field_name("parameters"));
            parameters(reader, list, node);
            let is_static = named_children(node).iter().any(|child| {
                child.kind() == "storage_class_specifier" && reader.text(*child) == "static"
            });
            // 直下の `static` 関数は、同じ翻訳単位に同じ名前の別の関数を置けない。
            if reader.lang == LangId::C
                && is_static
                && parent.is_some_and(|parent| parent.kind() == "translation_unit")
                && let Some(name) = declarator
                    .and_then(|declarator| declarator.child_by_field_name("declarator"))
                    .and_then(|name| reader.wanted(name))
            {
                reader.own_functions.insert(name);
            }
        }
        "lambda_expression" => {
            let list = node
                .child_by_field_name("declarator")
                .and_then(|declarator| declarator.child_by_field_name("parameters"));
            parameters(reader, list, node);
        }
        "catch_clause" | "template_declaration" => {
            parameters(reader, node.child_by_field_name("parameters"), node);
        }
        "lambda_capture_initializer" => {
            let name = node.child_by_field_name("left");
            let lambda = super::enclosing(ancestors, &["lambda_expression"]);
            if let (Some(name), Some(lambda)) = (name, lambda) {
                let range = name.end_byte()..lambda.end_byte();
                if reader.mentions(node.child_by_field_name("right"), name) {
                    reader.unknown(name, range);
                } else {
                    reader.variable(name, range);
                }
            }
        }
        "for_range_loop" => {
            for name in node
                .child_by_field_name("declarator")
                .map_or(Vec::new(), names)
            {
                reader.variable(name, name.end_byte()..node.end_byte());
            }
        }
        "declaration" => declaration(reader, node, ancestors),
        _ => {}
    }
}

fn parameters(reader: &mut Reader<'_, '_>, list: Option<Node<'_>>, scope: Node<'_>) {
    for parameter in list.map_or(Vec::new(), named_children) {
        if PARAMETERS.contains(&parameter.kind())
            && let Some(name) = parameter
                .child_by_field_name("declarator")
                .and_then(variable)
        {
            reader.variable(name, name.end_byte()..scope.end_byte());
        }
    }
}

fn declaration(reader: &mut Reader<'_, '_>, declaration: Node<'_>, ancestors: &[Node<'_>]) {
    let has_value_type = declaration
        .child_by_field_name("type")
        .is_some_and(|ty| VALUE_TYPES.contains(&ty.kind()));
    // 条件の中の宣言は、無くなる構成がありうる。
    let scope = ancestors
        .iter()
        .rev()
        .find(|node| SCOPES.contains(&node.kind()) || CONDITIONS.contains(&node.kind()))
        .filter(|node| SCOPES.contains(&node.kind()));
    let mut cursor = declaration.walk();
    let declarators: Vec<_> = declaration
        .children_by_field_name("declarator", &mut cursor)
        .collect();
    for declarator in declarators {
        let value = declarator
            .child_by_field_name("value")
            .or_else(|| declaration.child_by_field_name("value"));
        let is_plain = declarator.kind() == "identifier";
        let may_be_function = is_plain && value.is_none() && !has_value_type;
        let function = may_be_function
            .then_some(declarator)
            .or_else(|| function_name(declarator));
        if let Some(name) = function {
            let end = scope.map_or(name.end_byte(), |scope| scope.end_byte());
            reader.unknown(name, name.start_byte()..end);
            continue;
        }
        for name in names(declarator) {
            let Some(scope) = scope else {
                reader.not_callable(name);
                continue;
            };
            let range = name.end_byte()..scope.end_byte();
            if reader.mentions(value, name) {
                reader.not_callable(name);
                reader.unknown(name, range);
            } else {
                reader.variable(name, range);
            }
        }
    }
}

/// 宣言子に書いた変数の名前。`auto [a, b]` では全部。
fn names(declarator: Node<'_>) -> Vec<Node<'_>> {
    let mut inner = declarator;
    while let Some(next) = inner_declarator(inner) {
        inner = next;
    }
    if inner.kind() == "structured_binding_declarator" {
        return named_children(inner);
    }
    variable(declarator).into_iter().collect()
}

/// 宣言子が変数のものなら、その名前。`int convert(int)` のような関数の宣言なら `None`。
fn variable(declarator: Node<'_>) -> Option<Node<'_>> {
    let mut current = declarator;
    loop {
        if current.kind() == "identifier" {
            return Some(current);
        }
        if current.kind() == "function_declarator" {
            // `int (*convert)(int)` は、関数ポインターの変数。
            let inner = current.child_by_field_name("declarator")?;
            let is_pointer = inner.kind() == "parenthesized_declarator"
                && named_children(inner)
                    .iter()
                    .any(|child| child.kind() == "pointer_declarator");
            if !is_pointer {
                return None;
            }
        }
        current = inner_declarator(current)?;
    }
}

/// 宣言子が `int convert(int)` のような関数のものなら、その名前。
fn function_name(declarator: Node<'_>) -> Option<Node<'_>> {
    if variable(declarator).is_some() {
        return None;
    }
    let mut inner = declarator;
    while let Some(next) = inner_declarator(inner) {
        inner = next;
    }
    Some(inner).filter(|name| name.kind() == "identifier")
}

fn inner_declarator(node: Node<'_>) -> Option<Node<'_>> {
    node.child_by_field_name("declarator").or_else(|| {
        matches!(
            node.kind(),
            "parenthesized_declarator" | "reference_declarator"
        )
        .then(|| named_children(node).last().copied())
        .flatten()
    })
}

/// `int Rates::convert(int)` のように、名前を修飾した関数の定義か。型のメンバーかもしれない。
pub(super) fn is_qualified(declaration: Node<'_>) -> bool {
    declaration.kind() == "function_definition"
        && function_declarator(declaration)
            .and_then(|declarator| declarator.child_by_field_name("declarator"))
            .is_some_and(|name| name.kind() == "qualified_identifier")
}

/// 関数の、名前と引数を直に持つ宣言子。`int (*pick(int a))(int)` の外側の宣言子は、戻り値の型の一部。
fn function_declarator(definition: Node<'_>) -> Option<Node<'_>> {
    let mut current = definition.child_by_field_name("declarator")?;
    loop {
        let inner = inner_declarator(current);
        if current.kind() == "function_declarator"
            && inner.is_none_or(|inner| inner.kind() != "parenthesized_declarator")
        {
            return Some(current);
        }
        current = inner?;
    }
}
