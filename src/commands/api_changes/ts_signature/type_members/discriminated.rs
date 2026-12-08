//! 判別値と既存メンバーを保った object union の一枝への任意項目追加。
use super::super::type_dependencies::exported_type_alias;
use super::*;
use crate::commands::api_changes::source_pair::OldNewSources;
use crate::commands::api_changes::ts_required_members::TypeAtom;
use std::collections::BTreeSet;

fn arms(value: Node<'_>) -> Option<Vec<Node<'_>>> {
    if value.kind() != "union_type" {
        return None;
    }
    let mut pending = vec![value];
    let mut arms = Vec::new();
    while let Some(node) = pending.pop() {
        match node.kind() {
            "union_type" | "parenthesized_type" => {
                let children: Vec<_> = node
                    .named_children(&mut node.walk())
                    .filter(|n| !n.is_extra())
                    .collect();
                pending.extend(children.into_iter().rev());
            }
            "object_type" => arms.push(node),
            _ => return None,
        }
    }
    (arms.len() > 1).then_some(arms)
}

pub(super) fn classify(
    site: &CompatibleModSite<'_>,
    src: &OldNewSources,
    old_root: Node<'_>,
    new_root: Node<'_>,
) -> Option<OptionalMemberChange> {
    if site.kind != "type"
        || !site.old_sig.contains('|')
        || !site.new_sig.contains('|')
        || old_root.has_error()
        || new_root.has_error()
        || src.original_old() != src.old
        || src.original_new() != src.new.as_ref()
        || has_ts_signature_directive(old_root, &src.old)
        || has_ts_signature_directive(new_root, &src.new)
    {
        return None;
    }
    let old_value = exported_type_alias(old_root, &src.old, site.name)?;
    let new_value = exported_type_alias(new_root, &src.new, site.name)?;
    let old_outer = old_value.parent()?.parent()?;
    let new_outer = new_value.parent()?.parent()?;
    if normalized_prefix(old_outer, old_value, &src.old)?
        != normalized_prefix(new_outer, new_value, &src.new)?
        || normalized_suffix(old_outer, old_value, &src.old)?
            != normalized_suffix(new_outer, new_value, &src.new)?
    {
        return None;
    }
    let old = arms(old_value)?;
    let new = arms(new_value)?;
    let count = old.len();
    if count != new.len() {
        return None;
    }
    let mut occurrences = HashMap::<String, usize>::new();
    let mut tags = HashMap::<String, BTreeSet<TypeAtom>>::new();
    let mut added = HashSet::new();
    for (before, after) in old.into_iter().zip(new) {
        if has_invalid_member_modifier(before) || has_invalid_member_modifier(after) {
            return None;
        }
        let before = normalized_members(before, &src.old)?;
        for (_, property) in &before {
            if property.kind() != "property_signature" {
                return None;
            }
            let name = member_name(*property, &src.old)??;
            let ty = simple_annotation_type(property.child_by_field_name("type")?, &src.old)?;
            if name.contains('\\') || !ty.iter().all(is_scalar_atom) {
                return None;
            }
            *occurrences.entry(name.clone()).or_default() += 1;
            if !ts_property_signature_is_optional(*property)
                && let [tag @ (TypeAtom::True | TypeAtom::False | TypeAtom::StrLit(Some(_)))] =
                    ty.as_slice()
            {
                tags.entry(name).or_default().insert(tag.clone());
            }
        }
        let after = normalized_members(after, &src.new)?;
        let optional = after
            .iter()
            .filter_map(|(_, member)| properties::optional_scalar_property(*member, &src.new))
            .collect();
        let diff = optional_superset(before, after, &src.old, &src.new)?;
        if !diff.is_subset(&optional) || (!diff.is_empty() && !added.is_empty()) {
            return None;
        }
        added.extend(diff);
    }
    if added.is_empty()
        || added.iter().any(|key| occurrences.contains_key(key))
        || !tags.values().any(|values| values.len() == count)
    {
        return None;
    }
    let retained = occurrences
        .into_iter()
        .filter_map(|(key, n)| (n == count).then_some(key))
        .collect();
    Some(OptionalMemberChange {
        literal_producers_only: true,
        retained: Some(retained),
        added,
    })
}
