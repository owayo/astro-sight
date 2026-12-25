//! JavaScript と TypeScript。引数と変数には、変えた関数そのものが入ることがある (`badge(convert)`)。
//!
//! そこで、関数の入らないと分かる宣言に隠れた名前と、関数を書いても意味の無い位置だけを外す。数や文字列の型の
//! 引数・リテラルや自前の関数を入れた変数・計算の相手・リテラルを書いたキーが当たる。後から別の値を代入する
//! 変数は残す。

use std::collections::HashSet;
use std::ops::{ControlFlow, Range};

use tree_sitter::Node;

use super::{Bare, Reader, enclosing, is_field, named_children};
use crate::engine::js_binding_pattern::visit_pattern_bindings;

pub(super) const FUNCTIONS: &[&str] = &[
    "function_declaration",
    "generator_function_declaration",
    "function_expression",
    "generator_function",
    "arrow_function",
    "method_definition",
];

/// `let`・`const`・`class`・関数の宣言の見える範囲。
pub(super) const BLOCKS: &[&str] = &[
    "statement_block",
    "for_statement",
    "for_in_statement",
    "switch_body",
    "program",
];

/// 書いた所で値を作る式。ほかで宣言した関数にはならない。
pub(super) const CREATED: &[&str] = &[
    "array",
    "arrow_function",
    "class",
    "false",
    "function_expression",
    "generator_function",
    "new_expression",
    "null",
    "number",
    "object",
    "regex",
    "string",
    "template_string",
    "true",
];

const LITERALS: &[&str] = &[
    "false",
    "null",
    "number",
    "string",
    "template_string",
    "true",
];

/// 後から代入できる宣言と、関数かもしれない値を代入する相手。
#[derive(Default)]
pub(super) struct Writes<'s> {
    /// 後から代入できる、探す名前の宣言と、見える範囲。
    pub(super) assignable: Vec<(&'s str, Range<usize>)>,
    variables: HashSet<&'s str>,
    members: HashSet<&'s str>,
    /// `row[key] = value` の `row`。
    keyed: HashSet<&'s str>,
    /// `eval`・`with`・`\u` で書いた名前があり、代入の相手が分からないか。
    is_dynamic: bool,
}

impl Writes<'_> {
    /// 変数 `name` に、変えた関数を代入しているかもしれないか。
    pub(super) fn may_replace(&self, name: &str) -> bool {
        self.is_dynamic || self.variables.contains(name)
    }

    /// `object` のメンバー `member` に、変えた関数を代入しているかもしれないか。
    pub(super) fn may_fill(&self, object: &str, member: &str) -> bool {
        self.may_replace(object) || self.members.contains(member) || self.keyed.contains(object)
    }
}

/// `row.convert` の `row` に入る値。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Object<'s> {
    /// 探す名前のキーにリテラルを書いた、自前のオブジェクト。
    Literal,
    /// 型の名前。
    Typed(&'s str),
    Unknown,
}

pub(super) fn visit(reader: &mut Reader<'_, '_>, node: Node<'_>, ancestors: &[Node<'_>]) {
    let parent = ancestors.last().copied();
    let kind = node.kind();
    match kind {
        kind if FUNCTIONS.contains(&kind) => {
            for parameter in parameters(node) {
                bind(reader, parameter, node);
            }
            if matches!(
                kind,
                "function_declaration" | "generator_function_declaration"
            ) {
                declare(reader, node, ancestors);
            }
        }
        "class_declaration" => declare(reader, node, ancestors),
        "variable_declarator" => variable(reader, node, ancestors),
        "for_in_statement" => {
            let Some(pattern) = node.child_by_field_name("left") else {
                return;
            };
            if node.child_by_field_name("kind").is_some() {
                unknown(reader, pattern, node);
            } else {
                written(reader, pattern);
            }
        }
        "assignment_expression" | "augmented_assignment_expression" => assign(reader, node),
        "with_statement" => reader.writes.is_dynamic = true,
        "enum_declaration" => {
            let scope = enclosing(ancestors, BLOCKS);
            if let (Some(name), Some(scope)) = (node.child_by_field_name("name"), scope) {
                reader.unknown(name, node.start_byte()..scope.end_byte());
            }
        }
        "catch_clause" => {
            if let Some(pattern) = node.child_by_field_name("parameter") {
                unknown(reader, pattern, node);
            }
        }
        "interface_declaration" | "type_alias_declaration" => members(reader, node),
        "identifier" | "shorthand_property_identifier" => {
            let Some(parent) = parent else {
                return;
            };
            let text = reader.text(node);
            reader.writes.is_dynamic |= text == "eval" || text.contains('\\');
            let is_reference = !matches!(
                parent.kind(),
                "import_specifier" | "export_specifier" | "namespace_import" | "import_clause"
            );
            if is_operand(reader, node, parent) {
                reader.not_callable(node);
            } else if is_reference {
                reader.bare(node, 0);
            }
        }
        "property_identifier" => {
            if let Some(parent) = parent {
                property(reader, node, parent, ancestors);
            }
        }
        _ => {}
    }
}

