//! root / src の正確なモジュール名から、通常の Python パッケージを解決する。
//! 削除の帰属では、単一の root にある namespace package の子モジュールも調べる。

use std::path::{Path, PathBuf};

/// `parent` の直下の `name` の項目 (`Some(None)` は無い)。symlink と、大文字小文字だけが違う名前の
/// 項目 (大文字小文字を区別しないファイルシステムでは同じ項目を指し得る) があれば決めない (`None`)。
fn exact_entry(parent: &Path, name: &str) -> Option<Option<PathBuf>> {
    let mut result = None;
    for entry in std::fs::read_dir(parent).ok()? {
        let entry = entry.ok()?;
        let file = entry.file_name();
        if !file.to_string_lossy().eq_ignore_ascii_case(name) {
            continue;
        }
        if file != name || entry.file_type().ok()?.is_symlink() || result.is_some() {
            return None;
        }
        result = Some(entry.path());
    }
    Some(result)
}

/// `parent` の直下に、`name` を拡張モジュール・バイトコード・スタブなど (`.so`・`.pyd`・`.pyc`・`.pyi`・
/// `.pyw`) として持つ項目があるか。大文字小文字を区別しないファイルシステムでは `HELPERS.PYI` も `helpers` の
/// スタブになるので、大文字小文字を区別せずに比べる。
fn competing_module(parent: &Path, name: &str) -> Option<bool> {
    let prefix = format!("{}.", name.to_ascii_lowercase());
    for entry in std::fs::read_dir(parent).ok()? {
        let entry = entry.ok()?;
        let file = entry.file_name();
        let file = file.to_str()?.to_ascii_lowercase();
        if file.starts_with(&prefix)
            && matches!(
                Path::new(&file).extension().and_then(|e| e.to_str()),
                Some("so" | "pyd" | "pyc" | "pyi" | "pyw")
            )
        {
            return Some(true);
        }
    }
    Some(false)
}

fn package_initializer(parent: &Path) -> Option<PathBuf> {
    if competing_module(parent, "__init__")? {
        return None;
    }
    exact_entry(parent, "__init__.py").flatten()
}

fn inert_initializer(init: &Path) -> Option<()> {
    let path = camino::Utf8Path::from_path(init)?;
    let source = crate::engine::parser::read_file(path).ok()?;
    if source.len() > 1_000_000 {
        return None;
    }
    let tree =
        crate::engine::parser::parse_source(&source, crate::language::LangId::Python).ok()?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    let mut cursor = root.walk();
    if root.named_children(&mut cursor).all(|node| {
        matches!(node.kind(), "comment" | "pass_statement")
            || (node.kind() == "expression_statement"
                && node.named_child(0).is_some_and(|n| {
                    let mut cursor = n.walk();
                    n.kind() == "string"
                        && !n
                            .named_children(&mut cursor)
                            .any(|child| child.kind() == "interpolation")
                }))
    }) {
        Some(())
    } else {
        None
    }
}

pub(crate) fn resolve(dir: &str, module: &str) -> Option<String> {
    resolve_with_package_check(dir, module, inert_initializer)
}

pub(super) fn resolve_with_package_check(
    dir: &str,
    module: &str,
    package_check: impl FnMut(&Path) -> Option<()>,
) -> Option<String> {
    resolve_local(dir, module, false, package_check)
}

/// `resolve` に加え、staged の snapshot が書き出さなかった要素 (symlink・gitlink) が解決に使う名前を
/// 隠し得ないことを確かめる。書き出さなかった `__init__.py` の symlink は、実際の checkout では
/// パッケージを作り、同じ名前の `.py` より先に選ばれる。
pub(super) fn resolve_in_view(dir: &str, module: &str) -> Option<String> {
    let resolved = resolve(dir, module)?;
    let view = crate::git_support::tree_view(Path::new(dir));
    (!view_hides_module(&view, module)).then_some(resolved)
}

/// [`scan_workspace`] が見る項目の上限。
const MAX_ENTRIES: usize = 200_000;

/// [`scan_workspace`] で見つけた項目の種類。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryKind {
    File,
    Directory,
    Symlink,
}

