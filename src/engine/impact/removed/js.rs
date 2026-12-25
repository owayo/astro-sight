//! JavaScript・TypeScript: CommonJS の公開名は、`require("./rates")` で受けたものの属性として指す。
//!
//! 公開名を消すか変えると、残った `rates.round(1)` や `const { round } = require("./rates")` は `undefined` になる。
//! ES Modules の宣言の削除は `api.rm` に出る。

use std::collections::{HashMap, HashSet};

use tree_sitter::Node;

use super::{
    Declaration, Found, Read, Removals, Side, Site, SourceFile, Tracked, Versions, directory,
};
use crate::engine::impact::js_module_uses::module_uses;
use crate::engine::parser;
use crate::engine::symbols::js_module_exports::{Exported, ModuleExports};
use crate::language::LangId;

/// CommonJS の公開名。
pub(super) fn declarations(root: Node<'_>, source: &[u8]) -> Vec<Declaration> {
    let exports = ModuleExports::collect(root, source);
    exports
        .keys
        .into_iter()
        .map(|(name, at)| Declaration::named(name, at, "variable"))
        .collect()
}

/// 参照のあるファイル。
pub(super) struct File {
    is_broken: bool,
    uses: Vec<Use>,
}

struct Use {
    name: String,
    site: Site,
    /// 取り込む先。
    specifier: String,
}

impl File {
    pub(super) fn sites(&mut self) -> Vec<&mut Site> {
        self.uses.iter_mut().map(|one| &mut one.site).collect()
    }
}

pub(super) fn read(file: &SourceFile<'_, '_>, is_wanted: &dyn Fn(&str) -> bool) -> File {
    let uses = module_uses(file.root, file.source).into_iter();
    File {
        is_broken: file.root.has_error(),
        uses: uses
            .filter_map(|one| {
                Some(Use {
                    name: one.name.filter(|name| is_wanted(name))?,
                    site: Site::of(one.at),
                    specifier: one.specifier,
                })
            })
            .collect(),
    }
}

/// `importer` に書いた相対の `specifier` が読みうるファイル。Node.js が探す順に並ぶ。
fn candidates(importer: &str, specifier: &str) -> Vec<String> {
    if !specifier.starts_with('.') {
        return Vec::new();
    }
    let mut parts: Vec<&str> = directory(importer).split('/').collect();
    parts.retain(|part| !part.is_empty());
    for part in specifier.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Vec::new();
                }
            }
            part => parts.push(part),
        }
    }
    let base = parts.join("/");
    const EXTENSIONS: [&str; 8] = ["js", "json", "cjs", "mjs", "ts", "tsx", "cts", "jsx"];
    let index = match base.is_empty() {
        true => "index".to_owned(),
        false => format!("{base}/index"),
    };
    let named = EXTENSIONS.map(|extension| format!("{base}.{extension}"));
    let indexed = EXTENSIONS.map(|extension| format!("{index}.{extension}"));
    std::iter::once(base).chain(named).chain(indexed).collect()
}

/// 変更後のモジュールが、名前を渡すか。決まらなければ `None`。
fn provides(path: &str, name: &str, versions: &Versions<'_>) -> Option<bool> {
    let mut visited = HashSet::new();
    let mut pending = vec![path.to_owned()];
    let mut is_certain = true;
    while let Some(path) = pending.pop() {
        if !visited.insert(path.clone()) {
            continue;
        }
        let lang = LangId::from_path(camino::Utf8Path::new(&path)).ok();
        let source = versions.read(Side::New, &path);
        let Some((lang, source)) = lang.zip(source) else {
            is_certain = false;
            continue;
        };
        let Ok(tree) = parser::parse_source(&source, lang) else {
            return None;
        };
        let root = tree.root_node();
        let exports = ModuleExports::collect(root, &source);
        if exports.names.contains_key(name) {
            return Some(true);
        }
        // ES Modules の公開名は、ここでは読まない。
        is_certain &= !exports.is_open && !root.has_error();
        let mut cursor = root.walk();
        is_certain &= root
            .named_children(&mut cursor)
            .all(|statement| statement.kind() != "export_statement");
        let whole = match exports.whole {
            Some(Exported::Required(whole)) if whole.name.is_none() => Some(whole.specifier),
            Some(Exported::Required(_)) => {
                is_certain = false;
                None
            }
            _ => None,
        };
        for specifier in exports.spreads.iter().chain(&whole) {
            match existing(&path, specifier, versions) {
                Some(next) => pending.push(next),
                None => is_certain = false,
            }
        }
    }
    is_certain.then_some(false)
}

fn existing(importer: &str, specifier: &str, versions: &Versions<'_>) -> Option<String> {
    candidates(importer, specifier)
        .into_iter()
        .find(|path| versions.read(Side::New, path).is_some())
}

pub(super) fn judge(
    removals: &Removals,
    files: &[Read<File>],
    versions: &Versions<'_>,
    found: &mut Found<'_>,
) {
    // (取り込む先のファイル, 名前) → 変更後も渡すか。
    let mut known: HashMap<(String, String), Option<bool>> = HashMap::new();
    for file in files {
        for one in &file.content.uses {
            let candidates = candidates(&file.path, &one.specifier);
            for (index, removal) in removals.named(Tracked::JavaScript, &one.name) {
                if !candidates.contains(&removal.old_path) {
                    continue;
                }
                let now = existing(&file.path, &one.specifier, versions);
                let is_kept = match now {
                    // 取り込む先そのものが無くなった。
                    None => Some(false),
                    Some(now) => *known
                        .entry((now.clone(), one.name.clone()))
                        .or_insert_with(|| provides(&now, &one.name, versions)),
                };
                if is_kept != Some(true) {
                    let is_certain = is_kept == Some(false) && !file.content.is_broken;
                    found.add(index, &file.path, &one.site, is_certain);
                }
            }
        }
    }
}
