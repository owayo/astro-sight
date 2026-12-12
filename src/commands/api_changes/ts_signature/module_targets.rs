//! 相対の import の解決先を、在庫と解析ルート (staged では index の写し) のファイルシステムで
//! 確かめる (Issue #733)。
//!
//! 在庫のパスだけで決めた一意な候補は、TypeScript の解決と食い違い得る。次のどれかを確かめられ
//! なければ、解決先を決めない ([`ModuleTarget::Unverified`])。
//!
//! - ディレクトリを指す指定子 (`./proxy`・`.`・`..`・`./proxy/`) は、そのディレクトリの package.json の
//!   入口 (`types`・`typings`・`main`・`typesVersions`) で別のファイルに解かれる。node10 は同名の
//!   `proxy.js` があってもディレクトリの入口を選ぶ
//! - 宣言ファイル (`proxy.d.ts`・任意の拡張子の `styles.d.css.ts`) と、拡張子を書いた指定子の完全な
//!   名前に拡張子を補ったもの (node10 は `./proxy.js` を `proxy.js.ts` としても読む) は、在庫の候補と
//!   競合する。在庫に無い同名の候補 (ignore したファイル)、リンク、写しが書き出さなかった要素も、
//!   読むファイルを変え得る
//! - 大文字小文字を区別しないファイルシステムでは、綴りの違う候補 (`./READER` と `reader.ts`) も
//!   同じファイルに当たる
//! - 継承・参照を含む設定を読めない、または実効の `rootDirs`・`moduleSuffixes` が相対 import の
//!   探索先を変える場合は、対象のファイルを特定できない

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tree_sitter::Node;

use super::repository_audit::RepositoryFiles;
use crate::commands::dead_code_default_liveness::{resolve_relative_specifier, static_specifier};
use crate::git_support::{TreeView, is_link};

/// TypeScript がどのモードでも補い得る拡張子の和。
const EXTENSIONS: [&str; 11] = [
    ".ts", ".tsx", ".d.ts", ".js", ".jsx", ".mts", ".cts", ".d.mts", ".d.cts", ".mjs", ".cjs",
];

/// 指定子の解決先。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ModuleTarget {
    /// 在庫の 1 ファイル (`dir` 相対のパス) に決まった相対の指定子。
    File(String),
    /// 解決先を確かめられない相対の指定子。式や escape のように静的に読めない指定子も含む。
    Unverified,
    /// 相対でない指定子 (パッケージ名・絶対パスなど)。
    NotRelative,
}

impl ModuleTarget {
    /// 決まった在庫のファイル。
    pub(crate) fn file(&self) -> Option<&str> {
        match self {
            Self::File(path) => Some(path),
            Self::Unverified | Self::NotRelative => None,
        }
    }

    /// `target` を指し得るか。確かめられない相対の指定子は、指し得るものとみなす。
    pub(crate) fn may_be(&self, target: &str) -> bool {
        match self {
            Self::File(path) => path == target,
            Self::Unverified => true,
            Self::NotRelative => false,
        }
    }
}

/// 在庫のパス。大文字小文字だけが違うパスも、同じファイルに当たり得るものとして引ける。
#[derive(Default)]
pub(crate) struct PathIndex {
    /// 在庫のパス ([`resolve_relative_specifier`] に渡す形。値は使わない)。
    exact: HashMap<String, Vec<String>>,
    /// 小文字にしたパス → 在庫のパス。
    folded: HashMap<String, Vec<String>>,
}

impl PathIndex {
    pub(crate) fn new<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut index = Self::default();
        for path in paths {
            index.exact.insert(path.to_owned(), Vec::new());
            index
                .folded
                .entry(path.to_lowercase())
                .or_default()
                .push(path.to_owned());
        }
        index
    }

    /// `candidate` と大文字小文字を区別せずに同じ在庫のパス。
    fn folded(&self, candidate: &str) -> &[String] {
        self.folded
            .get(&candidate.to_lowercase())
            .map_or(&[], Vec::as_slice)
    }
}

/// `./`・`../` で始まるか、`.`・`..` の指定子。
fn is_relative(specifier: &str) -> bool {
    specifier.starts_with("./") || specifier.starts_with("../") || matches!(specifier, "." | "..")
}

/// ディレクトリだけを指す形 (`/`・`.`・`..` で終わる) の指定子か。
fn directory_form(specifier: &str) -> bool {
    matches!(specifier.rsplit('/').next(), Some("" | "." | ".."))
}

