//! C#。括弧の無い `Convert` もメソッドを指すので、変数か引数に隠れた名前と、メソッドを書けない位置だけを外す。
//!
//! 変数は、宣言したブロックの全体で単純名を取る。

use tree_sitter::Node;

use super::{Reader, enclosing, is_field, named_children};

/// 引数の見える範囲になる宣言。record とクラスの引数はプロパティにもなるので、範囲を決めない。
pub(super) const FUNCTIONS: &[&str] = &[
    "method_declaration",
    "constructor_declaration",
    "local_function_statement",
    "lambda_expression",
    "anonymous_method_expression",
    "indexer_declaration",
    "operator_declaration",
];

pub(super) const STATEMENTS: &[&str] = &["for_statement", "using_statement", "fixed_statement"];

/// 名前が型のメンバーになる宣言。
pub(super) const MEMBERS: &[&str] = &[
    "property_declaration",
    "event_declaration",
    "enum_member_declaration",
];

pub(super) fn visit(reader: &mut Reader<'_, '_>, node: Node<'_>, ancestors: &[Node<'_>]) {
    let outer = |depth: usize| ancestors.iter().rev().nth(depth).copied();
    match node.kind() {
        "parameter" => {
            let owner = outer(1).filter(|owner| FUNCTIONS.contains(&owner.kind()));
            if let Some(name) = node.child_by_field_name("name") {
                match owner {
                    Some(owner) => reader.variable(name, owner.byte_range()),
                    None => reader.not_callable(name),
                }
            }
        }
        // `Convert => Convert + 1`
        "implicit_parameter" => {
            if let Some(lambda) = outer(0) {
                reader.variable(node, lambda.byte_range());
            }
        }
        "variable_declarator" => {
            let Some(name) = node.child_by_field_name("name") else {
                return;
            };
            let scope = outer(1).and_then(|statement| match statement.kind() {
                "local_declaration_statement" => enclosing(ancestors, &["block", "switch_section"]),
                kind if STATEMENTS.contains(&kind) => Some(statement),
                _ => None,
            });
            let value = named_children(node)
                .into_iter()
                .find(|child| *child != name);
            match scope {
                Some(scope) if reader.mentions(value, name) => {
                    reader.not_callable(name);
                    reader.unknown(name, scope.byte_range());
                }
                Some(scope) => reader.variable(name, scope.byte_range()),
                None => reader.not_callable(name),
            }
        }
        "foreach_statement" => {
            if let Some(name) = node
                .child_by_field_name("left")
                .filter(|name| name.kind() == "identifier")
            {
                reader.variable(name, node.byte_range());
            }
        }
        "catch_declaration" => {
            if let (Some(name), Some(clause)) = (node.child_by_field_name("name"), outer(0)) {
                reader.variable(name, clause.byte_range());
            }
        }
        "identifier" => identifier(reader, node, outer(0), outer(1)),
        _ => {}
    }
}

fn identifier(
    reader: &mut Reader<'_, '_>,
    node: Node<'_>,
    parent: Option<Node<'_>>,
    outer: Option<Node<'_>>,
) {
    let Some(parent) = parent else {
        return;
    };
    let is = |field: &str| is_field(parent, field, node);
    match parent.kind() {
        "member_access_expression" if is("name") => {
            if outer.is_some_and(|outer| needs_value(reader, parent, outer)) {
                reader.not_callable(node);
            }
        }
        // `Convert.ToInt32(x)` の `Convert` は、型か値。
        "member_access_expression" => reader.not_callable(node),
        kind if MEMBERS.contains(&kind) && is("name") => reader.not_callable(node),
        // 名前付き引数。
        "argument" if is("name") => reader.not_callable(node),
        _ if needs_value(reader, node, parent) => reader.not_callable(node),
        "qualified_name"
        | "generic_name"
        | "member_binding_expression"
        | "using_directive"
        | "alias_qualified_name" => {}
        "method_declaration" | "local_function_statement" if is("name") => {}
        _ if is("type") || is("returns") => reader.not_callable(node),
        _ => reader.bare(node, 0),
    }
}

/// `outer` の中の `operand` が、代入や計算の相手のように、メソッドを書けない位置か。
fn needs_value(reader: &Reader<'_, '_>, operand: Node<'_>, outer: Node<'_>) -> bool {
    let is = |field: &str| is_field(outer, field, operand);
    match outer.kind() {
        "assignment_expression" => is("left"),
        "member_access_expression" | "element_access_expression" => is("expression"),
        // `&Convert` は、関数ポインター。
        "prefix_unary_expression" => !reader.text(outer).starts_with('&'),
        // `Convert!` は、null でないことの印。
        "postfix_unary_expression" => !reader.text(outer).ends_with('!'),
        "binary_expression" => {
            let operator = outer.child_by_field_name("operator");
            match operator.map_or("", |operator| reader.text(operator)) {
                "*" | "/" | "%" | "<" | ">" | "<=" | ">=" | "&&" | "||" | "&" | "|" | "^"
                | "<<" | ">>" => true,
                // デリゲートは、メソッドを足し引きできる。
                "+" | "-" => named_children(outer).iter().any(|other| {
                    matches!(
                        other.kind(),
                        "integer_literal" | "real_literal" | "string_literal"
                    )
                }),
                _ => false,
            }
        }
        _ => false,
    }
}
