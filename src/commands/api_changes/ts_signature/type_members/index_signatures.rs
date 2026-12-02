//! 追加するオブジェクト型のプロパティとインデックスシグネチャを照合する。

use super::{node_signature_tokens, ts_property_signature_is_optional};
use crate::commands::api_changes::ts_required_members::{
    TypeAtom, assignable, only_named_child, simple_type,
};
use crate::engine::tree_walk::{Children, any_node};
use tree_sitter::Node;

pub(super) fn valid_members(body: Node<'_>, source: &[u8]) -> bool {
    let mut cursor = body.walk();
    let mut signatures = body
        .named_children(&mut cursor)
        .filter(|n| n.kind() == "index_signature");
    let Some(index) = signatures.next() else {
        return true;
    };
    if signatures.next().is_some() {
        return false;
    }
    let mut cursor = body.walk();
    let mut members = body
        .named_children(&mut cursor)
        .filter(|n| !n.is_extra() && *n != index)
        .peekable();
    if members.peek().is_none() {
        return true;
    }
    if !index
        .child_by_field_name("index_type")
        .is_some_and(|key| key.kind() == "predefined_type" && key.utf8_text(source) == Ok("string"))
    {
        return false;
    }
    let Some(target) = index.child_by_field_name("type").and_then(only_named_child) else {
        return false;
    };
    let target_atoms = simple_type(target, source);
    let object = closed_object(target)
        .then(|| node_signature_tokens(target, source))
        .flatten();
    members.all(|prop| {
        if prop.kind() != "property_signature"
            || !prop.child_by_field_name("name").is_some_and(|name| {
                matches!(name.kind(), "property_identifier" | "string" | "number")
            })
        {
            return false;
        }
        let Some(value) = prop.child_by_field_name("type").and_then(only_named_child) else {
            return false;
        };
        let optional = ts_property_signature_is_optional(prop);
        if let Some(atoms) = &target_atoms {
            // exactOptionalPropertyTypes が無効な場合、任意プロパティの型には undefined も含む。
            return (!optional || assignable(&[TypeAtom::Undefined], atoms))
                && simple_type(value, source).is_some_and(|ty| assignable(&ty, atoms));
        }
        !optional
            && object.as_ref().is_some_and(|expected| {
                node_signature_tokens(value, source).as_ref() == Some(expected)
            })
    })
}

/// 型名・値の参照を含まないオブジェクト型なら、同じ宣言の列は同じ型になる。
fn closed_object(ty: Node<'_>) -> bool {
    ty.kind() == "object_type"
        && !any_node(ty, Children::Named, |n| {
            !n.is_extra()
                && !matches!(
                    n.kind(),
                    "object_type"
                        | "property_signature"
                        | "method_signature"
                        | "property_identifier"
                        | "formal_parameters"
                        | "type_annotation"
                        | "predefined_type"
                )
        })
}
