//! Kotlin と PHP の別名。付けたファイルの中だけで使え、関数を使える位置も構文で決まる。

use std::collections::HashMap;
use std::rc::Rc;

use tree_sitter::Point;

use super::{AliasedUse, Aliases, ApiClosureCaches, Importer};
use crate::engine::impact::import_aliases::{Uses, uses_by_import};

/// import に書いた名前の位置 → その別名の利用と、利用した位置の種類。
pub(super) type FileAliases = HashMap<Point, Vec<(Uses, AliasedUse)>>;

pub(super) fn collect(
    importer: &Importer<'_>,
    caches: &mut ApiClosureCaches,
    found: &mut Aliases,
) -> Option<()> {
    let path = importer.path;
    if importer.root().has_error() {
        return None;
    }
    let cache = &mut caches.import_aliases.by_position;
    let aliases = Rc::clone(cache.entry(path.to_owned()).or_insert_with(|| {
        let source = &importer.file.source;
        let uses = uses_by_import(importer.root(), source, importer.file.lang_id);
        let uses = uses.into_iter().map(|(import, uses)| {
            let uses = uses.into_iter();
            let uses = uses.map(|(position, node)| (position, AliasedUse::new(path, node, source)));
            (import, uses.collect())
        });
        Rc::new(uses.collect())
    }));
    for import in &importer.imports {
        let Some(allowed) = importer.uses_of(import, caches) else {
            if importer.may_follow_old_place(caches) {
                return None;
            }
            // 別の関数の別名は、直していなくてよい。
            continue;
        };
        let uses = aliases.get(&Point::new(import.line, import.column));
        let uses = uses.into_iter().flatten();
        let uses = uses.filter(|(position, _)| allowed.overlaps(*position));
        found.uses.extend(uses.map(|(_, used)| used.clone()));
    }
    Some(())
}