/// `importer` (`dir` 相対) のディレクトリから `specifier` を字句の上で解いた、`dir` 相対のパス
/// (空は解析ルート)。解析ルートの外へ出るなら None。
fn joined_path(importer: &str, specifier: &str) -> Option<String> {
    let parent = importer.rsplit_once('/').map_or("", |(parent, _)| parent);
    let mut parts: Vec<&str> = parent.split('/').filter(|part| !part.is_empty()).collect();
    for part in specifier.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// 字句の上の解決先 `joined` (`dir` 相対) を、TypeScript がどれかのモードで読み得るファイル。在庫の
/// 候補 ([`resolve_relative_specifier`]) に、宣言ファイル・完全な名前に拡張子を補ったもの・その
/// ディレクトリの index を足した和。`directory` (ディレクトリだけを指す形) なら index だけ。
fn competing_candidates(joined: &str, directory: bool) -> Vec<String> {
    let prefix = if joined.is_empty() {
        String::new()
    } else {
        format!("{joined}/")
    };
    let mut found: Vec<String> = Vec::new();
    let mut add = |path: String| {
        if !found.contains(&path) {
            found.push(path);
        }
    };
    for extension in EXTENSIONS {
        add(format!("{prefix}index{extension}"));
    }
    if directory {
        return found;
    }
    add(joined.to_owned());
    for extension in EXTENSIONS {
        add(format!("{joined}{extension}"));
    }
    if let Some((stem, extension)) = joined.rsplit_once('.')
        && !stem.is_empty()
        && !stem.ends_with('/')
        && !extension.contains('/')
    {
        // 任意の拡張子の宣言 (`./styles.css` は `styles.d.css.ts` を先に読む)。
        add(format!("{stem}.d.{extension}.ts"));
        // 拡張子を書いた指定子 (`./proxy.js`) は、拡張子を置き換えた名前 (`proxy.ts`・`proxy.d.ts`)
        // も読む。
        if matches!(
            extension,
            "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts"
        ) {
            for extension in EXTENSIONS {
                add(format!("{stem}{extension}"));
            }
        }
    }
    found
}

/// 字句の上の解決先 `joined` (`dir` 相対) を TypeScript が読み得るファイルのどれかが、大文字小文字を
/// 区別せずに `target` か。
pub(super) fn may_name(joined: &str, directory: bool, target: &str) -> bool {
    let target = target.to_lowercase();
    competing_candidates(joined, directory)
        .iter()
        .any(|candidate| candidate.to_lowercase() == target)
}

/// 無いことが確かな読み取りの失敗か。
fn absent(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

/// `root` の下の `relative` (空は `root` 自身)。
fn under(root: &Path, relative: &Path) -> PathBuf {
    if relative.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(relative)
    }
}

/// package.json が入口やパッケージの同一性に影響しないメタデータだけなら、通常の候補を使える。
fn metadata_only_manifest(path: &Path) -> Option<bool> {
    let source = crate::engine::bounded_read::read_utf8_file_limited(path, 1024 * 1024)?;
    if super::super::jsonc::has_duplicate_keys(source.as_bytes())? {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(&source).ok()?;
    let object = value.as_object()?;
    // 同じ名前と版は TypeScript が同じ package ID として扱い、別の宣言に転送し得る。
    Some(
        !(object.contains_key("name") && object.contains_key("version"))
            && object.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "name"
                        | "version"
                        | "private"
                        | "description"
                        | "license"
                        | "author"
                        | "contributors"
                        | "keywords"
                        | "repository"
                        | "homepage"
                        | "bugs"
                        | "scripts"
                )
            }),
    )
}

/// ディレクトリの入口や中身を確かめられない manifest、リンク、snapshot の省略が解決先を変え得るか。
pub(super) fn directory_may_redirect(root: &Path, directory: &Path, view: &TreeView) -> bool {
    let manifest = directory.join("package.json");
    if view.hides(directory) || view.hides(&manifest) {
        return true;
    }
    match std::fs::symlink_metadata(under(root, directory)) {
        Ok(metadata) if is_link(&metadata) => true,
        Ok(metadata) if metadata.is_dir() => {
            let path = root.join(manifest);
            match std::fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_file() && !is_link(&metadata) => {
                    metadata_only_manifest(&path) != Some(true)
                }
                Ok(_) => true,
                Err(error) => !absent(&error),
            }
        }
        Ok(_) => false,
        Err(error) => !absent(&error),
    }
}