/// `dir` を refs と同じ ignore・隠しファイルの規則で走査し (`__pycache__` には入らない)、項目を `dir` からの
/// 相対パスで `visit` に渡す。並列に走査するので、渡す順は決まらない。staged の snapshot が書き出さなかった
/// symlink も渡す。走査できないか、大きすぎるか、中身の分からない gitlink があれば `None`。
pub(crate) fn scan_workspace(dir: &Path, visit: impl Fn(&Path, EntryKind) + Sync) -> Option<()> {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let count = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    ignore::WalkBuilder::new(dir)
        .filter_entry(|entry| entry.file_name() != "__pycache__")
        .build_parallel()
        .run(|| {
            Box::new(|entry| {
                let found = entry
                    .ok()
                    .and_then(|entry| Some((entry.file_type()?, entry)));
                let (Some((kind, entry)), true) =
                    (found, count.fetch_add(1, Ordering::Relaxed) < MAX_ENTRIES)
                else {
                    failed.store(true, Ordering::Relaxed);
                    return ignore::WalkState::Quit;
                };
                if let Ok(relative) = entry.path().strip_prefix(dir) {
                    visit(
                        relative,
                        if kind.is_symlink() {
                            EntryKind::Symlink
                        } else if kind.is_dir() {
                            EntryKind::Directory
                        } else {
                            EntryKind::File
                        },
                    );
                }
                ignore::WalkState::Continue
            })
        });
    if failed.into_inner() {
        return None;
    }
    let view = crate::git_support::tree_view(dir);
    let omitted = view.omitted()?;
    if count.into_inner() + omitted.len() > MAX_ENTRIES {
        return None;
    }
    for (path, kind) in omitted {
        if matches!(kind, crate::git_support::OmittedKind::Gitlink) {
            return None;
        }
        visit(path, EntryKind::Symlink);
    }
    Some(())
}

/// workspace の中で、root と `src` の直下以外の場所にあるモジュール (`x.py`・`x.pyc`・拡張
/// モジュール)・パッケージ (`x/__init__.py`)・namespace package になり得るディレクトリ (`x/`)・
/// symlink の名前。スクリプトの実行は自身のディレクトリを、pytest はテストの basedir を `sys.path` の
/// 先頭に入れるので、そうした場所の同じ名前のモジュールは、root や `src` から解決したファイルより
/// 先に選ばれ得る (root が `sys.path` に無ければ namespace package も選ばれる)。staged の snapshot が
/// 書き出さなかった symlink の名前と、それを初期化子に持つパッケージの名前も含める。走査できなければ
/// `None` ([`scan_workspace`])。
pub(super) fn modules_outside_roots(dir: &str) -> Option<std::collections::HashSet<String>> {
    let names = std::sync::Mutex::new(std::collections::HashSet::new());
    scan_workspace(Path::new(dir), |relative, kind| {
        let mut names = names.lock().expect("Python module names poisoned");
        record_module(relative, kind, &mut names);
    })?;
    Some(names.into_inner().expect("Python module names poisoned"))
}

/// `relative` がモジュール・パッケージの初期化子・ディレクトリ・symlink なら、`import` で選ばれ得る
/// その名前を `names` に入れる。root と `src` の直下のモジュールとパッケージは `resolve` が調べる。
/// symlink は先がディレクトリやパッケージかもしれないので、置き場によらず名前と親の名前を入れる。
fn record_module(relative: &Path, kind: EntryKind, names: &mut std::collections::HashSet<String>) {
    let Some(name) = relative.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let parent = relative.parent().unwrap_or_else(|| Path::new(""));
    let stem = name.split('.').next().unwrap_or(name);
    let at_root =
        |directory: &Path| directory.as_os_str().is_empty() || directory == Path::new("src");
    if kind == EntryKind::Symlink {
        names.insert(stem.to_owned());
        if let Some(package) = parent.file_name().and_then(|package| package.to_str()) {
            names.insert(package.to_owned());
        }
        return;
    }
    if kind == EntryKind::Directory {
        if !at_root(parent) {
            names.insert(name.to_owned());
        }
        return;
    }
    let module = matches!(
        Path::new(name)
            .extension()
            .and_then(|extension| extension.to_str()),
        Some("py" | "pyw" | "pyc" | "so" | "pyd")
    );
    if !module {
        return;
    }
    if stem == "__init__" {
        if let Some(package) = parent.file_name().and_then(|package| package.to_str())
            && !at_root(parent.parent().unwrap_or_else(|| Path::new("")))
        {
            names.insert(package.to_owned());
        }
    } else if !at_root(parent) {
        names.insert(stem.to_owned());
    }
}

