//! TypeScript literal union alias の意味的同値判定。

use super::*;

/// 同一ファイル内で有限 literal 集合として証明でき、型パラメータ列も不変なら互換とする。
pub(crate) fn detect_equivalent_literal_union_alias_compatible_mod(
    site: &CompatibleModSite<'_>,
    sources: &mut SignatureSourceCache<'_>,
) -> Option<CompatibleApiModification> {
    let lang = site.lang_in(TS_ONLY_LANGS)?;
    if site.kind != "type" {
        return None;
    }
    let pair = sources.get(site)?.js_pair(lang)?;
    let (old, new) = (pair.old_tree(), pair.new_tree());
    if old.root.has_error() || new.root.has_error() {
        return None;
    }
    let old_params = type_alias_type_parameter_tokens(old, site.name)?;
    let new_params = type_alias_type_parameter_tokens(new, site.name)?;
    if old_params != new_params {
        return None;
    }
    let old_values = eval_named_literal_union(old, site.name)?;
    let new_values = eval_named_literal_union(new, site.name)?;
    (old_values == new_values).then(|| site.compatible("equivalent_literal_union_alias"))
}