fn property(reader: &mut Reader<'_, '_>, node: Node<'_>, parent: Node<'_>, ancestors: &[Node<'_>]) {
    match parent.kind() {
        // `{ convert: 1 }`
        "pair" if is_field(parent, "key", node) => {
            let value = parent.child_by_field_name("value");
            if value.is_some_and(|value| LITERALS.contains(&value.kind())) {
                reader.not_callable(node);
            }
        }
        "member_expression" => {
            let outer = ancestors.iter().rev().nth(1);
            // 数や文字列は呼べないので、呼んでいれば別の値が入っている。
            let is_called = outer.is_some_and(|outer| is_field(*outer, "function", parent));
            if outer.is_some_and(|outer| is_operand(reader, parent, *outer)) {
                reader.not_callable(node);
            } else if !is_called
                && let Some(object) = parent
                    .child_by_field_name("object")
                    .filter(|object| object.kind() == "identifier")
                && reader.wanted(node).is_some()
            {
                let receiver = Bare {
                    name: reader.text(object),
                    at: object.start_position(),
                    start: object.start_byte(),
                    scope_start: 0,
                };
                let member = (reader.text(node), node.start_position());
                reader.receivers.push((member, receiver));
            }
        }
        _ => {}
    }
}

/// `outer` の中の `operand` が、計算の相手のように、関数を書いても意味の無い位置か。
fn is_operand(reader: &Reader<'_, '_>, operand: Node<'_>, outer: Node<'_>) -> bool {
    let operator = || {
        let operator = outer.child_by_field_name("operator");
        operator.map_or("", |operator| reader.text(operator))
    };
    let is_left = is_field(outer, "left", operand);
    match outer.kind() {
        "binary_expression" => matches!(
            operator(),
            "+" | "-"
                | "*"
                | "/"
                | "%"
                | "**"
                | "<"
                | ">"
                | "<="
                | ">="
                | "<<"
                | ">>"
                | ">>>"
                | "&"
                | "|"
                | "^"
        ),
        "unary_expression" => matches!(operator(), "-" | "+" | "~"),
        "update_expression" | "template_substitution" => true,
        "augmented_assignment_expression" => {
            is_left && !matches!(operator(), "&&=" | "||=" | "??=")
        }
        "assignment_expression" => {
            let value = outer.child_by_field_name("right");
            is_left && value.is_some_and(|value| LITERALS.contains(&value.kind()))
        }
        "subscript_expression" => is_field(outer, "index", operand),
        _ => false,
    }
}

/// `value` が、ほかで宣言した関数にならないか。`name` は、それを入れる名前。
fn is_own_value(reader: &Reader<'_, '_>, value: Node<'_>, name: Node<'_>) -> bool {
    match value.kind() {
        "binary_expression" => value
            .child_by_field_name("operator")
            .is_some_and(|operator| !matches!(reader.text(operator), "&&" | "||" | "??")),
        "unary_expression" | "update_expression" => true,
        // `const convert = (value) => rates.convert(value);` は、変えた関数を包む。
        kind => CREATED.contains(&kind) && !reader.mentions(Some(value), name),
    }
}

/// 関数かもしれない値の代入を覚える。
fn assign(reader: &mut Reader<'_, '_>, assignment: Node<'_>) {
    let field = |name| assignment.child_by_field_name(name);
    let (Some(target), Some(value)) = (field("left"), field("right")) else {
        return;
    };
    // `+=` などの計算の結果は、関数にならない。
    let is_computed = field("operator")
        .is_some_and(|operator| !matches!(reader.text(operator), "&&=" | "||=" | "??="));
    let name = match target.kind() {
        "identifier" => Some(target),
        "member_expression" => target.child_by_field_name("property"),
        _ => None,
    };
    if !is_computed && !name.is_some_and(|name| is_own_value(reader, value, name)) {
        written(reader, target);
    }
}

/// 代入の相手 `target` の、変数とメンバー。
fn written(reader: &mut Reader<'_, '_>, target: Node<'_>) {
    let mut stack = vec![target];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "identifier" | "shorthand_property_identifier_pattern" => {
                let name = reader.text(node);
                reader.writes.variables.insert(name);
                reader.writes.is_dynamic |= name.contains('\\');
            }
            "member_expression" => {
                if let Some(property) = node.child_by_field_name("property") {
                    let name = reader.text(property);
                    reader.writes.members.insert(name);
                }
            }
            "subscript_expression" => {
                if let Some(object) = node.child_by_field_name("object") {
                    let name = reader.text(object);
                    reader.writes.keyed.insert(name);
                }
            }
            _ => stack.extend(named_children(node)),
        }
    }
}

