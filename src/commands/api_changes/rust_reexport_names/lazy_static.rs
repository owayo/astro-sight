//! lazy_static の初期化式が生成する関数内の名前を、外側の module の再公開から区別する。

use super::{Index, Key, ProviderKind, private_module::Project};
use crate::commands::api_changes::cargo_files::Files;
use crate::commands::api_changes::rust_dependencies::crates::{CratePair, CrateVersion};
use crate::commands::api_changes::rust_dependencies::{File, Opened};
use crate::engine::impact::rust_cargo_config::config_keeps_sources;
use crate::engine::rust_edition::RustEdition;
use std::ops::Range;
use std::path::Path;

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
    let eligible = |key: &Key| {
        if &key.0 != module {
            return false;
        }
        matches!(versions[1].entries(key), [entry] if {
            let (_, provider) = versions[1].provider(module, *entry);
            provider.scope.is_some() && matches!(provider.kind, ProviderKind::Use { .. })
        })
    };
    if !changed.iter().any(eligible) {
        return;
    }
    let (Some(old_file), Some(new_file)) = (
        initializer_file(versions[0], &pair.old, module, old),
        initializer_file(versions[1], &pair.new, module, new),
    ) else {
        return;
    };
    let (old_root, before) = old_file.syntax();
    let (new_root, after) = new_file.syntax();
    let (Some(a), Some(b)) = (initializer(old_root, before), initializer(new_root, after)) else {
        return;
    };
    if before[..a.start] != after[..b.start] || before[a.end..] != after[b.end..] {
        return;
    }
    let Some([old, new]) = project.cargo_sources(|f| registry_source(f, Path::new(&pair.package)))
    else {
        return;
    };
    if !old.lines().eq(new.lines()) {
        return;
    }
    // 下流の pub use や glob の候補は既に列挙済み。この module の非公開の取り込みだけを外す。
    changed.retain(|key| !eligible(key));
}

fn initializer_file(
    index: &Index<'_>,
    krate: &CrateVersion<'_>,
    module: &[String],
    path: &str,
) -> Option<File> {
    if index.edition != Some(RustEdition::E2018OrLater)
        || !matches!(index.by_file.get(path).map(Vec::as_slice), Some([(m, _)]) if m == module)
    {
        return None;
    }
    for depth in 0..=module.len() {
        let parent = &module[..depth];
        let [scope] = index.scopes(parent) else {
            return None;
        };
        let Opened::File(file) = krate.open_file(&scope.file) else {
            return None;
        };
        if index.module_uncertain(parent)
            || !file.keeps_macro_prelude()
            || !file.scope_attributed(&scope.inline).is_empty()
            || !file.scope_body_attributed(&scope.inline).is_empty()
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
            return Some(file);
        }
    }
    None
}

/// ファイル直下の単独の宣言で、vec! の角括弧の範囲だけを比べなくてよい。
/// 型、可視性、宣言名、その後の別の宣言を範囲に含めない。
fn initializer(root: tree_sitter::Node<'_>, source: &[u8]) -> Option<Range<usize>> {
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
    let call = call?;
    if call.child_by_field_name("macro")?.utf8_text(source).ok()? != "lazy_static::lazy_static" {
        return None;
    }
    let body = call.named_child(1)?;
    let mut cursor = body.walk();
    let tokens: Vec<_> = body.children(&mut cursor).collect();
    let [
        open,
        vis,
        kw,
        reference,
        name,
        colon,
        rest @ ..,
        eq,
        callee,
        bang,
        list,
        semi,
        close,
    ] = tokens.as_slice()
    else {
        return None;
    };
    if [
        open.kind(),
        vis.kind(),
        kw.kind(),
        reference.utf8_text(source).ok()?,
        name.kind(),
        colon.kind(),
    ] != ["{", "pub", "static", "ref", "identifier", ":"]
        || rest.is_empty()
        || rest.iter().any(|t| matches!(t.kind(), "=" | ";"))
        || [
            eq.kind(),
            callee.utf8_text(source).ok()?,
            bang.kind(),
            list.kind(),
            semi.kind(),
            close.kind(),
        ] != ["=", "vec", "!", "token_tree", ";", "}"]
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
