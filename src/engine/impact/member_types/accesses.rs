//! `log.size` のように、メンバーを値として使う所。

use tree_sitter::Node;

use super::variables::{child_of, children, is_import, is_read, type_name};
use crate::language::LangId;

/// メンバーの持ち主を決めるもの。
pub(super) enum Object<'t> {
    /// `log.size` の `log`。
    Value(Node<'t>),
    /// 名前を書いた型。`is_static` なら、型の名前で指す (`import shop.Color.BLUE`)。
    Type {
        name: String,
        is_static: bool,
    },
    /// 受け手を書いていない名前。変数か、囲む型のメンバー。
    Bare,
    Unknown,
}

/// 名前の節と、持ち主を決めるもの。
type Access<'t> = (Node<'t>, Object<'t>);

fn text<'s>(node: Node<'_>, source: &'s [u8]) -> &'s str {
    node.utf8_text(source).unwrap_or_default()
}

fn is_function_of(node: Node<'_>, parent: Option<Node<'_>>) -> bool {
    parent.is_some_and(|parent| {
        let is_first = || children(parent).first() == Some(&node);
        match parent.kind() {
            "invocation_expression" => parent.child_by_field_name("function") == Some(node),
            // Kotlin の呼び出しは、欄を持たない。
            "call_expression" => match parent.child_by_field_name("function") {
                Some(function) => function == node,
                None => is_first(),
            },
            _ => false,
        }
    })
}

/// `node` がメンバーを値として使う節なら、使うメンバー。`object.name(…)` は、呼び出しとして別に読む。
pub(super) fn accesses<'t>(
    lang: LangId,
    node: Node<'t>,
    ancestors: &[Node<'t>],
    source: &[u8],
) -> Vec<Access<'t>> {
    let field = |name| node.child_by_field_name(name);
    let parent = ancestors.last().copied();
    let value = |name: Option<Node<'t>>, object: Option<Node<'t>>| -> Vec<Access<'t>> {
        let object = object.map_or(Object::Unknown, Object::Value);
        name.map(|name| (name, object)).into_iter().collect()
    };
    match (lang, node.kind()) {
        (LangId::Java, "field_access") => value(field("field"), field("object")),
        (LangId::Java, "import_declaration") => {
            let mut cursor = node.walk();
            let is_static = node
                .children(&mut cursor)
                .any(|child| child.kind() == "static");
            let path = child_of(node, &["scoped_identifier"]).filter(|_| is_static);
            let Some(path) = path.filter(|_| child_of(node, &["asterisk"]).is_none()) else {
                return Vec::new();
            };
            let owner = path.child_by_field_name("scope");
            let owner = owner.map(|owner| owner.child_by_field_name("name").unwrap_or(owner));
            imported(path.child_by_field_name("name"), owner, source)
        }
        // `case BLUE:` の名前は、`switch` に渡した値の型の列挙子。
        (LangId::Java, "switch_label") => {
            let scrutinee = ancestors
                .iter()
                .rev()
                .find(|outer| matches!(outer.kind(), "switch_expression" | "switch_statement"))
                .and_then(|outer| outer.child_by_field_name("condition"));
            let labels = children(node).into_iter();
            labels
                .filter(|label| label.kind() == "identifier")
                .flat_map(|label| value(Some(label), scrutinee))
                .collect()
        }
        (LangId::Kotlin, "directly_assignable_expression" | "navigation_expression") => {
            if is_function_of(node, parent) {
                return Vec::new();
            }
            let [object, suffix] = children(node)[..] else {
                return Vec::new();
            };
            let name = children(suffix).last().copied();
            let is_member = suffix.kind() == "navigation_suffix";
            value(name.filter(|_| is_member), Some(object))
        }
        (LangId::Kotlin, "import_header") => {
            let path = child_of(node, &["identifier"]).map_or_else(Vec::new, children);
            match path[..] {
                [.., owner, name] if !text(node, source).trim_end().ends_with('*') => {
                    imported(Some(name), Some(owner), source)
                }
                _ => Vec::new(),
            }
        }
        (LangId::CSharp, "member_access_expression") if !is_function_of(node, parent) => {
            value(field("name"), field("expression"))
        }
        (LangId::CSharp, "conditional_access_expression") if !is_function_of(node, parent) => {
            let member = child_of(node, &["member_binding_expression"]);
            let name = member.and_then(|member| member.child_by_field_name("name"));
            value(name, field("condition"))
        }
        // `new Rate { Percent = 1 }`
        (LangId::CSharp, "object_creation_expression") => {
            let ty = field("type").and_then(|ty| type_name(lang, ty, source));
            initialized(field("initializer"), ty)
        }
        (LangId::CSharp, "with_expression") => {
            let parts = children(node);
            let object = parts.first().copied();
            let initializers = parts
                .iter()
                .filter(|part| part.kind() == "with_initializer");
            initializers
                .flat_map(|part| value(children(*part).first().copied(), object))
                .collect()
        }
        // `rate is Rate { Percent: 1 }`
        (LangId::CSharp, "recursive_pattern") => {
            let ty = field("type").and_then(|ty| type_name(lang, ty, source));
            let clause = child_of(node, &["property_pattern_clause"]);
            let parts = clause.map_or_else(Vec::new, children).into_iter();
            parts
                .filter_map(|part| children(part).first().copied())
                .filter(|name| name.kind() == "identifier")
                .map(|name| (name, typed(ty.clone())))
                .collect()
        }
        (LangId::Php, "member_access_expression" | "nullsafe_member_access_expression") => value(
            field("name").filter(|name| name.kind() == "name"),
            field("object"),
        ),
        (LangId::Php, "scoped_property_access_expression") => value(field("name"), field("scope")),
        (LangId::Php, "class_constant_access_expression") => match children(node)[..] {
            [scope, name] => value(Some(name), Some(scope)),
            _ => Vec::new(),
        },
        (LangId::Go, "selector_expression") if !is_function_of(node, parent) => {
            value(field("field"), field("operand"))
        }
        // `Rate{Percent: 1}`
        (LangId::Go, "composite_literal") => {
            let ty = field("type").and_then(|ty| type_name(lang, ty, source));
            let elements = field("body").map_or_else(Vec::new, children).into_iter();
            elements
                .filter(|element| element.kind() == "keyed_element")
                .filter_map(|element| {
                    children(element.child_by_field_name("key")?)
                        .first()
                        .copied()
                })
                .filter(|name| name.kind() == "identifier")
                .map(|name| (name, typed(ty.clone())))
                .collect()
        }
        (LangId::Javascript | LangId::Typescript | LangId::Tsx, "member_expression")
            if !is_function_of(node, parent) =>
        {
            value(field("property"), field("object"))
        }
        // `const { percent } = rate`
        (LangId::Javascript | LangId::Typescript | LangId::Tsx, "variable_declarator") => {
            let pattern = field("name").filter(|name| name.kind() == "object_pattern");
            let parts = pattern.map_or_else(Vec::new, children).into_iter();
            parts
                .filter_map(|part| match part.kind() {
                    "shorthand_property_identifier_pattern" => Some(part),
                    "object_assignment_pattern" => part.child_by_field_name("left"),
                    "pair_pattern" => part.child_by_field_name("key"),
                    _ => None,
                })
                .flat_map(|name| value(Some(name), field("value")))
                .collect()
        }
        (LangId::Ruby, "call") => value(
            field("method").filter(|_| field("receiver").is_some()),
            field("receiver"),
        ),
        _ if is_bare(lang, node, ancestors) => vec![(node, Object::Bare)],
        _ => Vec::new(),
    }
}

