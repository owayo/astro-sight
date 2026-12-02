//! 標準の Pick のキーを保ったまま、別の省略可能なプロパティだけを足す交差型。

use super::super::type_dependencies::{exported_type_alias, property_dependencies_unchanged};
use super::*;
use crate::commands::api_changes::source_pair::OldNewSources;
use crate::commands::api_changes::ts_const_arg::collect_bindings_named;
use crate::commands::api_changes::ts_required_members::{TypeAtom, simple_type};
use crate::models::impact::DiffFile;

pub(super) fn classify(
    site: &CompatibleModSite<'_>,
    src: &OldNewSources,
    old_root: Node<'_>,
    new_root: Node<'_>,
    cache: &mut OptionalRemovalCache,
    diff_files: &[DiffFile],
) -> Option<OptionalMemberChange> {
    if site.kind != "type"
        || !site.old_sig.contains("Pick")
        || old_root.has_error()
        || new_root.has_error()
        || src.original_old() != src.old
        || src.original_new() != src.new.as_ref()
    {
        return None;
    }
    let base = exported_type_alias(old_root, &src.old, site.name)?;
    let intersection = exported_type_alias(new_root, &src.new, site.name)?;
    if base.kind() != "generic_type"
        || intersection.kind() != "intersection_type"
        || has_ts_signature_directive(old_root, &src.old)
        || has_ts_signature_directive(new_root, &src.new)
    {
        return None;
    }
    let mut cursor = intersection.walk();
    let mut parts = intersection
        .named_children(&mut cursor)
        .filter(|n| !n.is_extra());
    let (pick, object) = (parts.next()?, parts.next()?);
    if parts.next().is_some()
        || pick.kind() != "generic_type"
        || object.kind() != "object_type"
        || !node_field_name_eq(pick, "Pick", &src.new)
        || node_signature_tokens(base, &src.old)? != node_signature_tokens(pick, &src.new)?
    {
        return None;
    }
    let arguments = pick.child_by_field_name("type_arguments")?;
    let mut cursor = arguments.walk();
    let mut args = arguments
        .named_children(&mut cursor)
        .filter(|n| !n.is_extra());
    let (target, keys) = (args.next()?, args.next()?);
    if args.next().is_some() || target.kind() != "type_identifier" {
        return None;
    }
    let retained = simple_type(keys, &src.new)?
        .into_iter()
        .map(|atom| match atom {
            TypeAtom::StrLit(Some(key)) => Some(key),
            _ => None,
        })
        .collect::<Option<HashSet<_>>>()?;
    let mut added = HashSet::new();
    let mut cursor = object.walk();
    for property in object.named_children(&mut cursor).filter(|n| !n.is_extra()) {
        let key = optional_property(property, &src.new)?;
        if retained.contains(&key) || !added.insert(key) {
            return None;
        }
    }
    if added.is_empty() {
        return None;
    }
    // generic_type は使用箇所。import や型宣言で Pick を差し替えた場合は対象外。
    for (root, source) in [(old_root, src.old.as_slice()), (new_root, src.new.as_ref())] {
        if collect_bindings_named(root, source, "Pick")
            .iter()
            .any(|node| node.kind() != "generic_type")
        {
            return None;
        }
    }
    if !cache.installed_types_absent(site.dir) {
        return None;
    }
    let evidence = cache.evidence(site.dir)?;
    let packages = evidence.relaxation()?;
    if !packages.consumers_are_local() || !packages.bundled_utility_types {
        return None;
    }
    // 大域の Pick の差し替えと、旧新で綴りの同じ T の型依存の変更も検査する。
    property_dependencies_unchanged(site, src, old_root, new_root, evidence, diff_files, &[pick])
        .then_some(OptionalMemberChange {
            pick_intersection: true,
            retained: Some(retained),
            added,
        })
}

fn optional_property(property: Node<'_>, source: &[u8]) -> Option<String> {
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
