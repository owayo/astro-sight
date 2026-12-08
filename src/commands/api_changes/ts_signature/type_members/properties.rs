//! 型メンバーの分類で共有する型注釈の読取りと scalar 型の制約。

use crate::commands::api_changes::ts_required_members::{TypeAtom, simple_type};
use tree_sitter::Node;

pub(super) fn optional_scalar_property(property: Node<'_>, source: &[u8]) -> Option<String> {
    if property.kind() != "property_signature" {
        return None;
    }
    // 文法は型メンバーで無効な private や static も受理する。
    let mut cursor = property.walk();
    let mut fields = property
        .children(&mut cursor)
        .filter(|node| !node.is_extra())
        .peekable();
    fields.next_if(|node| node.kind() == "readonly");
    let key = fields.next()?;
    if key.kind() != "property_identifier" || fields.next()?.kind() != "?" {
        return None;
    }
    let annotation = fields.next()?;
    let ty = crate::commands::api_changes::ts_required_members::only_named_child(annotation)?;
    if annotation.kind() != "type_annotation"
        || ty.kind() != "predefined_type"
        || !matches!(
            ty.utf8_text(source).ok()?,
            "boolean" | "number" | "string" | "bigint" | "symbol"
        )
    {
        return None;
    }
    fields.next_if(|node| matches!(node.kind(), ";" | ","));
    let name = key.utf8_text(source).ok()?;
    (fields.next().is_none() && !name.contains('\\')).then(|| name.to_owned())
}

/// コメントを除いて型が一つだけの注釈を、既存の簡易型モデルで読む。
pub(super) fn simple_annotation_type(annotation: Node<'_>, source: &[u8]) -> Option<Vec<TypeAtom>> {
    let mut cursor = annotation.walk();
    let mut children = annotation
        .named_children(&mut cursor)
        .filter(|child| child.kind() != "comment");
    let ty = children.next()?;
    children
        .next()
        .is_none()
        .then(|| simple_type(ty, source))
        .flatten()
}

/// 縮小・削除の証明では、配列・未知の型・読めない文字列リテラルを扱わない。
pub(super) fn is_scalar_atom(atom: &TypeAtom) -> bool {
    !matches!(
        atom,
        TypeAtom::Array(_)
            | TypeAtom::ReadonlyArray(_)
            | TypeAtom::Any
            | TypeAtom::Unknown
            | TypeAtom::StrLit(None)
    )
}