fn typed<'t>(ty: Option<String>) -> Object<'t> {
    ty.map_or(Object::Unknown, |name| Object::Type {
        name,
        is_static: false,
    })
}

fn imported<'t>(name: Option<Node<'t>>, owner: Option<Node<'t>>, source: &[u8]) -> Vec<Access<'t>> {
    let Some((name, owner)) = name.zip(owner) else {
        return Vec::new();
    };
    let owner = Object::Type {
        name: text(owner, source).to_owned(),
        is_static: true,
    };
    vec![(name, owner)]
}

/// C# の初期化子で値を入れるメンバー。
fn initialized(initializer: Option<Node<'_>>, ty: Option<String>) -> Vec<Access<'_>> {
    let parts = initializer.map_or_else(Vec::new, children).into_iter();
    parts
        .filter(|part| part.kind() == "assignment_expression")
        .filter_map(|part| part.child_by_field_name("left"))
        .filter(|name| name.kind() == "identifier")
        .map(|name| (name, typed(ty.clone())))
        .collect()
}

/// 受け手を書かずに読む名前か。
fn is_bare(lang: LangId, node: Node<'_>, ancestors: &[Node<'_>]) -> bool {
    let kind = match lang {
        LangId::Kotlin => "simple_identifier",
        LangId::CSharp | LangId::Java | LangId::Ruby => "identifier",
        _ => return false,
    };
    let Some(parent) = ancestors.last().copied() else {
        return false;
    };
    if lang == LangId::Kotlin && node.kind() == "interpolated_identifier" {
        return true;
    }
    if node.kind() != kind || !is_read(lang, node, ancestors) {
        return false;
    }
    let is_field = |name| parent.child_by_field_name(name) == Some(node);
    match parent.kind() {
        // 値の名前ではなく、受け手や経路の一部。
        "alias_qualified_name"
        | "field_access"
        | "member_access_expression"
        | "method_invocation"
        | "qualified_name"
        | "scoped_identifier" => is_field("expression") || is_field("object"),
        "call" => is_field("receiver"),
        "attribute"
        | "goto_statement"
        | "identifier"
        | "labeled_statement"
        | "member_binding_expression"
        | "navigation_suffix"
        | "subpattern"
        | "switch_label"
        | "with_initializer" => false,
        // `Rate(percent = 1)` の `percent`。
        "argument" | "value_argument" => {
            let parts = children(parent);
            parts.len() == 1 || parts.first() != Some(&node)
        }
        // `new Rate { Percent = 1 }` の `Percent`。
        "assignment_expression" => {
            let outer = ancestors.iter().rev().nth(1);
            !is_field("left") || outer.is_none_or(|outer| outer.kind() != "initializer_expression")
        }
        kind => !kind.ends_with("_declaration") && !is_import(lang, kind),
    }
}