/// index の写しに直下の設定が無いと、実際の checkout の祖先の設定が効き得る。
pub(crate) fn snapshot_project_known(dir: &str, checkout: Option<&str>) -> bool {
    let Some(checkout) = checkout.filter(|checkout| *checkout != dir) else {
        return true;
    };
    ["tsconfig.json", "jsconfig.json"]
        .iter()
        .any(|name| Path::new(dir).join(name).is_file())
        || super::repository_audit::project_configs_absent_above(Path::new(checkout)) == Some(true)
}

/// tsconfig / jsconfig と継承・参照先を読み、相対 import の探索先が通常どおりか確かめる。
pub(crate) fn relative_resolution_settled(root: &Path) -> bool {
    root.to_str()
        .and_then(|dir| RepositoryFiles::walk(dir, &HashSet::new()))
        .and_then(|files| files.relative_import_settings())
        .is_some()
}

/// (字句の上の解決先, ディレクトリだけを指す形か) → 解析ルートにある候補のファイル。確かめられ
/// なければ None。
type FoundFiles = HashMap<(String, bool), Option<Vec<String>>>;

/// 解析ルートのファイルシステムで、相対の指定子の候補を確かめる。結果は字句の上の解決先ごとに覚える。
pub(crate) struct ModuleFiles {
    /// 解析ルートの正規化したパス。
    root: PathBuf,
    view: OnceCell<Arc<TreeView>>,
    /// [`relative_resolution_settled`] の値。
    settled: OnceCell<bool>,
    found: RefCell<FoundFiles>,
}

impl ModuleFiles {
    /// `settled` は設定の監査の結果 ([`relative_resolution_settled`])。None なら、相対の指定子を
    /// 初めて解くときに監査する。
    pub(crate) fn new(root: PathBuf, settled: Option<bool>) -> Self {
        let cell = OnceCell::new();
        if let Some(settled) = settled {
            let _ = cell.set(settled);
        }
        Self {
            root,
            view: OnceCell::new(),
            settled: cell,
            found: RefCell::default(),
        }
    }

    fn view(&self) -> &TreeView {
        self.view
            .get_or_init(|| crate::git_support::tree_view(&self.root))
    }

    fn settled(&self) -> bool {
        *self
            .settled
            .get_or_init(|| relative_resolution_settled(&self.root))
    }

    /// `importer` (`dir` 相対) の `node` の指定子を、在庫のパス `inventory` と解析ルートで解く。
    /// 在庫の候補が 1 つで、大文字小文字の違いや宣言ファイル・完全な名前を含めてもほかに在庫の候補が
    /// 無く、解析ルートでもその候補だけが当たり、指すディレクトリが package.json で入口を変え得ず、
    /// 設定の監査が成り立つときだけ決める。
    pub(crate) fn resolve(
        &self,
        importer: &str,
        node: Node<'_>,
        source: &[u8],
        inventory: &PathIndex,
    ) -> ModuleTarget {
        if !matches!(node.kind(), "string" | "template_string") {
            return ModuleTarget::Unverified;
        }
        let Some(specifier) = static_specifier(node, source) else {
            return ModuleTarget::Unverified;
        };
        if !is_relative(specifier) {
            return ModuleTarget::NotRelative;
        }
        if !self.settled() {
            return ModuleTarget::Unverified;
        }
        let candidates = resolve_relative_specifier(importer, specifier, &inventory.exact);
        let [candidate] = candidates.as_slice() else {
            return ModuleTarget::Unverified;
        };
        let Some(joined) = joined_path(importer, specifier) else {
            return ModuleTarget::Unverified;
        };
        let directory = directory_form(specifier);
        let unique = competing_candidates(&joined, directory)
            .iter()
            .flat_map(|competing| inventory.folded(competing))
            .all(|path| path == candidate);
        if unique
            && self.on_disk(&joined, directory).as_deref() == Some(std::slice::from_ref(candidate))
        {
            ModuleTarget::File(candidate.clone())
        } else {
            ModuleTarget::Unverified
        }
    }

    /// `joined` を TypeScript が読み得る、解析ルートのファイル (候補の順)。
    fn on_disk(&self, joined: &str, directory: bool) -> Option<Vec<String>> {
        let key = (joined.to_owned(), directory);
        if let Some(found) = self.found.borrow().get(&key) {
            return found.clone();
        }
        let found = self.find(joined, directory);
        self.found.borrow_mut().insert(key, found.clone());
        found
    }