/// 数・文字列・真偽値・配列のように、関数を入れられない型か。
fn is_plain_type(reader: &Reader<'_, '_>, ty: Node<'_>) -> bool {
    let all = |ty: Node<'_>| {
        let parts = named_children(ty);
        !parts.is_empty() && parts.iter().all(|part| is_plain_type(reader, *part))
    };
    match ty.kind() {
        "predefined_type" => matches!(
            reader.text(ty),
            "bigint" | "boolean" | "number" | "string" | "symbol"
        ),
        "array_type" | "literal_type" | "tuple_type" => true,
        "parenthesized_type" | "readonly_type" | "type_annotation" | "union_type" => all(ty),
        _ => false,
    }
}

/// `interface Row { convert: number }` の、関数の入らないメンバーを覚える。
fn members(reader: &mut Reader<'_, '_>, declaration: Node<'_>) {
    let body = declaration
        .child_by_field_name("body")
        .or_else(|| declaration.child_by_field_name("value"));
    let (Some(name), Some(body)) = (declaration.child_by_field_name("name"), body) else {
        return;
    };
    let owner = reader.text(name);
    for member in named_children(body) {
        let Some(name) = member
            .child_by_field_name("name")
            .and_then(|name| reader.wanted(name))
        else {
            continue;
        };
        let is_plain = member.kind() == "property_signature"
            && member
                .child_by_field_name("type")
                .is_some_and(|ty| is_plain_type(reader, ty));
        // 同じ名前の宣言は、1 つに合わさる。
        let known = reader.plain_members.entry((owner, name)).or_insert(true);
        *known &= is_plain;
    }
}

/// `pattern` の束縛する名前。
fn bound_names(pattern: Node<'_>) -> Vec<Node<'_>> {
    let mut names = Vec::new();
    let _ = visit_pattern_bindings(pattern, &mut |name| {
        names.push(name);
        ControlFlow::Continue(())
    });
    names
}

/// `pattern` の束縛する名前には、変えた関数が入りうる。
fn unknown(reader: &mut Reader<'_, '_>, pattern: Node<'_>, scope: Node<'_>) {
    for name in bound_names(pattern) {
        reader.unknown(name, scope.byte_range());
        object(reader, name, scope, Object::Unknown);
    }
}

/// `row.convert` の `row` になりうる名前 `name` の、`scope` の中での値。
fn object<'s>(reader: &mut Reader<'s, '_>, name: Node<'_>, scope: Node<'_>, object: Object<'s>) {
    let ranges = reader.objects.entry(reader.text(name)).or_default();
    ranges.add(scope.byte_range(), object);
}

/// 書いた型に入る値。
fn typed<'s>(reader: &Reader<'s, '_>, annotation: Option<Node<'_>>) -> Object<'s> {
    let ty = annotation.and_then(|annotation| named_children(annotation).first().copied());
    match ty.filter(|ty| ty.kind() == "type_identifier") {
        Some(ty) => Object::Typed(reader.text(ty)),
        None => Object::Unknown,
    }
}