/// 属性の出所を調べる場合は、初期化子のない一意な親ディレクトリにも実在する子を探す。
pub(super) fn is_inert_package_submodule(dir: &str, module: &str) -> bool {
    if resolve_local(dir, module, true, inert_initializer).is_none() {
        return false;
    }
    let view = crate::git_support::tree_view(Path::new(dir));
    !view_hides_module(&view, module)
}

/// 書き出さなかった要素が、`module` の解決に使う名前 (省略された初期化子や競合するモジュール) を
/// 隠し得るか。記録を使えなければ隠し得るとする。
fn view_hides_module(view: &crate::git_support::TreeView, module: &str) -> bool {
    let Some(omitted) = view.omitted() else {
        return true;
    };
    if omitted.is_empty() {
        return false;
    }
    for mut prefix in [PathBuf::new(), PathBuf::from("src")] {
        for part in module.split('.') {
            prefix.push(part);
            if view.hides(&prefix)
                || view.hides(&prefix.with_extension("py"))
                || view.hides(&prefix.with_extension("so"))
                || view.hides(&prefix.join("__init__.py"))
                || view.hides(&prefix.join("__init__.so"))
            {
                return true;
            }
        }
    }
    false
}

fn resolve_local(
    dir: &str,
    module: &str,
    allow_namespace_parent: bool,
    mut package_check: impl FnMut(&Path) -> Option<()>,
) -> Option<String> {
    let parts: Vec<_> = module.split('.').collect();
    if parts.is_empty()
        || parts.iter().any(|part| {
            part.is_empty()
                || !part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                || part.as_bytes()[0].is_ascii_digit()
        })
    {
        return None;
    }
    let root = std::fs::canonicalize(dir).ok()?;
    let roots = [root.clone(), root.join("src")];
    let mut selected = None;
    for source_root in roots {
        if !source_root.try_exists().ok()? {
            continue;
        }
        if std::fs::symlink_metadata(&source_root)
            .ok()?
            .file_type()
            .is_symlink()
        {
            return None;
        }
        let first = parts[0];
        let has_prefix = source_root.join(first).try_exists().ok()?
            || source_root.join(format!("{first}.py")).try_exists().ok()?
            || competing_module(&source_root, first)?;
        if !has_prefix {
            continue;
        }
        if selected.is_some() {
            return None;
        }
        selected = Some(source_root);
    }
    let mut parent = selected?;
    for package in &parts[..parts.len() - 1] {
        if competing_module(&parent, package)?
            || parent.join(format!("{package}.py")).try_exists().ok()?
        {
            return None;
        }
        parent = exact_entry(&parent, package).flatten()?;
        if !parent.is_dir() {
            return None;
        }
        if !allow_namespace_parent
            || parent.join("__init__.py").try_exists().ok()?
            || competing_module(&parent, "__init__")?
        {
            package_check(&package_initializer(&parent)?)?;
        }
    }
    let name = parts.last()?;
    if competing_module(&parent, name)? {
        return None;
    }
    let file = exact_entry(&parent, &format!("{name}.py"))?;
    if file.is_none() && parent.join(format!("{name}.py")).try_exists().ok()? {
        return None;
    }
    let package_dir = exact_entry(&parent, name)?;
    if package_dir.is_none() && parent.join(name).try_exists().ok()? {
        return None;
    }
    let package = if let Some(p) = package_dir {
        if p.is_dir()
            && (p.join("__init__.py").try_exists().ok()? || competing_module(&p, "__init__")?)
        {
            package_check(&package_initializer(&p)?)?;
            Some(exact_entry(&p, "__init__.py").flatten()?)
        } else {
            None
        }
    } else {
        None
    };
    let path = match (file, package) {
        (Some(file), None) | (None, Some(file)) => file,
        _ => return None,
    };
    if !path.is_file() {
        return None;
    }
    let path = std::fs::canonicalize(path).ok()?;
    let relative = path.strip_prefix(&root).ok()?.to_str()?;
    Some(crate::git_support::normalize_workspace_separators(relative))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omitted_initializer_cannot_prove_a_namespace_submodule() {
        let root = tempfile::tempdir().unwrap();
        crate::git_support::fake_snapshot_record(
            root.path(),
            r#"{"path":"pkg/__init__.py","kind":"symlink","target":"regular_file"}"#,
        );
        std::fs::write(root.path().join("pkg/u.py"), "").unwrap();
        assert!(!is_inert_package_submodule(
            root.path().to_str().unwrap(),
            "pkg.u"
        ));
    }

    /// 大文字小文字を区別しないファイルシステムでは `HELPERS.PYI` も `helpers` のスタブになるので、
    /// 大文字小文字だけが違うスタブ・拡張モジュールもモジュールと競合させ、解決しない。競合する項目が
    /// 無ければ従来どおり解決する (対照)。
    #[test]
    fn competing_modules_differing_only_in_case_prevent_resolution() {
        for stub in [
            "HELPERS.PYI",
            "Helpers.pyi",
            "helpers.PYD",
            "helpers.pyw",
            "HELPERS.cpython-312-x86_64-linux-gnu.so",
        ] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("helpers.py"), "class Loader:\n    pass\n").unwrap();
            std::fs::write(dir.path().join(stub), "").unwrap();
            assert_eq!(
                resolve(dir.path().to_str().unwrap(), "helpers"),
                None,
                "{stub}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("helpers.py"), "class Loader:\n    pass\n").unwrap();
        assert_eq!(
            resolve(dir.path().to_str().unwrap(), "helpers").as_deref(),
            Some("helpers.py")
        );
    }

    #[test]
    fn exact_roots_do_not_resolve_suffix_matches_or_competing_packages() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("workspace/pkg")).unwrap();
        std::fs::write(root.join("workspace/pkg/api.py"), "").unwrap();
        assert_eq!(resolve(root.to_str().unwrap(), "pkg.api"), None);
        std::fs::create_dir_all(root.join("src/pkg")).unwrap();
        std::fs::write(root.join("src/pkg/__init__.py"), "").unwrap();
        std::fs::write(root.join("src/pkg/api.py"), "").unwrap();
        assert_eq!(
            resolve(root.to_str().unwrap(), "pkg.api").as_deref(),
            Some("src/pkg/api.py")
        );
        std::fs::create_dir_all(root.join("pkg")).unwrap();
        std::fs::write(root.join("pkg/__init__.py"), "").unwrap();
        // 別 root の同名パッケージには対象モジュールが無くても曖昧。
        assert_eq!(resolve(root.to_str().unwrap(), "pkg.api"), None);
    }

    #[test]
    fn namespace_case_stubs_and_package_initialization_remain_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let text = root.to_str().unwrap();
        std::fs::create_dir_all(root.join("pkg")).unwrap();
        std::fs::write(root.join("pkg/api.py"), "").unwrap();
        assert_eq!(resolve(text, "pkg.api"), None);
        std::fs::write(
            root.join("pkg/__init__.py"),
            "\"package\"\n# marker\npass\n",
        )
        .unwrap();
        assert_eq!(resolve(text, "pkg.api").as_deref(), Some("pkg/api.py"));
        assert_eq!(resolve(text, "pkg.API"), None);
        std::fs::write(root.join("pkg/api.pyi"), "").unwrap();
        assert_eq!(resolve(text, "pkg.api"), None);
        std::fs::remove_file(root.join("pkg/api.pyi")).unwrap();
        std::fs::write(root.join("pkg/api.test.so"), "").unwrap();
        assert_eq!(resolve(text, "pkg.api"), None);
        std::fs::remove_file(root.join("pkg/api.test.so")).unwrap();
        std::fs::write(root.join("pkg/__init__.py"), "__path__ = ['elsewhere']\n").unwrap();
        assert_eq!(resolve(text, "pkg.api"), None);
        std::fs::write(root.join("pkg/__init__.py"), "f'{mutate()}'\n").unwrap();
        assert_eq!(resolve(text, "pkg.api"), None);
        std::fs::write(root.join("pkg/__init__.py"), "").unwrap();
        std::fs::create_dir(root.join("pkg/api")).unwrap();
        std::fs::write(
            root.join("pkg/api/__init__.py"),
            "from elsewhere import *\n",
        )
        .unwrap();
        assert_eq!(resolve(text, "pkg.api"), None);
    }
}
