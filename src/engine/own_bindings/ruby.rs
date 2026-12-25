//! Ruby。裸の `convert` は、同じ範囲の前の方に代入か引数があれば変数、無ければメソッドの呼び出しになる。
//!
//! 引数か括弧の付いた `convert(1)` と `self.convert` は、変数があってもメソッドを呼ぶ。直下の `def` は、どの
//! オブジェクトからも `self` だけに呼べる非公開のメソッドになる。

use tree_sitter::{Node, Point};

use super::{Reader, enclosing, is_field};

/// 変数の範囲を区切るもの。ブロックは、外側の変数を引き継ぐ。
pub(super) const VARIABLE_SCOPES: &[&str] = &[
    "block",
    "do_block",
    "lambda",
    "method",
    "singleton_method",
    "class",
    "module",
    "singleton_class",
    "program",
];

/// 外側の変数を引き継がないもの。
pub(super) const CLOSED_SCOPES: &[&str] = &[
    "method",
    "singleton_method",
    "class",
    "module",
    "singleton_class",
    "program",
];

/// 引数の並び。直に書いた識別子が、引数の名前になる。
pub(super) const PARAMETER_LISTS: &[&str] = &[
    "method_parameters",
    "lambda_parameters",
    "block_parameters",
    "destructured_parameter",
];

/// `name` の欄に名前を書く引数。
pub(super) const NAMED_PARAMETERS: &[&str] = &[
    "optional_parameter",
    "splat_parameter",
    "hash_splat_parameter",
    "keyword_parameter",
    "block_parameter",
];

/// 直に書いた識別子に代入するもの。
pub(super) const ASSIGNED_LISTS: &[&str] = &[
    "left_assignment_list",
    "rest_assignment",
    "destructured_left_assignment",
    "exception_variable",
    "array_pattern",
    "find_pattern",
];

/// 引数のシンボルと同じ名前の、属性を読み書きするメソッドを作るもの。
const ATTRIBUTES: &[&str] = &["attr", "attr_accessor", "attr_reader", "attr_writer"];

pub(super) fn visit(reader: &mut Reader<'_, '_>, node: Node<'_>, ancestors: &[Node<'_>]) {
    let Some(&parent) = ancestors.last() else {
        return;
    };
    match node.kind() {
        "method" => instance_method(reader, node, ancestors),
        "identifier" => identifier(reader, node, parent, ancestors),
        "hash_key_symbol" => {
            let has_value = parent.child_by_field_name("value").is_some();
            match parent.kind() {
                "pair" if has_value => reader.not_callable(node),
                // `f(convert:)` は、`convert: convert` の略。
                "pair" => read(reader, node, ancestors),
                "keyword_pattern" if has_value => reader.not_callable(node),
                "keyword_pattern" => assign(reader, node, ancestors),
                _ => {}
            }
        }
        "simple_symbol" => symbol(reader, node, parent, ancestors),
        _ => {}
    }
}

fn identifier(
    reader: &mut Reader<'_, '_>,
    node: Node<'_>,
    parent: Node<'_>,
    ancestors: &[Node<'_>],
) {
    let is = |field: &str| is_field(parent, field, node);
    let kind = parent.kind();
    match kind {
        "call" if is("method") => match parent.child_by_field_name("receiver") {
            // 非公開のメソッドは、`self` のほかの受け手には呼べない。
            Some(receiver) if receiver.kind() != "self" => reader.not_free(node),
            _ => class_call(reader, node, ancestors),
        },
        // 直下の `def` のほかは、クラスかモジュールのメソッドになる。
        "method" | "singleton_method" if is("name") => {
            let is_top = ancestors
                .iter()
                .rev()
                .nth(1)
                .is_some_and(|outer| outer.kind() == "program");
            if !is_top && enclosing(ancestors, &["class", "module"]).is_some() {
                reader.not_free(node);
            }
        }
        "alias" | "undef" => {}
        "assignment" | "operator_assignment" if is("left") => assign(reader, node, ancestors),
        "for" | "in_clause" | "match_pattern" | "test_pattern" if is("pattern") => {
            assign(reader, node, ancestors);
        }
        "as_pattern" if is("name") => assign(reader, node, ancestors),
        "keyword_pattern" if is("value") => assign(reader, node, ancestors),
        _ if ASSIGNED_LISTS.contains(&kind) || PARAMETER_LISTS.contains(&kind) => {
            assign(reader, node, ancestors);
        }
        _ if NAMED_PARAMETERS.contains(&kind) && is("name") => assign(reader, node, ancestors),
        _ => {
            read(reader, node, ancestors);
            class_call(reader, node, ancestors);
        }
    }
}

/// 代入か引数の名前。ここから、囲む範囲の終わりまで変数になる。
fn assign(reader: &mut Reader<'_, '_>, name: Node<'_>, ancestors: &[Node<'_>]) {
    if let Some(scope) = enclosing(ancestors, VARIABLE_SCOPES) {
        reader.variable(name, name.start_byte()..scope.end_byte());
    }
}

