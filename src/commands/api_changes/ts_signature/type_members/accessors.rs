//! 追加された型メンバーに含まれる、同名の getter / setter を照合する。

use super::decoded_member_key;
use crate::commands::api_changes::ts_required_members::only_named_child;
use crate::engine::tree_walk::{Children, any_node};
use std::borrow::Cow;
use std::collections::HashMap;
use tree_sitter::Node;

pub(super) fn valid_in(member: Node<'_>, source: &[u8]) -> bool {
    !any_node(member, Children::Named, |node| {
        node.kind() == "object_type" && !valid_pairs(node, source)
    })
}

#[derive(Default)]
struct Pair {
    getter_typed: Option<bool>,
    setter_typed: Option<bool>,
}

fn valid_pairs(body: Node<'_>, source: &[u8]) -> bool {
    let mut pairs = HashMap::<_, Pair>::new();
    for member in body.named_children(&mut body.walk()) {
        let Some(kind) = accessor_kind(member) else {
            continue;
        };
        let Some(key) = member_key(member, source) else {
            return false;
        };
        let pair = pairs.entry(key).or_default();
        let (slot, typed) = if kind == "get" {
            let annotation = member.child_by_field_name("return_type");
            if annotation.is_some_and(|n| n.kind() != "type_annotation") {
                return false;
            }
            (&mut pair.getter_typed, annotation.is_some())
        } else {
            let Some(arg) = member
                .child_by_field_name("parameters")
                .and_then(only_named_child)
            else {
                return false;
            };
            let annotation = arg.child_by_field_name("type");
            let Some(pattern) = arg.child_by_field_name("pattern") else {
                return false;
            };
            if pattern.kind() != "identifier"
                && !declared_object_binding(pattern, annotation, source)
            {
                return false;
            }
            (&mut pair.setter_typed, annotation.is_some())
        };
        if slot.replace(typed).is_some() {
            return false;
        }
    }

    if pairs.is_empty() {
        return true;
    }
    // 対になる宣言の一方に型があれば、TypeScript はもう一方へその型を補える。
    pairs
        .values()
        .all(|pair| pair.getter_typed == Some(true) || pair.setter_typed == Some(true))
        && body
            .named_children(&mut body.walk())
            .all(|member| match member.kind() {
                "index_signature" => false,
                "property_signature" | "method_signature" => {
                    accessor_kind(member).is_some()
                        || member_key(member, source).is_some_and(|key| !pairs.contains_key(&key))
                }
                _ => true,
            })
}

/// `{name}: {name: T}` では、束縛した名前を引数の型が直接宣言している。
fn declared_object_binding(pattern: Node<'_>, annotation: Option<Node<'_>>, source: &[u8]) -> bool {
    let Some(binding) = only_named_child(pattern).filter(|n| {
        pattern.kind() == "object_pattern" && n.kind() == "shorthand_property_identifier_pattern"
    }) else {
        return false;
    };
    let Some(property) = annotation
        .and_then(only_named_child)
        .filter(|n| n.kind() == "object_type")
        .and_then(only_named_child)
        .filter(|n| n.kind() == "property_signature" && n.child_by_field_name("type").is_some())
    else {
        return false;
    };
    property.child_by_field_name("name").is_some_and(|name| {
        name.kind() == "property_identifier"
            && source[name.byte_range()] == source[binding.byte_range()]
    })
}

fn accessor_kind(member: Node<'_>) -> Option<&'static str> {
    if member.kind() != "method_signature" {
        return None;
    }
    let first = member
        .children(&mut member.walk())
        .find(|n| !n.is_extra())?;
    match first.kind() {
        "get" => Some("get"),
        "set" => Some("set"),
        _ => None,
    }
}

fn member_key<'a>(member: Node<'_>, source: &'a [u8]) -> Option<Cow<'a, str>> {
    let name = member.child_by_field_name("name")?;
    let key = if name.kind() == "computed_property_name" {
        only_named_child(name).filter(|n| matches!(n.kind(), "string" | "number"))?
    } else {
        name
    };
    if key.kind() == "number" {
        let raw = key.utf8_text(source).ok()?;
        let integer = raw.parse::<u32>().ok()?;
        return (integer.to_string() == raw).then_some(Cow::Borrowed(raw));
    }
    decoded_member_key(key, source)
}