fn parameters(function: Node<'_>) -> Vec<Node<'_>> {
    match function.child_by_field_name("parameter") {
        Some(only) => vec![only],
        None => function
            .child_by_field_name("parameters")
            .map_or(Vec::new(), named_children),
    }
}

fn bind(reader: &mut Reader<'_, '_>, parameter: Node<'_>, function: Node<'_>) {
    let annotation = parameter.child_by_field_name("type");
    let name = parameter
        .child_by_field_name("pattern")
        .filter(|pattern| pattern.kind() == "identifier");
    let Some(name) = name else {
        return unknown(reader, parameter, function);
    };
    let is_plain = annotation.is_some_and(|annotation| is_plain_type(reader, annotation));
    // `constructor(private convert: number)` は、クラスのメンバーも作る。
    let is_property = named_children(parameter)
        .iter()
        .any(|part| part.kind() == "accessibility_modifier");
    if is_plain && !is_property {
        reader.variable(name, function.byte_range());
    } else {
        reader.unknown(name, function.byte_range());
    }
    let value = typed(reader, annotation);
    object(reader, name, function, value);
}

/// 関数かクラスの宣言。ファイルの直下なら、ファイルのどこでもそれを指す。
fn declare(reader: &mut Reader<'_, '_>, declaration: Node<'_>, ancestors: &[Node<'_>]) {
    let Some(name) = declaration.child_by_field_name("name") else {
        return;
    };
    let Some(scope) = enclosing(ancestors, BLOCKS) else {
        return;
    };
    object(reader, name, scope, Object::Unknown);
    let Some(text) = reader.wanted(name) else {
        return;
    };
    if scope.kind() == "program" {
        reader.own_functions.insert(text);
    } else {
        reader.writes.assignable.push((text, scope.byte_range()));
    }
}

fn variable(reader: &mut Reader<'_, '_>, declarator: Node<'_>, ancestors: &[Node<'_>]) {
    let declaration = ancestors.last();
    let is_var =
        declaration.is_some_and(|declaration| declaration.kind() == "variable_declaration");
    let is_const = declaration
        .and_then(|declaration| declaration.child_by_field_name("kind"))
        .is_some_and(|kind| reader.text(kind) == "const");
    let scope = if is_var {
        enclosing(ancestors, FUNCTIONS).or_else(|| ancestors.first().copied())
    } else {
        enclosing(ancestors, BLOCKS)
    };
    let (Some(pattern), Some(scope)) = (declarator.child_by_field_name("name"), scope) else {
        return;
    };
    if pattern.kind() != "identifier" {
        return unknown(reader, pattern, scope);
    }
    let annotation = declarator.child_by_field_name("type");
    let value = declarator.child_by_field_name("value");
    let is_literal =
        value.is_some_and(|value| value.kind() == "object" && has_literal_members(reader, value));
    let held = if is_literal {
        Object::Literal
    } else {
        typed(reader, annotation)
    };
    object(reader, pattern, scope, held);
    // 宣言より前では、宣言した値がまだ入っていない。
    let after = declarator.start_byte()..scope.end_byte();
    let is_own = value.is_some_and(|value| is_own_value(reader, value, pattern));
    let is_function =
        value.is_some_and(|value| FUNCTIONS.contains(&value.kind()) || value.kind() == "class");
    if annotation.is_some_and(|annotation| is_plain_type(reader, annotation)) {
        reader.variable(pattern, scope.byte_range());
    } else if is_own && is_const {
        reader.variable(pattern, after);
    } else if is_own && !is_function {
        if let Some(text) = reader.wanted(pattern) {
            reader.found.not_callable.insert(pattern.start_position());
            reader.writes.assignable.push((text, after));
        }
    } else {
        reader.unknown(pattern, scope.byte_range());
        // `var` は、同じ名前をもう一度宣言できる。
        if is_var {
            written(reader, pattern);
        }
    }
}

/// オブジェクトの、探す名前のキーの値がどれもリテラルか。
fn has_literal_members(reader: &Reader<'_, '_>, object: Node<'_>) -> bool {
    named_children(object).into_iter().all(|member| {
        let key = member.child_by_field_name("key");
        let value = member.child_by_field_name("value");
        member.kind() == "pair"
            && key.is_some_and(|key| {
                key.kind() == "property_identifier"
                    && (reader.wanted(key).is_none()
                        // `null` は、後から関数を入れる印のことが多い。
                        || value.is_some_and(|value| {
                            LITERALS.contains(&value.kind()) && value.kind() != "null"
                        }))
            })
    })
}