fn read(reader: &mut Reader<'_, '_>, name: Node<'_>, ancestors: &[Node<'_>]) {
    let scope = enclosing(ancestors, CLOSED_SCOPES).map_or(0, |scope| scope.start_byte());
    reader.bare(name, scope);
}

/// `:convert`。`method(:convert)` のように、メソッドの名前を渡すことがある。
fn symbol(reader: &mut Reader<'_, '_>, symbol: Node<'_>, parent: Node<'_>, ancestors: &[Node<'_>]) {
    let name = reader.text(symbol).trim_start_matches(':');
    if !(reader.is_wanted)(name) {
        return;
    }
    let is_data = match parent.kind() {
        // `{ :convert => 1 }`
        "pair" => is_field(parent, "key", symbol),
        // `row[:convert]`
        "element_reference" => !is_field(parent, "object", symbol),
        "argument_list" => ancestors.iter().rev().nth(1).is_some_and(|call| {
            call.kind() == "call"
                && call.child_by_field_name("receiver").is_none()
                && call
                    .child_by_field_name("method")
                    .is_some_and(|method| ATTRIBUTES.contains(&reader.text(method)))
        }),
        _ => false,
    };
    if is_data {
        // 出現の位置は、コロンの次。
        let at = symbol.start_position();
        let at = Point::new(at.row, at.column + 1);
        reader.found.not_callable.insert(at);
    }
}

/// クラスの本体に直に書いたインスタンスメソッドを覚える。`private def …` も含む。
fn instance_method(reader: &mut Reader<'_, '_>, method: Node<'_>, ancestors: &[Node<'_>]) {
    let mut outer = ancestors.iter().rev();
    let mut next = outer.next();
    if next.is_some_and(|parent| parent.kind() == "argument_list") {
        let is_visibility = outer.next().is_some_and(|call| {
            call.child_by_field_name("method").is_some_and(|method| {
                matches!(reader.text(method), "private" | "protected" | "public")
            })
        });
        next = outer.next().filter(|_| is_visibility);
    }
    let class = next
        .filter(|body| body.kind() == "body_statement")
        .and(outer.next())
        .filter(|class| matches!(class.kind(), "class" | "module"));
    if let (Some(class), Some(name)) = (class, method.child_by_field_name("name"))
        && let Some(name) = reader.wanted(name)
    {
        let functions = reader.class_functions.entry(class.start_byte());
        functions.or_default().insert(name);
    }
}

/// `name` の呼び出しが、クラスのインスタンスメソッドの本体に直に書いてあれば覚える。ブロックの中では、`self` が
/// 別のものになりうる。
fn class_call(reader: &mut Reader<'_, '_>, name: Node<'_>, ancestors: &[Node<'_>]) {
    let mut scopes = ancestors
        .iter()
        .rev()
        .filter(|node| VARIABLE_SCOPES.contains(&node.kind()));
    let is_instance = scopes.next().is_some_and(|scope| scope.kind() == "method");
    let class = scopes
        .next()
        .filter(|class| is_instance && matches!(class.kind(), "class" | "module"));
    if let (Some(class), Some(text)) = (class, reader.wanted(name)) {
        let call = (text, name.start_position(), class.start_byte());
        reader.class_calls.push(call);
    }
}
