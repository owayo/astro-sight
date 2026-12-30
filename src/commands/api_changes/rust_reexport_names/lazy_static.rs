//! lazy_static の初期化式が生成する関数内の名前を、外側の module の再公開から区別する。

use super::{Index, Key, ProviderKind, index::Scope, private_module::Project};
use crate::commands::api_changes::cargo_files::Files;
use crate::commands::api_changes::rust_dependencies::crates::{CratePair, CrateVersion};
use crate::commands::api_changes::rust_dependencies::{File, Opened};
use crate::engine::impact::rust_cargo_config::config_keeps_sources;
use crate::engine::rust_edition::RustEdition;
use crate::engine::rust_use_tree::UsePathOrigin;
use std::collections::HashSet;
use std::ops::Range;
use std::path::Path;
use tree_sitter::Node;

pub(super) fn exclude_initializer_imports(
    project: &Project<'_>,
    pair: &CratePair<'_>,
    versions: &[&Index<'_>; 2],
    pairs: &[(String, String)],
    changed: &mut Vec<Key>,
) {
    let [(old, new)] = pairs else { return };
    if changed.is_empty() || old != new {
        return;
    }
    let Some([(module, _)]) = versions[1].by_file.get(new).map(Vec::as_slice) else {
        return;
    };
    if module.is_empty() {
        return;
    }
    let [scope] = versions[1].scopes(module) else {
        return;
    };
    let [call] = scope.exports.opaque.as_slice() else {
        return;
    };
    if call.macro_name.as_deref() != Some("lazy_static") {
        return;
    }
    let (Some((old_file, old_import)), Some((new_file, new_import))) = (
        initializer_file(versions[0], &pair.old, module, old),
        initializer_file(versions[1], &pair.new, module, new),
    ) else {
        return;
    };
    let (old_root, before) = old_file.syntax();
    let (new_root, after) = new_file.syntax();
    let (Some(a), Some(b)) = (
        initializer(old_root, before, old_import),
        initializer(new_root, after, new_import),
    ) else {
        return;
    };
    if old_import != new_import
        || before[..a.start] != after[..b.start]
        || before[a.end..] != after[b.end..]
    {
        return;
    }
    let Some([old, new]) = project.cargo_sources(|f| registry_source(f, Path::new(&pair.package)))
    else {
        return;
    };
    if !old.lines().eq(new.lines()) {
        return;
    }
    // 親の非公開の宣言で引数に現れただけの名前も、同じマクロを介して比較候補になる。
    let parent_names: HashSet<_> = versions[1]
        .scopes(&[])
        .iter()
        .flat_map(|s| &s.exports.opaque)
        .flat_map(|call| &call.mentions)
        .collect();
    changed.retain(|key| {
        let parent = key.0.is_empty() && parent_names.contains(&key.1);
        if !parent && &key.0 != module {
            return true;
        }
        // pub use や別の宣言があれば残す。
        match versions[1].entries(key) {
            [] => !parent,
            [entry] => {
                let (_, provider) = versions[1].provider(&key.0, *entry);
                provider.scope.is_none() || !matches!(provider.kind, ProviderKind::Use { .. })
            }
            _ => true,
        }
    });
}

fn initializer_file(
    index: &Index<'_>,
    krate: &CrateVersion<'_>,
    module: &[String],
    path: &str,
) -> Option<(File, bool)> {
    if index.edition != Some(RustEdition::E2018OrLater)
        || !matches!(index.by_file.get(path).map(Vec::as_slice), Some([(m, _)]) if m == module)
    {
        return None;
    }
    let mut imported = false;
    for depth in 0..=module.len() {
        let parent = &module[..depth];
        let [scope] = index.scopes(parent) else {
            return None;
        };
        let Opened::File(file) = krate.open_file(&scope.file) else {
            return None;
        };
        if index.module_uncertain(parent)
            || !file.scope_attributed(&scope.inline).is_empty()
            || !file.scope_body_attributed(&scope.inline).is_empty()
        {
            return None;
        }
        if depth == 0
            && module.len() == 1
            && (!scope.exports.opaque.is_empty() || !file.keeps_macro_prelude())
        {
            imported = root_macro_import(index, scope, &file)?;
            continue;
        }
        if !file.keeps_macro_prelude()
            || !scope.exports.globs.is_empty()
            || scope
                .exports
                .providers
                .iter()
                .any(|p| p.name == "lazy_static")
            || (depth < module.len() && !scope.exports.opaque.is_empty())
        {
            return None;
        }
        if depth == module.len() {
            return Some((file, imported));
        }
    }
    None
}

/// 親の単独の非公開 static と、先頭の #[macro_use] extern crate lazy_static だけを認める。
fn root_macro_import(index: &Index<'_>, scope: &Scope, file: &File) -> Option<bool> {
    let exports = &scope.exports;
    let (root, source) = file.syntax();
    if root.has_error()
        || !exports.macro_bodies.is_empty()
        || exports.globs.iter().any(|g| {
            g.scope.is_none()
                || g.origin == UsePathOrigin::Anchored
                || !matches!(g.module.as_slice(), [head, ..] if head == "std")
        })
        || exports.providers.iter().any(|p| p.name == "std")
    {
        return None;
    }
    let mut cursor = root.walk();
    let mut items = root
        .named_children(&mut cursor)
        .filter(|item| !matches!(item.kind(), "line_comment" | "block_comment"))
        .peekable();
    let imported = items.peek().is_some_and(|item| {
        item.kind() == "attribute_item" && item.utf8_text(source) == Ok("#[macro_use]")
    });
    if imported {
        items.next();
        let item = items.next()?;
        if item.kind() != "extern_crate_declaration"
            || item.utf8_text(source).ok()? != "extern crate lazy_static;"
        {
            return None;
        }
    }
    // 別の module の #[macro_export] も含めて、同じ名前の束縛を確かめる。
    match index.entries(&(Vec::new(), "lazy_static".into())) {
        [] if !imported => {}
        [entry] if imported => {
            let (_, binding) = index.provider(&[], *entry);
            if !matches!(&binding.kind, ProviderKind::ExternCrate(name) if name == "lazy_static") {
                return None;
            }
        }
        _ => return None,
    }
    let mut seen = false;
    for item in items {
        if crate::engine::impact::changes_name_resolution(item, source) {
            return None;
        }
        if item.kind() == "macro_invocation" {
            if seen {
                return None;
            }
            static_value(item, source, imported, false)?;
            seen = true;
        }
    }
    (exports.opaque.len() == usize::from(seen)).then_some(imported)
}

/// 単独の static ref 宣言だけを認め、型と末尾のセミコロンを除いた初期化式を返す。
fn static_value<'t>(
    call: Node<'t>,
    source: &[u8],
    imported: bool,
    public: bool,
) -> Option<Vec<Node<'t>>> {
    let name = call.child_by_field_name("macro")?.utf8_text(source).ok()?;
    if !(name == "lazy_static::lazy_static" || (imported && name == "lazy_static")) {
        return None;
    }
    let body = call.named_child(1)?;
    let mut cursor = body.walk();
    let mut tokens = body.children(&mut cursor);
    if tokens.next()?.kind() != "{"
        || (public && tokens.next()?.kind() != "pub")
        || tokens.next()?.kind() != "static"
        || tokens.next()?.utf8_text(source).ok()? != "ref"
        || tokens.next()?.kind() != "identifier"
        || tokens.next()?.kind() != ":"
        || matches!(tokens.next()?.kind(), "=" | ";")
    {
        return None;
    }
    if tokens.find(|t| matches!(t.kind(), "=" | ";"))?.kind() != "=" {
        return None;
    }
    let mut value: Vec<_> = tokens.collect();
    if value.pop()?.kind() != "}"
        || value.pop()?.kind() != ";"
        || value.is_empty()
        || value.iter().any(|t| t.kind() == ";")
    {
        return None;
    }
    Some(value)
}