    fn find(&self, joined: &str, directory: bool) -> Option<Vec<String>> {
        if directory_may_redirect(&self.root, Path::new(joined), self.view()) {
            return None;
        }
        let mut files = Vec::new();
        for candidate in competing_candidates(joined, directory) {
            if self.regular_file(&candidate)? {
                files.push(candidate);
            }
        }
        Some(files)
    }

    /// `relative` (`dir` 相対) が通常のファイルか。リンクのとき、index の写しが書き出さなかった
    /// 要素に隠され得るとき、読めないときは None。
    fn regular_file(&self, relative: &str) -> Option<bool> {
        match std::fs::symlink_metadata(self.root.join(relative)) {
            Ok(metadata) if is_link(&metadata) => None,
            Ok(metadata) => Some(metadata.is_file()),
            Err(error) if absent(&error) => {
                (!self.view().hides(Path::new(relative))).then_some(false)
            }
            Err(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;
    use crate::language::LangId;

    /// `files` を書いた解析ルート。
    fn tree(files: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        for file in files {
            write(&root, file);
        }
        (directory, root)
    }

    fn write(root: &Path, file: &str) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "export {};\n").unwrap();
    }

    /// `importer` が `specifier` を読む import を、在庫のパス `inventory` と `root` で解く。
    fn resolve_in(
        root: &Path,
        settled: bool,
        inventory: &[&str],
        importer: &str,
        specifier: &str,
    ) -> ModuleTarget {
        let source = format!("import * as M from \"{specifier}\";\n");
        let tree = parser::parse_source(source.as_bytes(), LangId::Typescript).unwrap();
        let import = tree.root_node().named_child(0).unwrap();
        let node = import.child_by_field_name("source").unwrap();
        let index = PathIndex::new(inventory.iter().copied());
        ModuleFiles::new(root.to_path_buf(), Some(settled)).resolve(
            importer,
            node,
            source.as_bytes(),
            &index,
        )
    }

    fn resolve(root: &Path, inventory: &[&str], importer: &str, specifier: &str) -> ModuleTarget {
        resolve_in(root, true, inventory, importer, specifier)
    }

    fn file(path: &str) -> ModuleTarget {
        ModuleTarget::File(path.to_owned())
    }

    #[test]
    fn relative_targets_reject_directories_with_manifests() {
        let files = [
            "index.ts",
            "observer.ts",
            "proxy/index.ts",
            "proxy/observer.ts",
            "proxy/inner/observer.ts",
            "view/observer.ts",
        ];
        let (_directory, root) = tree(&files);
        let target = |importer: &str, specifier: &str| resolve(&root, &files, importer, specifier);
        // package.json が無ければ、在庫と解析ルートで一意な候補に決める。
        assert_eq!(target("observer.ts", "./proxy"), file("proxy/index.ts"));
        assert_eq!(target("proxy/observer.ts", "."), file("proxy/index.ts"));
        assert_eq!(target("view/observer.ts", ".."), file("index.ts"));
        // 相対でない指定子、静的に読めない指定子、解析ルートの外と、在庫に無いファイル。
        assert_eq!(target("observer.ts", "react"), ModuleTarget::NotRelative);
        assert_eq!(
            target("observer.ts", "./pro\\u0078y"),
            ModuleTarget::Unverified
        );
        assert_eq!(
            target("observer.ts", "../outside"),
            ModuleTarget::Unverified
        );
        assert_eq!(target("observer.ts", "./missing"), ModuleTarget::Unverified);

        // 読めるメタデータだけなら index の候補を変えない。入口・同一性・不確定な manifest は保留する。
        for (manifest, verified) in [
            ("{}", true),
            (
                r#"{"private":true,"description":"no entry","name":"project"}"#,
                true,
            ),
            (r#"{"name":"project","version":"1"}"#, false),
            (r#"{"exports":{}}"#, false),
            (r#"{"types":null}"#, false),
            (r#"{"unknown":true}"#, false),
            (r#"{"private":true,"private":false}"#, false),
            ("{", false),
        ] {
            std::fs::write(root.join("proxy/package.json"), manifest).unwrap();
            assert_eq!(
                target("observer.ts", "./proxy").file().is_some(),
                verified,
                "{manifest}"
            );
        }
        // 実際の入口を持つディレクトリは、解析ルート自身も含めて確定しない。
        std::fs::write(root.join("proxy/package.json"), r#"{"main":"./unseen.js"}"#).unwrap();
        std::fs::write(root.join("package.json"), r#"{"types":"./unseen.ts"}"#).unwrap();
        for (importer, specifier) in [
            ("observer.ts", "./proxy"),
            ("observer.ts", "./proxy/"),
            ("observer.ts", "./proxy/."),
            ("proxy/observer.ts", "."),
            ("proxy/observer.ts", "./"),
            ("proxy/inner/observer.ts", ".."),
            ("observer.ts", "."),
            ("observer.ts", "./proxy/.."),
            ("view/observer.ts", ".."),
        ] {
            assert_eq!(
                target(importer, specifier),
                ModuleTarget::Unverified,
                "{importer}: {specifier}"
            );
        }
        // ファイルを明示した指定子は、ディレクトリの入口を使わない。
        assert_eq!(
            target("observer.ts", "./proxy/index.js"),
            file("proxy/index.ts")
        );
        assert_eq!(
            target("proxy/inner/observer.ts", "../index"),
            file("proxy/index.ts")
        );
    }

    #[test]
    fn relative_targets_check_same_named_and_unscanned_candidates() {
        let (_directory, root) = tree(&["observer.ts", "proxy.ts", "proxy/index.ts"]);
        // 同名のファイルがあっても、package.json のあるディレクトリは入口で解かれ得る。
        std::fs::write(
            root.join("proxy/package.json"),
            "{ \"types\": \"../reader.ts\" }\n",
        )
        .unwrap();
        let inventory = ["observer.ts", "proxy.ts"];
        assert_eq!(
            resolve(&root, &inventory, "observer.ts", "./proxy"),
            ModuleTarget::Unverified
        );
        assert_eq!(
            resolve(&root, &inventory, "observer.ts", "./proxy.js"),
            file("proxy.ts")
        );
        std::fs::remove_file(root.join("proxy/package.json")).unwrap();
        // 在庫に無い同名の候補 (ignore したファイルなど) も、TypeScript からは見える。
        let index_only = ["observer.ts", "proxy/index.ts"];
        assert_eq!(
            resolve(&root, &index_only, "observer.ts", "./proxy"),
            ModuleTarget::Unverified
        );
        assert_eq!(
            resolve(&root, &inventory, "observer.ts", "./proxy"),
            ModuleTarget::Unverified
        );
        assert_eq!(
            resolve(&root, &index_only, "observer.ts", "./proxy/index"),
            file("proxy/index.ts")
        );
        // 同じ名前の宣言ファイルも、拡張子の補完で候補になる。
        write(&root, "proxy/index.d.ts");
        for specifier in ["./proxy/index.js", "./proxy/"] {
            assert_eq!(
                resolve(&root, &index_only, "observer.ts", specifier),
                ModuleTarget::Unverified,
                "{specifier}"
            );
        }
        write(&root, "model.ts");
        let model = ["observer.ts", "model.ts"];
        assert_eq!(
            resolve(&root, &model, "observer.ts", "./model"),
            file("model.ts")
        );
        write(&root, "model.d.ts");
        assert_eq!(
            resolve(&root, &model, "observer.ts", "./model"),
            ModuleTarget::Unverified
        );
    }

    #[test]
    fn relative_targets_count_full_names_case_and_settings() {
        let (_directory, root) = tree(&["observer.ts", "proxy.js", "reader.ts"]);
        // node10 は `./proxy.js` を `proxy.js.ts` としても読む。在庫とディスクのどちらにあっても競合する。
        let scripts = ["observer.ts", "proxy.js"];
        assert_eq!(
            resolve(&root, &scripts, "observer.ts", "./proxy.js"),
            file("proxy.js")
        );
        assert_eq!(
            resolve(
                &root,
                &["observer.ts", "proxy.js", "proxy.js.ts"],
                "observer.ts",
                "./proxy.js"
            ),
            ModuleTarget::Unverified
        );
        write(&root, "proxy.js.ts");
        assert_eq!(
            resolve(&root, &scripts, "observer.ts", "./proxy.js"),
            ModuleTarget::Unverified
        );
        // 大文字小文字だけが違う在庫のパスは、同じファイルに当たり得る。綴りの違う指定子は決めない。
        let readers = ["observer.ts", "reader.ts"];
        assert_eq!(
            resolve(&root, &readers, "observer.ts", "./reader"),
            file("reader.ts")
        );
        assert_eq!(
            resolve(&root, &readers, "observer.ts", "./READER"),
            ModuleTarget::Unverified
        );
        assert_eq!(
            resolve(
                &root,
                &["observer.ts", "reader.ts", "Reader.ts"],
                "observer.ts",
                "./reader"
            ),
            ModuleTarget::Unverified
        );
        // 設定の監査が成り立たなければ、相対の指定子を決めない。相対でない指定子はそのまま。
        assert_eq!(
            resolve_in(&root, false, &readers, "observer.ts", "./reader"),
            ModuleTarget::Unverified
        );
        assert_eq!(
            resolve_in(&root, false, &readers, "observer.ts", "react"),
            ModuleTarget::NotRelative
        );
        // 在庫の外の候補の名前は、大文字小文字と完全な名前を区別せずに照らす。任意の拡張子の宣言も含む。
        assert!(may_name("READER", false, "reader.ts"));
        assert!(may_name("proxy.js", false, "proxy.js.ts"));
        assert!(may_name("styles.css", false, "styles.d.css.ts"));
        assert!(may_name("proxy", true, "proxy/index.d.ts"));
        assert!(!may_name("proxy", true, "proxy.ts"));
        assert!(!may_name("other", false, "reader.ts"));
    }

    #[test]
    fn relative_resolution_settles_only_with_readable_settings() {
        let (_directory, root) = tree(&["observer.ts"]);
        // 直下の設定があれば、祖先の設定は読まない。
        for (options, settled) in [
            ("\"strict\": true", true),
            ("\"rootDirs\": [\"src\"], \"moduleSuffixes\": [\"\"]", true),
            ("\"rootDirs\": [\"src\", \"gen\"]", false),
            ("\"moduleSuffixes\": [\".native\", \"\"]", false),
        ] {
            std::fs::write(
                root.join("tsconfig.json"),
                format!("{{ \"compilerOptions\": {{ {options} }} }}\n"),
            )
            .unwrap();
            assert_eq!(relative_resolution_settled(&root), settled, "{options}");
        }
    }

    #[test]
    fn relative_resolution_checks_effective_package_and_project_options() {
        let (_directory, root) = tree(&["node_modules/configs/base.json"]);
        let config = root.join("tsconfig.json");
        let base = root.join("node_modules/configs/base.json");
        std::fs::write(root.join(".pnpmfile.cjs"), "module.exports = {};").unwrap();
        std::fs::write(root.join(".npmrc"), "pnpmfile=hooks.cjs").unwrap();
        std::fs::write(&config, r#"{"extends":"configs/base.json"}"#).unwrap();
        for (parent, settled) in [
            (r#"{"compilerOptions":{"strict":true}}"#, true),
            (
                r#"{"compilerOptions":{"moduleSuffixes":[".native",""]}}"#,
                false,
            ),
            (r#"{"compilerOptions":{"rootDirs":["a","b"]}}"#, false),
            (
                r#"{"compilerOptions":{"rootDirs":["a","b"]},"compilerOptions":{}}"#,
                false,
            ),
            (r#"{"extends":"./base.json"}"#, false),
            (r#"{"extends":"./missing.json"}"#, false),
            ("{", false),
        ] {
            std::fs::write(&base, parent).unwrap();
            assert_eq!(relative_resolution_settled(&root), settled, "{parent}");
        }
        std::fs::write(
            &base,
            r#"{"compilerOptions":{"rootDirs":["a","b"],"moduleSuffixes":[".native",""]}}"#,
        )
        .unwrap();
        std::fs::write(&config, r#"{"extends":"configs/base.json","compilerOptions":{"rootDirs":["src"],"moduleSuffixes":[""]}}"#).unwrap();
        assert!(relative_resolution_settled(&root));
        std::fs::write(
            root.join("project.json"),
            r#"{"extends":"configs/base.json"}"#,
        )
        .unwrap();
        std::fs::write(&config, r#"{"references":[{"path":"./project.json"}]}"#).unwrap();
        assert!(!relative_resolution_settled(&root));
    }

    #[cfg(unix)]
    #[test]
    fn relative_targets_do_not_resolve_through_links() {
        let (_directory, root) = tree(&["observer.ts", "real/index.ts"]);
        std::os::unix::fs::symlink(root.join("real"), root.join("proxy")).unwrap();
        std::os::unix::fs::symlink(root.join("real/index.ts"), root.join("alias.ts")).unwrap();
        for (inventory, specifier) in [
            (["observer.ts", "proxy/index.ts"], "./proxy"),
            (["observer.ts", "alias.ts"], "./alias"),
        ] {
            assert_eq!(
                resolve(&root, &inventory, "observer.ts", specifier),
                ModuleTarget::Unverified,
                "{specifier}"
            );
        }
    }
}
