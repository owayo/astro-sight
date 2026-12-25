//! 末尾に省略できる引数を足した関数と同じ名前の宣言を、差分のほかの所でも変えたか。
//!
//! 参照は名前で探すので、同じ名前の別の宣言を壊す差分では、足した引数に届かない呼び出しを影響から外せない。
//! 構文を読めないファイルを変えた差分でも、同じ名前の宣言が無いと言えないので外さない。見出しに書いた型を
//! ほかのファイルで変えたときも、呼び出しが壊れうるので外さない。

use std::collections::{BTreeMap, BTreeSet, HashSet};

use camino::Utf8Path;

use super::FileContext;
use super::removed::{Side, Versions};
use crate::engine::optional_params::{changed_types, header, may_declare_types};
use crate::engine::refs::is_unanalyzable_source_ext;
use crate::engine::{callable_contract, parser, symbols};
use crate::language::{LangId, normalize_identifier};
use crate::models::impact::DiffFile;

const MISSING: &str = "/dev/null";

/// 変えた後の `file` が、構文を読めないソースか。`has_error` は、解析したファイルに構文エラーがあるか。
pub(super) fn is_opaque(file: &DiffFile, has_error: Option<bool>) -> bool {
    has_error.unwrap_or_else(|| {
        let path = Utf8Path::new(&file.new_path);
        file.new_path != MISSING
            && (LangId::from_path(path).is_ok()
                || path.extension().is_some_and(is_unanalyzable_source_ext))
    })
}

/// 同じ名前の宣言をほかのファイルでも変えた関数を、省略できる引数を足しただけの関数から外す。同じファイルの
/// 宣言は [`crate::engine::optional_params::ExtendedFunctions::of`] で比べる。
pub(super) fn settle(
    contexts: &mut [FileContext],
    files: &[DiffFile],
    versions: &Versions<'_>,
    is_opaque: bool,
) {
    let extended = contexts.iter().map(|context| context.reach.extended());
    let names: HashSet<String> = extended
        .flat_map(|extended| extended.names().cloned())
        .collect();
    if names.is_empty() {
        return;
    }
    let contested = if is_opaque {
        None
    } else {
        let changed = files.iter().map(|file| {
            let mut contexts = contexts.iter();
            let own = contexts.find(|context| context.new_path == file.new_path);
            let mut names = names.clone();
            names.retain(|name| {
                own.is_none_or(|context| context.reach.extended().get(name).is_none())
            });
            changed_names(versions, file, &names)
        });
        changed.collect::<Option<Vec<_>>>()
    };
    let mut contested: HashSet<String> =
        contested.map_or(names, |changed| changed.into_iter().flatten().collect());
    for context in contexts.iter() {
        let extended = context.reach.extended();
        let kept = extended.names().filter(|name| !contested.contains(*name));
        let kept: Vec<_> = kept
            .filter_map(|name| Some((name.clone(), &extended.get(name)?.mentions)))
            .collect();
        if kept.is_empty() {
            continue;
        }
        // 同じファイルの型は、`ExtendedFunctions::of` で比べている。
        let others = files
            .iter()
            .filter(|file| file.new_path != context.new_path);
        let changed = others.filter_map(|file| {
            let path = if file.new_path == MISSING {
                &file.old_path
            } else {
                &file.new_path
            };
            let read = |side, path: &str| {
                if path == MISSING {
                    return Some(Vec::new());
                }
                versions.read(side, path)
            };
            may_declare_types(context.lang_id, path).then(|| {
                let old = read(Side::Old, &file.old_path)?;
                changed_types(path, &old, &read(Side::New, &file.new_path)?)
            })
        });
        let changed = changed.collect::<Option<Vec<_>>>();
        contested.extend(kept.into_iter().filter_map(|(name, mentions)| {
            let is_changed = changed
                .as_ref()
                .is_none_or(|files| files.iter().any(|types| !types.is_disjoint(mentions)));
            is_changed.then_some(name)
        }));
    }
    for context in contexts {
        for name in &contested {
            context.reach.revoke_extended(name);
        }
    }
}

/// `file` で宣言を変えた `names`。読めなければ `None`。
fn changed_names(
    versions: &Versions<'_>,
    file: &DiffFile,
    names: &HashSet<String>,
) -> Option<BTreeSet<String>> {
    let read = |side, path: &str| {
        if path == MISSING || LangId::from_path(Utf8Path::new(path)).is_err() {
            return Some(Declarations::new());
        }
        declarations(&versions.read(side, path)?, path, names)
    };
    let old = read(Side::Old, &file.old_path)?;
    let new = read(Side::New, &file.new_path)?;
    let found = old.keys().chain(new.keys());
    let changed = found.filter(|name| old.get(*name) != new.get(*name));
    Some(changed.cloned().collect())
}

/// 名前 → 囲む型と、宣言の見出し。
type Declarations = BTreeMap<String, Vec<(Option<String>, Vec<u8>)>>;

fn declarations(source: &[u8], path: &str, names: &HashSet<String>) -> Option<Declarations> {
    let mut found = Declarations::new();
    let is_written = |name: &String| memchr::memmem::find(source, name.as_bytes()).is_some();
    if !names.iter().any(is_written) {
        return Some(found);
    }
    let lang = LangId::from_path(Utf8Path::new(path)).ok()?;
    let tree = parser::parse_source(source, lang).ok()?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    let symbols = symbols::extract_symbols(root, source, lang).ok()?;
    let side = callable_contract::Side {
        root,
        source,
        symbols: &symbols,
    };
    for symbol in &symbols {
        let name = normalize_identifier(lang, &symbol.name);
        if names.contains(name.as_ref())
            && let Some(header) = header(side, lang, symbol)
        {
            let same = found.entry(name.into_owned()).or_default();
            same.push((symbol.container.clone(), header.to_owned()));
        }
    }
    found.values_mut().for_each(|same| same.sort());
    Some(found)
}