/// ファイル直下の単独の宣言で、vec! の角括弧の範囲だけを比べなくてよい。
/// 型、可視性、宣言名、その後の別の宣言を範囲に含めない。
fn initializer(root: Node<'_>, source: &[u8], imported: bool) -> Option<Range<usize>> {
    if root.has_error() {
        return None;
    }
    let mut cursor = root.walk();
    let mut call = None;
    for item in root.named_children(&mut cursor) {
        match item.kind() {
            "use_declaration" | "line_comment" | "block_comment" => {}
            "macro_invocation" if call.is_none() => call = Some(item),
            _ => return None,
        }
    }
    let value = static_value(call?, source, imported, true)?;
    let [callee, bang, list] = value.as_slice() else {
        return None;
    };
    if callee.utf8_text(source).ok()? != "vec"
        || bang.kind() != "!"
        || list.kind() != "token_tree"
        || list.child(0)?.kind() != "["
    {
        return None;
    }
    Some(list.byte_range())
}

/// 単一 package の crates.io 依存に限り、別の取得元・ターゲット別の束縛・同名の crate を除く。
fn registry_source(files: &Files<'_>, package: &Path) -> Option<String> {
    for dir in package.ancestors() {
        if !dir.as_os_str().is_empty() && !files.directory(dir) {
            return None;
        }
        let config = dir.join(".cargo");
        if !files.directory(&config) {
            return None;
        }
        for name in ["config", "config.toml"] {
            if files
                .text(&config.join(name))?
                .is_some_and(|s| !config_keeps_sources(&s))
            {
                return None;
            }
        }
        if dir != package && files.text(&dir.join("Cargo.toml"))?.is_some() {
            return None;
        }
    }
    let text = files.text(&package.join("Cargo.toml"))??;
    let manifest: toml::Table = text.parse().ok()?;
    let owner = manifest.get("package")?;
    if ["workspace", "target", "patch", "replace"]
        .iter()
        .any(|k| manifest.contains_key(*k))
        || owner.get("workspace").is_some()
        || owner.get("name")?.as_str()?.replace('-', "_") == "lazy_static"
        || manifest
            .get("lib")
            .and_then(|l| l.get("name"))
            .and_then(toml::Value::as_str)
            == Some("lazy_static")
        || !matches!(
            manifest.get("dependencies")?.get("lazy_static")?.as_str()?,
            "1.5" | "1.5.0" | "1.5.1" | "=1.5.0" | "=1.5.1"
        )
    {
        return None;
    }
    if let Some(lock) = files.text(&package.join("Cargo.lock"))? {
        let lock: toml::Table = lock.parse().ok()?;
        let mut matches = lock
            .get("package")?
            .as_array()?
            .iter()
            .filter(|p| p.get("name").and_then(toml::Value::as_str) == Some("lazy_static"));
        let dep = matches.next()?;
        if matches.next().is_some()
            || dep.get("source")?.as_str()?
                != "registry+https://github.com/rust-lang/crates.io-index"
            || !matches!(dep.get("version")?.as_str()?, "1.5.0" | "1.5.1")
        {
            return None;
        }
    }
    Some(text)
}
