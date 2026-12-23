//! Rust の名前の参照について、Cargo の package の到達性を保守的に証明する。
//!
//! ある package のソースは、Cargo の依存で使えるようにしない限り、別の package の宣言を名前で
//! 参照できない。manifest を読めない、ソースの取り込み、独自のビルド構成などがあれば証明しない。
//! impact の候補 (作業ツリー) と、API 差分で削除した宣言の参照 (変更前と変更後のツリー、
//! `commands/api_changes/removed_cargo.rs`) にだけ使い、refs と dead-code には使わない。

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use tree_sitter::Node;

use crate::engine::bounded_read::read_input_file;
use crate::engine::parser;
use crate::language::LangId;

struct Package {
    directory: PathBuf,
    name: String,
    manifest: toml::Value,
    dependencies: Vec<usize>,
    /// ワークスペースのメンバーに解決しない依存 (registry や git) の package 名。
    external_dependencies: Vec<String>,
    extern_prelude: bool,
    direct_crates: HashMap<String, Option<usize>>,
}

/// ワークスペースの package と、依存の種類を区別しない依存の辺。
pub(crate) struct CargoIndex {
    packages: Vec<Package>,
    rust_files: Vec<PathBuf>,
    doctest_sources: HashSet<PathBuf>,
    ordinary_layout: bool,
}

impl CargoIndex {
    /// 作業ツリーを走査する。package が `minimum_packages` 個に満たなければソースを読まずに諦める。
    /// staged の解析用に index を展開したディレクトリは symlink を書き出さず、gitlink を空の
    /// ディレクトリにするので、走査では package をまたぐ取り込みを確かめられない (Issue #375)。
    /// index の tree を読む呼び出し側 (`removed_cargo.rs`) は別の経路で走査する。
    pub(crate) fn scan_directory(root: &Path, minimum_packages: usize) -> Option<Self> {
        if crate::git_support::is_inside_index_snapshot(root) {
            return None;
        }
        Self::scan(
            &DirectoryTree(root),
            || walk_directory(root),
            minimum_packages,
        )
    }

    /// root の manifest を確かめてから `list` でツリーを列挙し、index を作る。
    ///
    /// The subset accepted here is intentionally smaller than Cargo's manifest
    /// language. Every unhandled form makes the proof unavailable.
    pub(crate) fn scan(
        tree: &dyn WorkspaceTree,
        list: impl FnOnce() -> Option<WorkspaceFiles>,
        minimum_packages: usize,
    ) -> Option<Self> {
        let index = Self::scan_workspace(tree, list, minimum_packages, Path::new(""))?;
        index.ordinary_layout.then_some(index)
    }

    /// 依存の到達性だけなら、解析範囲全体が 1 つのワークスペースに収まる場合も扱える。
    /// 外側のソースからの取り込みや別の manifest を見落とさないよう、列挙は --dir から行う。
    fn scan_for_impact(root: &Path) -> Option<Self> {
        if crate::git_support::is_inside_index_snapshot(root) {
            return None;
        }
        let tree = DirectoryTree(root);
        if root.join("Cargo.toml").try_exists().ok()? {
            return Self::scan_workspace(&tree, || walk_directory(root), 2, Path::new(""));
        }
        let mut files = walk_directory(root)?;
        let (ix, _) = files
            .manifests
            .iter()
            .enumerate()
            .min_by_key(|(_, path)| path.components().count())?;
        let manifest = files.manifests.swap_remove(ix);
        let workspace = manifest.parent()?;
        if files
            .manifests
            .iter()
            .chain(&files.rust_files)
            .any(|p| !p.starts_with(workspace))
        {
            return None;
        }
        Self::scan_workspace(&tree, || Some(files), 2, workspace)
    }

    fn scan_workspace(
        tree: &dyn WorkspaceTree,
        list: impl FnOnce() -> Option<WorkspaceFiles>,
        minimum_packages: usize,
        workspace: &Path,
    ) -> Option<Self> {
        let root_value = read_manifest(tree, &workspace.join("Cargo.toml"))?;
        let root_manifest = root_value.get("workspace")?.as_table()?.clone();
        if root_manifest.get("exclude").is_some() {
            return None;
        }
        let members = root_manifest.get("members")?.as_array()?;
        let mut member_directories = HashSet::new();
        for member in members {
            let member = member.as_str()?;
            if member.contains(['*', '?', '[', ']']) {
                return None;
            }
            member_directories.insert(tree.resolve(workspace, member)?);
        }

        let files = list()?;
        let sources: HashSet<&Path> = files.rust_files.iter().map(PathBuf::as_path).collect();
        let mut manifests = vec![(workspace.to_owned(), root_value)];
        for path in &files.manifests {
            manifests.push((path.parent()?.to_owned(), read_manifest(tree, path)?));
        }
        let manifest_directories: HashSet<&Path> = manifests
            .iter()
            .map(|(directory, _)| directory.as_path())
            .collect();
        if member_directories
            .iter()
            .any(|directory| !manifest_directories.contains(directory.as_path()))
        {
            return None;
        }

        let mut packages = Vec::new();
        for (directory, manifest) in manifests {
            if manifest.get("patch").is_some() || manifest.get("replace").is_some() {
                return None;
            }
            // std / core / alloc という名前の依存や library は、std から持ち込む名前を差し替えうる。
            if super::rust_std_origin::has_sysroot_dependency(&manifest, false)
                || manifest
                    .get("lib")
                    .and_then(|lib| lib.get("name"))
                    .and_then(toml::Value::as_str)
                    .is_some_and(is_sysroot)
            {
                return None;
            }
            if directory == workspace {
                if manifest.get("package").is_none() {
                    continue;
                }
            } else if !member_directories.contains(&directory)
                || manifest.get("workspace").is_some()
            {
                return None;
            }
            let package = manifest.get("package")?;
            if package.get("workspace").is_some()
                || custom_target_path(&manifest, &directory, &sources)
            {
                return None;
            }
            let name = package.get("name")?.as_str()?.to_owned();
            let edition = match package.get("edition") {
                Some(toml::Value::String(edition)) => Some(edition.as_str()),
                Some(toml::Value::Table(inherited))
                    if inherited.len() == 1
                        && inherited.get("workspace").and_then(toml::Value::as_bool)
                            == Some(true) =>
                {
                    root_manifest
                        .get("package")
                        .and_then(|package| package.get("edition"))
                        .and_then(toml::Value::as_str)
                }
                _ => None,
            };
            let extern_prelude = matches!(edition, Some("2018" | "2021" | "2024"));
            // Sysroot crates can be visible without an ordinary Cargo dependency.
            if is_sysroot(&name) {
                return None;
            }
            packages.push(Package {
                directory,
                name,
                manifest,
                dependencies: Vec::new(),
                external_dependencies: Vec::new(),
                extern_prelude,
                direct_crates: HashMap::new(),
            });
        }
        if packages.len() < minimum_packages {
            return None;
        }
        let mut by_name = HashMap::new();
        let mut by_directory = HashMap::new();
        for (ix, package) in packages.iter().enumerate() {
            if by_name.insert(package.name.clone(), ix).is_some()
                || by_directory.insert(package.directory.clone(), ix).is_some()
            {
                return None;
            }
        }
        // A normal `mod` chain can compile another member's source when that
        // member lives inside this package's tree (including build.rs, tests, and
        // examples), without a macro or #[path].
        for (ix, outer) in packages.iter().enumerate() {
            if packages.iter().enumerate().any(|(other_ix, inner)| {
                other_ix != ix && inner.directory.starts_with(&outer.directory)
            }) {
                return None;
            }
        }

        let workspace_dependencies = root_manifest
            .get("dependencies")
            .and_then(toml::Value::as_table)
            .map(|table| (workspace, table));
        for package in &mut packages {
            let dependencies = package_dependencies(
                tree,
                package,
                workspace_dependencies,
                &by_name,
                &by_directory,
            )?;
            let mut edges: Vec<usize> = dependencies.edges.into_iter().collect();
            edges.sort_unstable();
            let mut external: Vec<String> = dependencies.external.into_iter().collect();
            external.sort_unstable();
            package.dependencies = edges;
            package.external_dependencies = external;
            package.direct_crates = dependencies.direct_crates;
        }
        // A source file may be compiled by a different package through #[path],
        // include!, or a macro. A path-based owner is safe only when no Rust source
        // in the workspace can introduce such a cross-package compilation context.
        // 標準の式マクロと組み込みの derive・属性は取り込みをしないが、別のファイルから
        // 上書きされうるので、全ソースを見てから決める。
        let mut expansions = ExpansionFacts::default();
        let mut doctest_sources = HashSet::new();
        let mut rustfmt_sources = Vec::new();
        let mut has_path_modules = false;
        for path in &files.rust_files {
            let source = tree.read(path)?;
            let facts = expansions.add(&source)?;
            for sibling in facts.sibling_modules {
                // 同じディレクトリに実在する走査済みの .rs だけなら package をまたがない。
                if !sources.contains(path.parent()?.join(sibling).as_path()) {
                    return None;
                }
                has_path_modules = true;
            }
            if facts.uses_rustfmt {
                rustfmt_sources.push(path);
            }
            for literal in facts.doctests {
                // 作業ツリーと Git の tree はそれぞれ自身の規則で解決する。
                let target = tree.resolve(path.parent()?, literal)?;
                if !sources.contains(target.as_path()) {
                    return None;
                }
                doctest_sources.insert(target);
            }
        }
        if !expansions.allows()
            || rustfmt_sources
                .into_iter()
                .any(|path| doctest_sources.contains(path) || !rustfmt_is_tool(&packages, path))
        {
            return None;
        }
        Some(Self {
            packages,
            rust_files: files.rust_files,
            doctest_sources,
            ordinary_layout: workspace.as_os_str().is_empty() && !has_path_modules,
        })
    }

    pub(crate) fn owner(&self, path: &str) -> Option<usize> {
        let path = Path::new(path);
        if !path.extension()?.to_str()?.eq_ignore_ascii_case("rs")
            || self.doctest_sources.contains(path)
        {
            return None;
        }
        self.packages
            .iter()
            .enumerate()
            .filter(|(_, package)| path.starts_with(package.directory.join("src")))
            .max_by_key(|(_, package)| package.directory.components().count())
            .map(|(ix, _)| ix)
    }

    pub(crate) fn may_reach(&self, from: usize, target: usize) -> bool {
        let mut pending = vec![from];
        let mut seen = HashSet::new();
        while let Some(package) = pending.pop() {
            if package == target {
                return true;
            }
            if seen.insert(package) {
                pending.extend(self.packages[package].dependencies.iter().copied());
            }
        }
        false
    }

    /// `from` から依存でたどれる package (自身を含む、番号順)。
    pub(crate) fn reachable(&self, from: usize) -> Vec<usize> {
        let mut pending = vec![from];
        let mut seen = HashSet::new();
        while let Some(package) = pending.pop() {
            if seen.insert(package) {
                pending.extend(self.packages[package].dependencies.iter().copied());
            }
        }
        let mut reachable: Vec<usize> = seen.into_iter().collect();
        reachable.sort_unstable();
        reachable
    }

    pub(crate) fn name(&self, package: usize) -> &str {
        &self.packages[package].name
    }

    pub(crate) fn directory(&self, package: usize) -> &Path {
        &self.packages[package].directory
    }

    pub(crate) fn external_dependencies(&self, package: usize) -> &[String] {
        &self.packages[package].external_dependencies
    }

    /// ソースからこの package の library を指す名前 (`-` を `_` にした package 名と `[lib] name`)。
    pub(crate) fn crate_names(&self, package: usize) -> Vec<String> {
        let package = &self.packages[package];
        let mut names = vec![package.name.replace('-', "_")];
        if let Some(name) = package
            .manifest
            .get("lib")
            .and_then(|lib| lib.get("name"))
            .and_then(toml::Value::as_str)
        {
            names.push(name.replace('-', "_"));
        }
        names.sort_unstable();
        names.dedup();
        names
    }

    /// `directory` (root 相対) にある package。
    pub(crate) fn package_at(&self, directory: &Path) -> Option<usize> {
        self.packages
            .iter()
            .position(|package| package.directory == directory)
    }

    /// 名前が `name` と同じとみなせる package ([`same_package_name`])。
    pub(crate) fn packages_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = usize> + 'a {
        self.packages
            .iter()
            .enumerate()
            .filter(move |(_, package)| same_package_name(&package.name, name))
            .map(|(ix, _)| ix)
    }

    /// 走査した Rust ソース (root 相対)。
    pub(crate) fn rust_files(&self) -> &[PathBuf] {
        &self.rust_files
    }
}

/// crates.io と同じく、`-` と `_`・ASCII の大文字と小文字だけが違う package 名を同じとみなす。
pub(crate) fn same_package_name(left: &str, right: &str) -> bool {
    let fold = |byte: u8| {
        if byte == b'-' {
            b'_'
        } else {
            byte.to_ascii_lowercase()
        }
    };
    left.len() == right.len()
        && left
            .bytes()
            .zip(right.bytes())
            .all(|(left, right)| fold(left) == fold(right))
}

/// 証明に使うツリーの読み出し。作業ツリーと git の tree で同じ証明を使う。
pub(crate) trait WorkspaceTree {
    /// root 相対のファイルを読む。読めない・上限を超える・中身を確かめられないなら None。
    fn read(&self, path: &Path) -> Option<Vec<u8>>;
    /// `base` (root 相対のディレクトリ) から見た `relative` の root 相対のパス。root の外なら None。
    fn resolve(&self, base: &Path, relative: &str) -> Option<PathBuf>;
}

struct DirectoryTree<'a>(&'a Path);

impl WorkspaceTree for DirectoryTree<'_> {
    fn read(&self, path: &Path) -> Option<Vec<u8>> {
        read_input_file(&self.0.join(path))
    }

    fn resolve(&self, base: &Path, relative: &str) -> Option<PathBuf> {
        canonical_relative(self.0, base, relative)
    }
}

/// `base` (root 相対) から `relative` をたどった root 相対のパスを、ファイルシステムを見ずに
/// 求める。絶対パスと root より上へ出るパスは None。symlink を辿れないツリーで使う。
pub(crate) fn lexical_relative(base: &Path, relative: &str) -> Option<PathBuf> {
    let mut parts = Vec::new();
    for component in base.components().chain(Path::new(relative).components()) {
        match component {
            Component::Normal(name) => parts.push(name),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(parts.into_iter().collect())
}

/// 列挙したディレクトリ以外の要素。ディレクトリは呼び出し側が辿る。
pub(crate) enum TreeEntry {
    File,
    Symlink { to_directory: bool },
}

/// 証明に使うファイル (root 相対)。root の Cargo.toml は列挙の前に読むので含めない。
#[derive(Default)]
pub(crate) struct WorkspaceFiles {
    manifests: Vec<PathBuf>,
    rust_files: Vec<PathBuf>,
}

impl WorkspaceFiles {
    /// `path` の各要素の名前で、辿る (true)・飛ばす (false)・証明しない (None) を決める。
    pub(crate) fn admits(path: &Path) -> Option<bool> {
        for (depth, component) in path.components().enumerate() {
            let Component::Normal(name) = component else {
                return None;
            };
            // Nested directories with these names can be ordinary Rust modules.
            // At the root, vendor and node_modules may contain unindexed crates
            // that compile workspace source, so their presence prevents proof.
            if depth == 0 {
                match name.to_str() {
                    Some(".git" | "target") => return Some(false),
                    Some("vendor" | "node_modules") => return None,
                    _ => {}
                }
            }
            if name
                .to_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(".cargo"))
            {
                // rustflags can supply an extra --extern and break the manifest proof.
                return None;
            }
        }
        Some(true)
    }

    /// ディレクトリ以外の要素を 1 つ足す。証明を妨げる要素なら None。
    pub(crate) fn add(&mut self, path: &Path, entry: TreeEntry) -> Option<()> {
        if !Self::admits(path)? {
            return Some(());
        }
        match entry {
            TreeEntry::Symlink { to_directory } => {
                if to_directory
                    || path.extension().is_some_and(|ext| match ext.to_str() {
                        Some(ext) => {
                            !ext.is_ascii()
                                || ext.eq_ignore_ascii_case("rs")
                                || ext.eq_ignore_ascii_case("toml")
                        }
                        None => true,
                    })
                {
                    return None;
                }
            }
            TreeEntry::File => {
                if path
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| name.eq_ignore_ascii_case("Cargo.toml"))
                {
                    if path
                        .parent()
                        .is_some_and(|parent| !parent.as_os_str().is_empty())
                    {
                        self.manifests.push(path.to_owned());
                    }
                } else if let Some(extension) = path.extension() {
                    let extension = extension.to_str()?;
                    // Case-insensitive filesystems can fold non-ASCII characters
                    // (for example long s) into `.rs` during module resolution.
                    if !extension.is_ascii() {
                        return None;
                    }
                    if extension.eq_ignore_ascii_case("rs") {
                        self.rust_files.push(path.to_owned());
                    }
                }
            }
        }
        Some(())
    }
}

fn walk_directory(root: &Path) -> Option<WorkspaceFiles> {
    let mut files = WorkspaceFiles::default();
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).ok()? {
            let entry = entry.ok()?;
            let kind = entry.file_type().ok()?;
            let path = entry.path();
            let relative = path.strip_prefix(root).ok()?;
            if kind.is_symlink() {
                let to_directory = std::fs::metadata(&path).is_ok_and(|target| target.is_dir());
                files.add(relative, TreeEntry::Symlink { to_directory })?;
            } else if kind.is_dir() {
                if WorkspaceFiles::admits(relative)? {
                    pending.push(path);
                }
            } else if kind.is_file() {
                files.add(relative, TreeEntry::File)?;
            }
        }
    }
    Some(files)
}

fn read_manifest(tree: &dyn WorkspaceTree, path: &Path) -> Option<toml::Value> {
    toml::from_str(std::str::from_utf8(&tree.read(path)?).ok()?).ok()
}

/// One impact request owns one lazy index, shared by all reference workers.
pub(super) struct RustCargoReachability {
    root: PathBuf,
    enabled: bool,
    index: OnceLock<Option<CargoIndex>>,
}

impl RustCargoReachability {
    pub(super) fn new(root: &Path, enabled: bool) -> Self {
        Self {
            root: root.to_owned(),
            enabled,
            index: OnceLock::new(),
        }
    }

    pub(super) fn proves_unreachable(&self, reference: &str, changed: &str) -> bool {
        if !self.enabled {
            return false;
        }
        // package が 1 つなら別 package からの参照は無いので、ソースを読まずに諦める。
        let Some(index) = self
            .index
            .get_or_init(|| CargoIndex::scan_for_impact(&self.root))
        else {
            return false;
        };
        let (Some(reference_owner), Some(changed_owner)) =
            (index.owner(reference), index.owner(changed))
        else {
            return false;
        };
        reference_owner != changed_owner && !index.may_reach(reference_owner, changed_owner)
    }

    /// 外部クレートの名前を prelude から解決できる通常の crate root の package。
    pub(super) fn root_package(&self, reference: &str) -> Option<&Path> {
        if !self.enabled {
            return None;
        }
        let index = self
            .index
            .get_or_init(|| CargoIndex::scan_for_impact(&self.root))
            .as_ref()?;
        // モジュールの名前解決には従来どおり通常の配置を要求する。
        if !index.ordinary_layout {
            return None;
        }
        let owner = index.owner(reference)?;
        let package = &index.packages[owner];
        let src = package.directory.join("src");
        if !package.extern_prelude
            || ![src.join("main.rs"), src.join("lib.rs")].contains(&PathBuf::from(reference))
        {
            return None;
        }
        Some(&package.directory)
    }

    /// 通常の crate root から一意な path 依存の既定 library へ解決する。
    pub(super) fn direct_dependency_roots(
        &self,
        reference: &str,
        name: &str,
    ) -> Option<(&Path, &Path)> {
        let caller = self.root_package(reference)?;
        let index = self.index.get()?.as_ref()?;
        let package = &index.packages[index.owner(reference)?];
        let dependency = &index.packages[package.direct_crates.get(name).copied().flatten()?];
        if dependency.manifest.get("lib").is_some()
            || !self
                .root
                .join(&dependency.directory)
                .join("src/lib.rs")
                .is_file()
        {
            return None;
        }
        Some((caller, &dependency.directory))
    }
}

fn canonical_relative(root: &Path, base: &Path, relative: &str) -> Option<PathBuf> {
    let relative = Path::new(relative);
    if relative.is_absolute() {
        return None;
    }
    root.join(base)
        .join(relative)
        .canonicalize()
        .ok()?
        .strip_prefix(root.canonicalize().ok()?)
        .ok()
        .map(Path::to_owned)
}

/// target (`[lib]`・`[[bin]]` など) と build script の明示したパスのどれかが、package の中の走査した
/// Rust ソースを指すと確かめられないか。外を指すと、別の package のソースをこの package の依存で
/// コンパイルし、その依存の名前を見せうる (Issue #373: 中を指すだけの `path = "src/main.rs"` は許す)。
fn custom_target_path(manifest: &toml::Value, directory: &Path, sources: &HashSet<&Path>) -> bool {
    let inside = |path: &toml::Value| {
        path.as_str()
            .and_then(|path| package_source(directory, path))
            .is_some_and(|path| sources.contains(path.as_path()))
    };
    if manifest
        .get("package")
        .and_then(|package| package.get("build"))
        .is_some_and(|build| !build.is_bool() && !inside(build))
    {
        return true;
    }
    for key in ["lib", "bin", "example", "test", "bench"] {
        let Some(target) = manifest.get(key) else {
            continue;
        };
        let candidates: Vec<&toml::Value> = match target {
            toml::Value::Array(values) => values.iter().collect(),
            value => vec![value],
        };
        if candidates
            .iter()
            .filter_map(|target| target.get("path"))
            .any(|path| !inside(path))
        {
            return true;
        }
    }
    false
}

/// manifest のディレクトリ `directory` (root 相対) と、そこからの相対パス `raw` を字面だけで
/// つなぐ。`..`・ルート・prefix を含むなら None。走査しない場所 (root の `target` など) の symlink を
/// `..` で通ると、字面と実際に開くファイルが食い違う。
fn package_source(directory: &Path, raw: &str) -> Option<PathBuf> {
    let mut path = directory.to_owned();
    for component in Path::new(raw).components() {
        match component {
            Component::Normal(name) => path.push(name),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(path)
}

#[derive(Default)]
struct Dependencies {
    edges: HashSet<usize>,
    /// メンバーに解決しない依存の package 名。
    external: HashSet<String>,
    direct_crates: HashMap<String, Option<usize>>,
}

fn package_dependencies(
    tree: &dyn WorkspaceTree,
    package: &Package,
    workspace_dependencies: Option<(&Path, &toml::Table)>,
    by_name: &HashMap<String, usize>,
    by_directory: &HashMap<PathBuf, usize>,
) -> Option<Dependencies> {
    let mut dependencies = Dependencies::default();
    for key in [
        "dependencies",
        "dev-dependencies",
        "dev_dependencies",
        "build-dependencies",
        "build_dependencies",
    ] {
        if let Some(table) = package.manifest.get(key) {
            collect_dependencies(
                table,
                tree,
                &package.directory,
                workspace_dependencies,
                by_name,
                by_directory,
                &mut dependencies,
            )?;
        }
    }
    if let Some(targets) = package.manifest.get("target") {
        for target in targets.as_table()?.values() {
            for (key, table) in target.as_table()? {
                if !matches!(
                    key.as_str(),
                    "dependencies"
                        | "dev-dependencies"
                        | "dev_dependencies"
                        | "build-dependencies"
                        | "build_dependencies"
                ) {
                    return None;
                }
                collect_dependencies(
                    table,
                    tree,
                    &package.directory,
                    workspace_dependencies,
                    by_name,
                    by_directory,
                    &mut dependencies,
                )?;
            }
        }
    }
    Some(dependencies)
}

#[allow(clippy::too_many_arguments)]
fn collect_dependencies(
    table: &toml::Value,
    tree: &dyn WorkspaceTree,
    package_directory: &Path,
    workspace_dependencies: Option<(&Path, &toml::Table)>,
    by_name: &HashMap<String, usize>,
    by_directory: &HashMap<PathBuf, usize>,
    dependencies: &mut Dependencies,
) -> Option<()> {
    for (key, value) in table.as_table()? {
        let (value, base) = match value.get("workspace") {
            Some(toml::Value::Boolean(true)) => {
                if value.get("package").is_some() || value.get("path").is_some() {
                    return None;
                }
                let (workspace, dependencies) = workspace_dependencies?;
                (dependencies.get(key)?, workspace)
            }
            Some(_) => return None,
            None => (value, package_directory),
        };
        let (name, path) = match value {
            toml::Value::String(_) => (key.as_str(), None),
            toml::Value::Table(_) => {
                let name = match value.get("package") {
                    Some(value) => value.as_str()?,
                    None => key,
                };
                let path = match value.get("path") {
                    Some(value) => Some(value.as_str()?),
                    None => None,
                };
                (name, path)
            }
            _ => return None,
        };
        let mut direct = None;
        if let Some(path) = path {
            let directory = tree.resolve(base, path)?;
            let owner = *by_directory.get(&directory)?;
            dependencies.edges.insert(owner);
            direct = (by_name.get(name) == Some(&owner)).then_some(owner);
        }
        dependencies
            .direct_crates
            .entry(key.replace('-', "_"))
            .and_modify(|previous| {
                if *previous != direct {
                    *previous = None;
                }
            })
            .or_insert(direct);
        if let Some(&owner) = by_name.get(name) {
            dependencies.edges.insert(owner);
        } else if path.is_none() {
            dependencies.external.insert(name.to_owned());
        }
    }
    Some(())
}

fn is_sysroot(name: &str) -> bool {
    matches!(name, "std" | "core" | "alloc")
}

fn unraw(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

/// extern prelude に rustfmt という library が無いか。外部依存の lib 名は package 名と
/// 異なることがあり、manifest を読めない場合は決めない。
fn rustfmt_is_tool(packages: &[Package], path: &Path) -> bool {
    let Some(owner) = packages
        .iter()
        .find(|p| path.starts_with(p.directory.join("src")))
    else {
        return false;
    };
    let named_rustfmt = |p: &Package| {
        p.manifest
            .get("lib")
            .and_then(|lib| lib.get("name"))
            .and_then(toml::Value::as_str)
            .unwrap_or(&p.name)
            == "rustfmt"
    };
    !named_rustfmt(owner)
        && owner.direct_crates.iter().all(|(name, target)| {
            name != "rustfmt" && target.is_some_and(|index| !named_rustfmt(&packages[index]))
        })
}

#[derive(Default)]
struct SourceFacts<'a> {
    doctests: Vec<&'a str>,
    sibling_modules: Vec<&'a str>,
    uses_rustfmt: bool,
}

/// 外部モジュールの単純なファイル名だけを受け付ける。エスケープやディレクトリは解釈しない。
fn sibling_module_path<'a>(item: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    let attribute = item.named_child(0)?;
    if attribute.named_child(0)?.utf8_text(source).ok()? != "path" {
        return None;
    }
    let value = attribute.child_by_field_name("value")?;
    let literal = value
        .utf8_text(source)
        .ok()?
        .strip_prefix('"')?
        .strip_suffix('"')?;
    let stem = literal.strip_suffix(".rs")?;
    (!stem.is_empty()
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
    .then_some(literal)
}

/// ワークスペースの Rust ソースの、展開と標準の名前の上書きに関わる要約。標準の式マクロと組み込みの
/// derive・属性はソースを取り込まないが、別のファイルの定義や import で上書きされうるので、全ソースを
/// 集めてから `allows` で決める (Issue #117)。
#[derive(Default)]
struct ExpansionFacts {
    /// 修飾なしで呼んだ標準の式マクロと、上書きされうる組み込みの属性・derive の名前。
    standard_names: HashSet<String>,
    /// `macro_rules!` の定義名と、std / core / alloc 以外から `use` で持ち込む名前 (別名を含む)。
    shadowing_names: HashSet<String>,
    /// std / core / alloc から `use` で持ち込む名前。
    sysroot_imported_names: HashSet<String>,
    /// 標準クレート、または crate / self / super だけのパス以外からの glob がある。
    unproven_glob: bool,
    /// std / core / alloc を起点にした glob がある。
    sysroot_glob: bool,
    /// std / core / alloc という名前を、別名・モジュール・`extern crate` で別のものにしている。
    rebinds_sysroot: bool,
    /// ホストターゲットをこのソースだけで解析できるかを調べるときに使う。
    has_external_module: bool,
}

impl ExpansionFacts {
    /// ソース 1 つを足す。ソースの取り込み・標準でないマクロや属性・依存の外の crate・解析失敗が
    /// あれば None。
    fn add<'a>(&mut self, source: &'a [u8]) -> Option<SourceFacts<'a>> {
        // LFS のポインタからは実際のソースの取り込みやマクロを確かめられない。
        if source.starts_with(b"version https://git-lfs.github.com/spec/v1") {
            return None;
        }
        let tree = parser::parse_source(source, LangId::Rust).ok()?;
        let root = tree.root_node();
        if root.has_error() {
            return None;
        }
        let mut facts = SourceFacts::default();
        if crate::engine::rust_dynamic_source::any_rust_text_include(root, source, |literal| {
            if let Some(path) = literal {
                facts.doctests.push(path);
                false
            } else {
                true
            }
        }) {
            return None;
        }
        // macro_rules! の本体は呼び出されない限り展開されず、標準でないマクロの呼び出しは許さない
        // ので、本体では取り込みの構文だけを見る。
        let mut pending = vec![(root, false, "")];
        // スタックで兄弟を後ろから読むので、直後の mod を覚えておく。
        let mut next_is_module = false;
        while let Some((node, in_definition, parent_kind)) = pending.pop() {
            if parent_kind == "source_file"
                && !matches!(node.kind(), "line_comment" | "block_comment")
            {
                let before_module = next_is_module;
                next_is_module =
                    node.kind() == "mod_item" && node.child_by_field_name("body").is_none();
                if before_module
                    && node.kind() == "attribute_item"
                    && let Some(path) = sibling_module_path(node, source)
                {
                    facts.sibling_modules.push(path);
                    continue;
                }
            }
            if crate::engine::rust_dynamic_source::node_includes_external_source(node, source) {
                return None;
            }
            let mut children_in_definition = in_definition;
            match node.kind() {
                "macro_invocation" => {
                    self.standard_names
                        .insert(standard_macro_name(node, source)?.to_owned());
                }
                "token_tree" if !in_definition => {
                    for name in nested_macro_names(node, source)? {
                        self.standard_names.insert(name.to_owned());
                    }
                }
                "attribute_item" | "inner_attribute_item" => {
                    let names = builtin_attribute(node, source, parent_kind)?;
                    facts.uses_rustfmt |= names.iter().any(|name| name == "rustfmt");
                    self.standard_names.extend(names);
                }
                "macro_definition" => {
                    let name = node.child_by_field_name("name")?.utf8_text(source).ok()?;
                    self.shadowing_names.insert(unraw(name).to_owned());
                    children_in_definition = true;
                }
                "use_declaration" => self.add_use(node, source)?,
                "extern_crate_declaration" => self.add_extern_crate(node, source)?,
                "mod_item" => {
                    self.has_external_module |= node.child_by_field_name("body").is_none();
                    let name = node.child_by_field_name("name")?.utf8_text(source).ok()?;
                    self.rebinds_sysroot |= is_sysroot(unraw(name));
                    if unraw(name) == "rustfmt" {
                        self.shadowing_names.insert("rustfmt".to_owned());
                    }
                }
                _ => {}
            }
            let mut cursor = node.walk();
            pending.extend(
                node.named_children(&mut cursor)
                    .map(|child| (child, children_in_definition, node.kind())),
            );
        }
        Some(facts)
    }

    fn add_use(&mut self, node: Node<'_>, source: &[u8]) -> Option<()> {
        let mut pending = vec![(node.child_by_field_name("argument")?, Vec::new())];
        while let Some((node, prefix)) = pending.pop() {
            let mut path: Vec<String> = prefix;
            match node.kind() {
                "use_list" => {
                    let mut cursor = node.walk();
                    pending.extend(
                        node.named_children(&mut cursor)
                            .map(|item| (item, path.clone())),
                    );
                }
                "scoped_use_list" => {
                    if let Some(scope) = node.child_by_field_name("path") {
                        path.extend(use_path(scope, source)?);
                    }
                    pending.push((node.child_by_field_name("list")?, path));
                }
                "use_wildcard" => {
                    if let Some(scope) = node.named_child(0) {
                        path.extend(use_path(scope, source)?);
                    }
                    self.add_glob(&path);
                }
                "use_as_clause" => {
                    path.extend(use_path(node.child_by_field_name("path")?, source)?);
                    let alias = node.child_by_field_name("alias")?.utf8_text(source).ok()?;
                    self.add_import(&path, unraw(alias));
                }
                _ => {
                    path.extend(use_path(node, source)?);
                    // `use a::{self}` は a を持ち込む。
                    let name = path
                        .iter()
                        .rev()
                        .find(|segment| *segment != "self")?
                        .clone();
                    self.add_import(&path, &name);
                }
            }
        }
        Some(())
    }

    fn add_import(&mut self, path: &[String], name: &str) {
        let root = path.first().map(String::as_str);
        // `use std;` のように std をそのまま持ち込むのは差し替えではない。
        if is_sysroot(name) && !(path.len() == 1 && root == Some(name)) {
            self.rebinds_sysroot = true;
        }
        match root {
            Some(root) if is_sysroot(root) => {
                self.sysroot_imported_names.insert(name.to_owned());
            }
            _ => {
                self.shadowing_names.insert(name.to_owned());
            }
        }
    }

    fn add_glob(&mut self, path: &[String]) {
        match path.first().map(String::as_str) {
            Some(root) if is_sysroot(root) => self.sysroot_glob = true,
            Some("crate" | "self" | "super")
                if path
                    .iter()
                    .all(|segment| matches!(segment.as_str(), "crate" | "self" | "super")) => {}
            // 名前付きの区間は、外部クレートの別名を何段でも経由しうる。独自の名前解決はせず保留する。
            _ => self.unproven_glob = true,
        }
    }

    fn add_extern_crate(&mut self, node: Node<'_>, source: &[u8]) -> Option<()> {
        let name = unraw(node.child_by_field_name("name")?.utf8_text(source).ok()?);
        // build script が足した探索パスから、依存に書いていない crate をつなぎうる。
        // proc_macro / test も、同名の Cargo 依存が別のクレートを指している可能性がある。
        if !is_sysroot(name) && name != "self" {
            return None;
        }
        if let Some(alias) = node.child_by_field_name("alias") {
            let alias = unraw(alias.utf8_text(source).ok()?);
            self.rebinds_sysroot |= is_sysroot(alias) && alias != name;
            if alias == "rustfmt" {
                self.shadowing_names.insert(alias.to_owned());
            }
        }
        Some(())
    }

    /// 使った標準の名前を、どのファイルからも上書きできないか。
    fn allows(&self) -> bool {
        if self.standard_names.is_empty() {
            return true;
        }
        // 未証明の glob は、別名の連鎖を通して同名のマクロを持ち込みうる。
        if self.unproven_glob || (self.rebinds_sysroot && self.sysroot_glob) {
            return false;
        }
        self.standard_names.iter().all(|name| {
            !self.shadowing_names.contains(name)
                && !(self.rebinds_sysroot && self.sysroot_imported_names.contains(name))
        })
    }
}

/// ビルド時に実行するターゲットが、他のモジュールや未確認のマクロからコードを取り込まないか。
pub(super) fn standalone_host_source(source: &[u8]) -> bool {
    let mut facts = ExpansionFacts::default();
    facts
        .add(source)
        .is_some_and(|input| input.doctests.is_empty() && !input.uses_rustfmt)
        && !facts.has_external_module
        && facts.allows()
}

/// use の木のパスの区切り (`crate` / `self` / `super` を含む)。`::a` は a から始める。
fn use_path(node: Node<'_>, source: &[u8]) -> Option<Vec<String>> {
    let mut reversed = Vec::new();
    let mut current = Some(node);
    while let Some(part) = current {
        match part.kind() {
            "identifier" | "crate" | "self" | "super" => {
                reversed.push(unraw(part.utf8_text(source).ok()?).to_owned());
                current = None;
            }
            "scoped_identifier" => {
                let name = part.child_by_field_name("name")?.utf8_text(source).ok()?;
                reversed.push(unraw(name).to_owned());
                current = part.child_by_field_name("path");
            }
            _ => return None,
        }
    }
    reversed.reverse();
    Some(reversed)
}

/// 証明を妨げないマクロ呼び出しの名前。修飾なしの標準の式マクロだけを認める。`std::println!`
/// のような修飾は、std の束縛まで確かめられないので認めない。
fn standard_macro_name<'a>(node: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    let name = node.child_by_field_name("macro")?;
    if name.kind() != "identifier" {
        return None;
    }
    let name = unraw(name.utf8_text(source).ok()?);
    super::rust_path_owner::is_allowed_expression_macro(name).then_some(name)
}

/// token tree の中の入れ子の呼び出し (`name!(..)`) の名前。標準の式マクロ以外、または
/// import・extern・マクロ定義・属性があれば None。引数内の Rust 構文は AST の item として解析されない。
fn nested_macro_names<'a>(tokens: Node<'_>, source: &'a [u8]) -> Option<Vec<&'a str>> {
    let mut cursor = tokens.walk();
    let children: Vec<Node<'_>> = tokens
        .children(&mut cursor)
        .filter(|child| !matches!(child.kind(), "line_comment" | "block_comment"))
        .collect();
    let mut names = Vec::new();
    for (ix, child) in children.iter().enumerate() {
        // `use` は非 named token、`extern` は identifier になるため、実トークンの文字列で見る。
        if matches!(
            child.utf8_text(source).ok()?,
            "use" | "extern" | "macro" | "macro_rules" | "macro_rules!" | "#"
        ) {
            return None;
        }
        if child.kind() != "!"
            || ix == 0
            || children
                .get(ix + 1)
                .is_none_or(|next| next.kind() != "token_tree")
        {
            continue;
        }
        let previous = children[ix - 1];
        match previous.kind() {
            "identifier" => {}
            "metavariable" => return None,
            // `(!(..))` のような否定は呼び出しではない。
            _ => continue,
        }
        if ix >= 2 && children[ix - 2].kind() == "::" {
            return None;
        }
        let name = unraw(previous.utf8_text(source).ok()?);
        if !super::rust_path_owner::is_allowed_expression_macro(name) {
            return None;
        }
        names.push(name);
    }
    Some(names)
}

/// 組み込みの属性と標準の derive なら、上書きされうる名前を返す。属性マクロ・独自の derive・
/// `macro_export`・`macro_use` などは None。
fn builtin_attribute(node: Node<'_>, source: &[u8], parent_kind: &str) -> Option<Vec<String>> {
    if let Some(names) = super::rust_std_origin::safe_attribute(node, source) {
        return Some(names);
    }
    let attribute = node.named_child(0)?;
    let name = attribute.named_child(0)?;
    if name.kind() == "scoped_identifier"
        && attribute.named_child_count() == 1
        && name.child_by_field_name("path")?.utf8_text(source).ok()? == "rustfmt"
        && name.child_by_field_name("name")?.utf8_text(source).ok()? == "skip"
    {
        return Some(vec!["rustfmt".to_owned()]);
    }
    if name.kind() != "identifier" {
        return None;
    }
    let name = name.utf8_text(source).ok()?;
    let variant_default = name == "default"
        && attribute.named_child_count() == 1
        && parent_kind == "enum_variant_list";
    (variant_default || matches!(name, "ignore" | "should_panic" | "target_feature"))
        .then(|| vec![name.to_owned()])
}

/// ファイルのマクロ呼び出しが、修飾なしの標準の式マクロ (引数の中の入れ子を含む) だけか。
/// 標準の式マクロは item を作らないので、同じファイルの名前の束縛を変えない。`macro_rules!` の
/// 定義があるファイルは対象にしない。
pub(crate) fn invokes_only_standard_macros(root: Node<'_>, source: &[u8]) -> bool {
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        let standard = match node.kind() {
            "macro_definition" => false,
            "macro_invocation" => standard_macro_name(node, source).is_some(),
            "token_tree" => nested_macro_names(node, source).is_some(),
            _ => true,
        };
        if !standard {
            return false;
        }
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor));
    }
    true
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    use super::{
        CargoIndex, ExpansionFacts, RustCargoReachability, TreeEntry, WorkspaceFiles,
        WorkspaceTree, invokes_only_standard_macros, lexical_relative,
    };

    /// a・b・c の 3 つの package のワークスペース。b と c は manifest の末尾に追記できる。
    fn workspace(
        workspace_extra: &str,
        b_manifest_extra: &str,
        c_manifest_extra: &str,
        b_source: &str,
    ) -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        for package in ["a", "b", "c"] {
            std::fs::create_dir_all(root.join(package).join("src")).unwrap();
        }
        std::fs::write(
            root.join("Cargo.toml"),
            format!("[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n{workspace_extra}"),
        )
        .unwrap();
        for (package, extra) in [("a", ""), ("b", b_manifest_extra), ("c", c_manifest_extra)] {
            std::fs::write(
                root.join(package).join("Cargo.toml"),
                format!(
                    "[package]\nname = \"sample-{package}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{extra}"
                ),
            )
            .unwrap();
            std::fs::write(
                root.join(package).join("src/lib.rs"),
                if package == "b" {
                    b_source
                } else {
                    "pub struct Result;\n"
                },
            )
            .unwrap();
        }
        directory
    }

    fn proves_unreachable(
        workspace_extra: &str,
        b_manifest_extra: &str,
        c_manifest_extra: &str,
        b_source: &str,
        enabled: bool,
    ) -> bool {
        let directory = workspace(
            workspace_extra,
            b_manifest_extra,
            c_manifest_extra,
            b_source,
        );
        RustCargoReachability::new(directory.path(), enabled)
            .proves_unreachable("b/src/lib.rs", "a/src/lib.rs")
    }

    #[test]
    fn cargo_nested_workspace_resolves_inherited_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let ws = root.join("project/ws");
        for name in ["a", "b", "c"] {
            let package = ws.join(name);
            std::fs::create_dir_all(package.join("src")).unwrap();
            let inherited = if name == "b" {
                "[dependencies]\nshared.workspace=true\n"
            } else {
                ""
            };
            std::fs::write(
                package.join("Cargo.toml"),
                format!("[package]\nname='{name}'\nversion='0.1.0'\n{inherited}"),
            )
            .unwrap();
            std::fs::write(package.join("src/lib.rs"), "").unwrap();
        }
        std::fs::write(
            ws.join("Cargo.toml"),
            "[workspace]\nmembers=['a','b','c']\n[workspace.dependencies]\nshared={package='a',path='a'}\n",
        )
        .unwrap();
        let cargo = RustCargoReachability::new(root, true);
        let reader = "project/ws/b/src/lib.rs";
        assert!(!cargo.proves_unreachable(reader, "project/ws/a/src/lib.rs"));
        assert!(cargo.proves_unreachable(reader, "project/ws/c/src/lib.rs"));

        // ワークスペースの外で両方のソースを取り込む可能性が残る。
        std::fs::write(
            root.join("other.rs"),
            "include!(\"project/ws/b/src/lib.rs\");",
        )
        .unwrap();
        assert!(
            !RustCargoReachability::new(root, true)
                .proves_unreachable(reader, "project/ws/c/src/lib.rs")
        );
    }

    #[test]
    fn sibling_modules_require_scanned_sources() {
        let dir = workspace("", "", "", "#[path = \"local.rs\"] mod local;\n");
        let root = dir.path();
        let independent = || {
            RustCargoReachability::new(root, true)
                .proves_unreachable("b/src/lib.rs", "a/src/lib.rs")
        };
        assert!(!independent());
        let sibling = root.join("b/src/local.rs");
        std::fs::write(&sibling, "").unwrap();
        assert!(independent());
        assert!(CargoIndex::scan_directory(root, 2).is_none());
        std::fs::write(&sibling, "#[path = \"../../a/src/lib.rs\"] mod shared;\n").unwrap();
        assert!(!independent());
    }

    #[test]
    fn direct_path_dependency_requires_one_crate_binding() {
        for (dependencies, expected) in [
            (
                "[dependencies]\nshared-name = { package = 'sample-a', path = '../a' }\n",
                true,
            ),
            (
                "[dependencies]\nshared-name = { package = 'sample-a', path = '../a' }\n[dev-dependencies]\nshared-name = { package = 'sample-a', path = '../a' }\n",
                true,
            ),
            ("[dependencies]\nshared-name = '1'\n", false),
            (
                "[target.'cfg(unix)'.dependencies]\nshared-name = { package = 'sample-a', path = '../a' }\n[target.'cfg(windows)'.dependencies]\nshared-name = { package = 'sample-c', path = '../c' }\n",
                false,
            ),
            (
                "[dependencies]\nshared-name = { package = 'sample-a', path = '../a' }\n[build-dependencies]\nshared_name = { package = 'sample-c', path = '../c' }\n",
                false,
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            std::fs::write(
                root.join("Cargo.toml"),
                "[workspace]\nmembers = ['a', 'b', 'c']\n[workspace.package]\nedition = '2024'\n",
            )
            .unwrap();
            for package in ["a", "b", "c"] {
                std::fs::create_dir_all(root.join(package).join("src")).unwrap();
                std::fs::write(root.join(package).join("Cargo.toml"), format!("[package]\nname = 'sample-{package}'\nversion = '0.1.0'\nedition.workspace = true\n{}", if package == "b" { dependencies } else { "" })).unwrap();
                std::fs::write(root.join(package).join("src/lib.rs"), "pub struct Item;\n")
                    .unwrap();
            }
            let cargo = RustCargoReachability::new(root, true);
            assert_eq!(
                cargo.direct_dependency_roots("b/src/lib.rs", "shared_name"),
                expected.then_some((Path::new("b"), Path::new("a"))),
                "{dependencies}"
            );
            assert!(
                cargo
                    .direct_dependency_roots("b/src/nested.rs", "shared_name")
                    .is_none()
            );
            assert!(
                RustCargoReachability::new(root, false)
                    .direct_dependency_roots("b/src/lib.rs", "shared_name")
                    .is_none()
            );
        }
    }

    #[test]
    fn cargo_reachability_distinguishes_inert_attributes_from_macro_bindings() {
        let tool = "#[rustfmt::skip]\nconst TABLE: &[u8] = &[0, 1];\n";
        for source in [
            "#[derive(Default)]\nenum Weight { #[default] First, Second }\n",
            "#[cfg(target_arch = \"x86_64\")]\n#[target_feature(enable = \"avx2\")]\nunsafe fn run() {}\n",
            tool,
        ] {
            assert!(
                proves_unreachable("", "", "[dependencies]\nother = '1'\n", source, true),
                "{source}"
            );
            assert!(
                !proves_unreachable(
                    "",
                    "[dependencies]\nsample-a = { path = '../a' }\n",
                    "",
                    source,
                    true
                ),
                "{source}"
            );
        }
        for (manifest, source) in [
            ("", "#[default]\nfn run() {}\n"),
            ("", "#[custom::skip]\nconst TABLE: u8 = 1;\n"),
            (
                "",
                "mod rustfmt { pub use macros::skip; }\n#[rustfmt::skip]\nconst TABLE: u8 = 1;\n",
            ),
            (
                "",
                "extern crate self as rustfmt;\n#[rustfmt::skip]\nconst TABLE: u8 = 1;\n",
            ),
            ("[lib]\nname = 'rustfmt'\n", tool),
            (
                "[dependencies]\nrustfmt = { package = 'custom', version = '1' }\n",
                tool,
            ),
            ("[dependencies]\ncustom = '1'\n", tool),
            (
                "[dependencies]\ncustom = '1'\n",
                "use custom as rustfmt;\n#[rustfmt::skip]\nconst TABLE: u8 = 1;\n",
            ),
        ] {
            assert!(
                !proves_unreachable("", manifest, "", source, true),
                "{manifest} {source}"
            );
        }
    }

    #[test]
    fn unrelated_package_is_excluded_but_all_dependency_kinds_remain() {
        let ordinary = "pub fn unrelated() {}\n";
        assert!(proves_unreachable("", "", "", ordinary, true));
        // 標準のマクロと組み込みの derive・属性はソースを取り込まない (Issue #117)。
        for source in [
            "pub fn unrelated() {\n    println!(\"{:?}\", vec![1]);\n}\n",
            "pub fn unrelated() {\n    let _ = vec![{ let value = 1; assert_eq!(value, 1); value }];\n}\n",
            "#[derive(Debug, Clone)]\npub struct Unrelated;\n",
            "use std::fmt::Debug;\n#[derive(Debug)]\npub struct Unrelated;\n",
            "pub fn unrelated() {}\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn works() {\n        assert_eq!(1, 1);\n        unrelated();\n    }\n}\n",
        ] {
            assert!(proves_unreachable("", "", "", source, true), "{source}");
        }
        for dependency in [
            "[dependencies]\nsample-a = { path = \"../a\" }\n",
            "[dependencies]\nrenamed = { package = \"sample-a\", path = \"../a\" }\n",
            "[dev-dependencies]\nsample-a = { path = \"../a\" }\n",
            "[dev_dependencies]\nsample-a = { path = \"../a\" }\n",
            "[build-dependencies]\nsample-a = { path = \"../a\" }\n",
            "[build_dependencies]\nsample-a = { path = \"../a\" }\n",
            "[target.'cfg(unix)'.dependencies]\nsample-a = { path = \"../a\" }\n",
            "[dependencies]\nsample-a = { path = \"../a\", optional = true }\n",
            "[dependencies]\nsample-a.workspace = true\n",
            "[dependencies]\nsample-c = { path = \"../c\" }\n",
        ] {
            let workspace = if dependency.contains("workspace = true") {
                "[workspace.dependencies]\nsample-a = { path = \"a\" }\n"
            } else {
                ""
            };
            let c = if dependency.contains("sample-c") {
                "[dependencies]\nsample-a = { path = \"../a\" }\n"
            } else {
                ""
            };
            assert!(
                !proves_unreachable(workspace, dependency, c, ordinary, true),
                "{dependency}"
            );
        }
    }

    #[test]
    fn standard_macro_arguments_require_visible_bindings_and_attributes() {
        for (source, expected) in [
            ("pub fn unrelated() { println!(\"use extern #\"); }", true),
            (
                "pub fn unrelated(r#use: u8) { println!(\"{}\", r#use); }",
                true,
            ),
            (
                "pub fn unrelated() { let _ = vec![{ let value = 1; assert_eq!(value, 1); value }]; }",
                true,
            ),
            (
                "pub fn unrelated() { let _ = vec![{ use custom::println; println!(); 1 }]; }",
                false,
            ),
            (
                "pub fn unrelated() { let _ = vec![{ #[custom::attribute] fn generated() {} 1 }]; }",
                false,
            ),
            (
                "pub fn unrelated() { let _ = vec![{ #[derive(custom::Derive)] struct Generated; 1 }]; }",
                false,
            ),
            (
                "pub fn unrelated() { let _ = vec![{ extern crate proc_macro as custom; 1 }]; }",
                false,
            ),
            (
                "pub fn unrelated() { let _ = vec![{ macro_rules! println { () => {}; } println!(); 1 }]; }",
                false,
            ),
        ] {
            let bytes = source.as_bytes();
            let tree =
                crate::engine::parser::parse_source(bytes, crate::language::LangId::Rust).unwrap();
            assert!(!tree.root_node().has_error(), "{source}");
            assert_eq!(
                invokes_only_standard_macros(tree.root_node(), bytes),
                expected,
                "{source}"
            );
            let mut facts = ExpansionFacts::default();
            assert_eq!(
                facts.add(bytes).is_some() && facts.allows(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn extern_crate_names_do_not_prove_sysroot_identity() {
        for name in ["proc_macro", "test"] {
            let manifest =
                format!("[dependencies]\n{name} = {{ package = \"custom\", version = \"1\" }}\n");
            let source =
                format!("extern crate {name};\npub fn unrelated() {{ println!(\"x\"); }}\n");
            assert!(
                !proves_unreachable("", &manifest, "", &source, true),
                "{source}"
            );
        }
    }

    #[test]
    fn sysroot_include_aliases_keep_source_inclusion_barrier() {
        for source in [
            "use std::include as println;\nprintln!(\"../../a/src/lib.rs\");\npub fn unrelated() {}\n",
            "use core::{include as println};\nprintln!(\"../../a/src/lib.rs\");\npub fn unrelated() {}\n",
            "pub use std::r#include as r#println;\nr#println!(\"../../a/src/lib.rs\");\npub fn unrelated() {}\n",
        ] {
            assert!(!proves_unreachable("", "", "", source, true), "{source}");
        }
        assert!(proves_unreachable(
            "",
            "",
            "",
            "use std::{println, fmt::Debug};\n#[derive(Debug)] pub struct Marker;\npub fn unrelated() { println!(\"x\"); }\n",
            true,
        ));
    }

    #[test]
    fn legacy_dependency_tables_cannot_replace_sysroot_macros() {
        let source =
            "#[cfg(test)] use std::println;\n#[cfg(test)] println!();\npub fn unrelated() {}\n";
        for table in [
            "dev-dependencies",
            "dev_dependencies",
            "build-dependencies",
            "build_dependencies",
        ] {
            for prefix in ["", "target.'cfg(unix)'."] {
                let replacement = format!(
                    "[{prefix}{table}]\nstd = {{ package = \"custom\", version = \"1\" }}\n"
                );
                assert!(
                    !proves_unreachable("", &replacement, "", source, true),
                    "{replacement}"
                );
                let ordinary = format!("[{prefix}{table}]\ncustom = \"1\"\n");
                assert!(
                    proves_unreachable("", &ordinary, "", source, true),
                    "{ordinary}"
                );
            }
        }
    }

    #[test]
    fn uncertain_manifest_or_source_keeps_existing_impact() {
        let ordinary = "pub fn unrelated() {}\n";
        assert!(!proves_unreachable("", "", "", ordinary, false));
        assert!(!proves_unreachable(
            "[patch.crates-io]\nother = { path = \"c\" }\n",
            "",
            "",
            ordinary,
            true
        ));
        assert!(!proves_unreachable(
            "",
            "[dependencies]\nexternal = { path = \"../../outside\" }\n",
            "",
            ordinary,
            true
        ));
        assert!(!proves_unreachable(
            "",
            "",
            "",
            "include!(\"shared.rs\");\n",
            true
        ));
        assert!(!proves_unreachable(
            "",
            "",
            "",
            "#[path = \"shared.rs\"] mod shared;\n",
            true
        ));
        for source in [
            "version https://git-lfs.github.com/spec/v1\noid sha256:0\nsize 12\n",
            "version https://git-lfs.github.com/spec/v1\r\noid sha256:0\r\nsize 12\r\n",
        ] {
            assert!(!proves_unreachable("", "", "", source, true));
        }
        // An imported derive can shadow a built-in name such as Clone.
        assert!(!proves_unreachable(
            "",
            "[dependencies]\ncustom = \"1\"\n",
            "",
            "use custom::Clone;\n#[derive(Clone)] pub struct Value;\n",
            true
        ));
        // 上書きされうる標準の名前、標準でない展開、依存の外の crate。
        for source in [
            "macro_rules! println {\n    () => {};\n}\npub fn unrelated() {\n    println!();\n}\n",
            "use custom::*;\npub fn unrelated() {\n    println!(\"x\");\n}\n",
            "use custom as shim;\nuse self::shim::*;\npub fn unrelated() {\n    println!(\"x\");\n}\n",
            "pub use custom as origin;\npub use crate::origin as relay;\nuse crate::relay::*;\npub fn unrelated() {\n    println!(\"x\");\n}\n",
            "use custom as std;\nuse std::fmt::Debug;\n#[derive(Debug)]\npub struct Value;\n",
            "pub fn unrelated() {\n    println!(\"{}\", custom!());\n}\n",
            "pub fn unrelated() {\n    custom!();\n}\n",
            "pub fn unrelated() {\n    std::println!(\"x\");\n}\n",
            "#[derive(custom::Derive)]\npub struct Value;\n",
            "#[macro_export]\nmacro_rules! unrelated {\n    () => {};\n}\n",
            "extern crate custom;\npub fn unrelated() {}\n",
            "extern crate proc_macro as shim;\nuse crate::shim::*;\npub fn unrelated() { println!(\"x\"); }\n",
            "extern crate test as shim;\nuse crate::shim::*;\npub fn unrelated() { println!(\"x\"); }\n",
        ] {
            assert!(
                !proves_unreachable("", "[dependencies]\ncustom = \"1\"\n", "", source, true),
                "{source}"
            );
        }
        // 依存の名前で std を差し替えると、std から持ち込んだ名前も標準とは限らない。
        assert!(!proves_unreachable(
            "",
            "[dependencies]\nstd = { package = \"custom\", version = \"1\" }\n",
            "",
            "pub fn unrelated() {}\n",
            true
        ));
        assert!(!proves_unreachable(
            "",
            "build = \"../a/src/lib.rs\"\n",
            "",
            ordinary,
            true
        ));
    }

    /// b の manifest に `manifest` を追記し、b の下に `files` (パスと中身) を置いたワークスペースで、
    /// a に依存しない b の参照を外せるか。作業ツリーの走査と、git の tree と同じく字面で解決する
    /// 列挙したツリーの走査で、結果が同じことも確かめる。
    fn proves_with_b_files(manifest: &str, files: &[(&str, &str)]) -> bool {
        let directory = workspace("", manifest, "", "pub fn unrelated() {}\n");
        for (file, content) in files {
            let path = directory.path().join("b").join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let proves = RustCargoReachability::new(directory.path(), true)
            .proves_unreachable("b/src/lib.rs", "a/src/lib.rs");
        let package = |name: &str, extra: &str| {
            format!(
                "[package]\nname = \"sample-{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{extra}"
            )
        };
        let mut listed = vec![
            (
                "Cargo.toml".to_owned(),
                "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n".to_owned(),
            ),
            ("a/Cargo.toml".to_owned(), package("a", "")),
            ("b/Cargo.toml".to_owned(), package("b", manifest)),
            ("c/Cargo.toml".to_owned(), package("c", "")),
            ("a/src/lib.rs".to_owned(), "pub struct Result;\n".to_owned()),
            (
                "b/src/lib.rs".to_owned(),
                "pub fn unrelated() {}\n".to_owned(),
            ),
            ("c/src/lib.rs".to_owned(), "pub struct Result;\n".to_owned()),
        ];
        listed.extend(
            files
                .iter()
                .map(|(file, content)| (format!("b/{file}"), (*content).to_owned())),
        );
        let listed: Vec<(&str, &str)> = listed
            .iter()
            .map(|(path, content)| (path.as_str(), content.as_str()))
            .collect();
        let listed_proves = scan_listed(&listed).is_some_and(|index| {
            let b = index.owner("b/src/lib.rs").unwrap();
            !index.may_reach(b, index.owner("a/src/lib.rs").unwrap())
        });
        assert_eq!(proves, listed_proves, "{manifest}");
        proves
    }

    #[test]
    fn target_paths_must_name_sources_inside_the_package() {
        let main = ("src/main.rs", "fn main() {}\n");
        // 外・`..`・走査していない・Rust のソースでない・文字列でないパスは証明しない。
        for (manifest, files) in [
            ("[lib]\npath = \"../a/src/lib.rs\"\n", &[][..]),
            (
                "[[bin]]\nname = \"tool\"\npath = \"../a/src/lib.rs\"\n",
                &[],
            ),
            (
                "[[bin]]\nname = \"tool\"\npath = \"src/../src/lib.rs\"\n",
                &[],
            ),
            ("[[bin]]\nname = \"tool\"\npath = \"src/missing.rs\"\n", &[]),
            (
                "[[bin]]\nname = \"tool\"\npath = \"src/main\"\n",
                &[("src/main", "fn main() {}\n")],
            ),
            ("[[bin]]\nname = \"tool\"\npath = \"\"\n", &[]),
            ("[[bin]]\nname = \"tool\"\npath = 1\n", &[]),
            ("[[test]]\nname = \"it\"\npath = \"/tests/it.rs\"\n", &[]),
            ("[[test]]\nname = \"it\"\npath = \"C:/tests/it.rs\"\n", &[]),
            (
                "build = [\"build.rs\"]\n",
                &[("build.rs", "fn main() {}\n")],
            ),
            // 1 つの target だけが外を指しても、全てのエントリを確かめる。
            (
                "[[bin]]\nname = \"tool\"\npath = \"src/main.rs\"\n\n[[bin]]\nname = \"other\"\npath = \"../a/src/lib.rs\"\n",
                &[main],
            ),
        ] {
            assert!(!proves_with_b_files(manifest, files), "{manifest}");
        }
        // 中を指す target の根も、ソースの取り込みや標準でない属性の検査は今までどおり受ける。
        for source in [
            "include!(\"../../a/src/lib.rs\");\nfn main() {}\n",
            "#[path = \"../../a/src/lib.rs\"]\nmod shared;\nfn main() {}\n",
            "#[custom::attribute]\nfn main() {}\n",
        ] {
            assert!(
                !proves_with_b_files(
                    "[[bin]]\nname = \"tool\"\npath = \"tools/tool.rs\"\n",
                    &[("tools/tool.rs", source)],
                ),
                "{source}"
            );
        }
        // 変えた側の target が b のソースをコンパイルすると、b のファイルから a の名前が見える。
        let directory = workspace("", "", "", "pub fn unrelated() {}\n");
        std::fs::write(
            directory.path().join("a/Cargo.toml"),
            "[package]\nname = \"sample-a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[[bin]]\nname = \"tool\"\npath = \"../b/src/lib.rs\"\n",
        )
        .unwrap();
        assert!(
            !RustCargoReachability::new(directory.path(), true)
                .proves_unreachable("b/src/lib.rs", "a/src/lib.rs")
        );
        // package の中の走査したソースを指すパスは、既定の位置と同じく証明を保つ (Issue #373)。
        for (manifest, files) in [
            ("build = false\n", &[][..]),
            ("[lib]\npath = \"src/lib.rs\"\n", &[]),
            ("[lib]\npath = \"./src/lib.rs\"\n", &[]),
            (
                "[[bin]]\nname = \"tool\"\npath = \"src/main.rs\"\n",
                &[main],
            ),
            (
                "[[bin]]\nname = \"tool\"\npath = \"tools/tool.rs\"\n",
                &[("tools/tool.rs", "fn main() {}\n")],
            ),
            (
                "[[example]]\nname = \"demo\"\npath = \"examples/demo.rs\"\n",
                &[("examples/demo.rs", "fn main() {}\n")],
            ),
            ("build = \"build.rs\"\n", &[("build.rs", "fn main() {}\n")]),
            (
                "build = \"scripts/build.rs\"\n",
                &[("scripts/build.rs", "fn main() {}\n")],
            ),
        ] {
            assert!(proves_with_b_files(manifest, files), "{manifest}");
        }
    }

    #[test]
    fn source_inclusion_in_a_transitive_dependency_keeps_the_caller() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n",
        )
        .unwrap();
        for (directory, name, dependency, source) in [
            ("a", "sample-a", "", "pub struct Result;\n"),
            (
                "b",
                "sample-b",
                "[dependencies]\nsample-c = { path = \"../c\" }\n",
                "use sample_c::Result;\n",
            ),
            (
                "c",
                "sample-c",
                "",
                "#[path = \"../../a/src/lib.rs\"] mod shared; pub use shared::Result;\n",
            ),
        ] {
            std::fs::create_dir_all(root.join(directory).join("src")).unwrap();
            std::fs::write(
                root.join(directory).join("Cargo.toml"),
                format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n{dependency}"),
            )
            .unwrap();
            std::fs::write(root.join(directory).join("src/lib.rs"), source).unwrap();
        }
        assert!(
            !RustCargoReachability::new(root, true)
                .proves_unreachable("b/src/lib.rs", "a/src/lib.rs")
        );
    }

    #[test]
    fn skipped_root_directory_with_workspace_member_disables_proof() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"a\", \"b\", \"target/c\"]\n",
        )
        .unwrap();
        for (path, name) in [
            ("a", "sample-a"),
            ("b", "sample-b"),
            ("target/c", "sample-c"),
        ] {
            std::fs::create_dir_all(root.join(path).join("src")).unwrap();
            std::fs::write(
                root.join(path).join("Cargo.toml"),
                format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"),
            )
            .unwrap();
            std::fs::write(root.join(path).join("src/lib.rs"), "pub struct Result;\n").unwrap();
        }
        assert!(
            !RustCargoReachability::new(root, true)
                .proves_unreachable("b/src/lib.rs", "a/src/lib.rs")
        );
    }

    #[test]
    fn package_nested_in_another_package_disables_proof() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"a\", \"d\", \"d/b\"]\n",
        )
        .unwrap();
        for (path, name) in [("a", "sample-a"), ("d", "sample-d"), ("d/b", "sample-b")] {
            std::fs::create_dir_all(root.join(path).join("src")).unwrap();
            std::fs::write(
                root.join(path).join("Cargo.toml"),
                format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"),
            )
            .unwrap();
            std::fs::write(root.join(path).join("src/lib.rs"), "pub struct Result;\n").unwrap();
        }
        assert!(
            !RustCargoReachability::new(root, true)
                .proves_unreachable("d/b/src/lib.rs", "a/src/lib.rs")
        );
    }

    #[test]
    fn sysroot_named_package_never_proves_disconnection() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        for package in ["a", "b"] {
            std::fs::create_dir_all(root.join(package).join("src")).unwrap();
        }
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"a\", \"b\"]\n",
        )
        .unwrap();
        for (directory, name) in [("a", "core"), ("b", "sample-b")] {
            std::fs::write(
                root.join(directory).join("Cargo.toml"),
                format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"),
            )
            .unwrap();
            std::fs::write(
                root.join(directory).join("src/lib.rs"),
                "pub struct Item;\n",
            )
            .unwrap();
        }
        assert!(
            !RustCargoReachability::new(root, true)
                .proves_unreachable("b/src/lib.rs", "a/src/lib.rs")
        );
    }

    /// 呼び出し側が列挙したツリー。git の tree と同じく symlink を辿らずに解決する。
    struct ListedTree(HashMap<PathBuf, Vec<u8>>);

    impl WorkspaceTree for ListedTree {
        fn read(&self, path: &Path) -> Option<Vec<u8>> {
            self.0.get(path).cloned()
        }

        fn resolve(&self, base: &Path, relative: &str) -> Option<PathBuf> {
            lexical_relative(base, relative)
        }
    }

    fn scan_listed(files: &[(&str, &str)]) -> Option<CargoIndex> {
        scan_listed_with_symlinks(files, &[])
    }

    /// `symlinks` はファイルを指す symlink の要素 (git の tree の mode 120000) として足す。
    fn scan_listed_with_symlinks(files: &[(&str, &str)], symlinks: &[&str]) -> Option<CargoIndex> {
        let paths: Vec<PathBuf> = files
            .iter()
            .map(|(path, _)| Path::new(path).components().collect())
            .collect();
        let tree = ListedTree(
            paths
                .iter()
                .cloned()
                .zip(files.iter().map(|(_, content)| content.as_bytes().to_vec()))
                .collect(),
        );
        CargoIndex::scan(
            &tree,
            || {
                let mut listed = WorkspaceFiles::default();
                for path in &paths {
                    listed.add(path, TreeEntry::File)?;
                }
                for path in symlinks {
                    listed.add(
                        &Path::new(path).components().collect::<PathBuf>(),
                        TreeEntry::Symlink {
                            to_directory: false,
                        },
                    )?;
                }
                Some(listed)
            },
            1,
        )
    }

    #[test]
    fn listed_tree_target_paths_must_name_regular_sources() {
        let workspace = ("Cargo.toml", "[workspace]\nmembers = [\"app\"]\n");
        let source = ("app/src/main.rs", "fn main() {}\n");
        let manifest = |path: &'static str| ("app/Cargo.toml", path);
        // git の tree は字面で解決するので、symlink の先や `..` の先のファイルとは限らない。
        assert!(
            scan_listed_with_symlinks(
                &[
                    workspace,
                    manifest(
                        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[[bin]]\nname = \"tool\"\npath = \"src/main\"\n"
                    ),
                    source,
                ],
                &["app/src/main"],
            )
            .is_none()
        );
        assert!(
            scan_listed(&[
                workspace,
                manifest(
                    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[[bin]]\nname = \"tool\"\npath = \"../app/src/main.rs\"\n"
                ),
                source,
            ])
            .is_none()
        );
        assert!(
            scan_listed(&[
                workspace,
                manifest(
                    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[[bin]]\nname = \"tool\"\npath = \"src/main.rs\"\n"
                ),
                source,
            ])
            .is_some()
        );
    }

    #[test]
    fn listed_tree_records_doctest_sources_in_that_tree() {
        let index = scan_listed(&[
            ("Cargo.toml", "[workspace]\nmembers=[\"a\",\"b\"]\n"),
            ("a/Cargo.toml", "[package]\nname=\"a\"\nversion=\"0.1.0\"\n"),
            ("b/Cargo.toml", "[package]\nname=\"b\"\nversion=\"0.1.0\"\n"),
            (
                "a/src/lib.rs",
                "#[doc = include_str!(\"../../b/src/calls.rs\")]\npub struct Guide;",
            ),
            ("b/src/calls.rs", "pub fn run() {}"),
            ("b/src/lib.rs", "mod calls;"),
        ])
        .unwrap();
        assert!(index.owner("b/src/calls.rs").is_none());
        assert!(index.owner("b/src/lib.rs").is_some());
    }

    #[test]
    fn listed_tree_keeps_package_identity_and_external_dependencies() {
        let index = scan_listed(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/core\", \"app\"]\n",
            ),
            (
                "crates/core/Cargo.toml",
                "[package]\nname = \"old-core\"\nversion = \"0.1.0\"\n[lib]\nname = \"legacy\"\n",
            ),
            ("crates/core/src/lib.rs", "pub fn run() {}\n"),
            (
                "app/Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nbase = { package = \"old-core\", path = \"../crates/core\" }\nserde = \"1\"\nlegacy = { package = \"Old_Core\", git = \"https://example.com/core\" }\n",
            ),
            ("app/src/main.rs", "fn main() {}\n"),
        ])
        .unwrap();
        let core = index.owner("crates/core/src/lib.rs").unwrap();
        let app = index.owner("app/src/main.rs").unwrap();
        assert!(index.may_reach(app, core) && !index.may_reach(core, app));
        let mut both = vec![app, core];
        both.sort_unstable();
        assert_eq!(index.reachable(app), both);
        assert_eq!(index.reachable(core), [core]);
        assert_eq!(index.name(core), "old-core");
        assert_eq!(index.directory(core), Path::new("crates/core"));
        assert_eq!(index.crate_names(core), ["legacy", "old_core"]);
        assert_eq!(index.package_at(Path::new("crates/core")), Some(core));
        assert_eq!(index.packages_named("OLD_core").collect::<Vec<_>>(), [core]);
        assert_eq!(index.external_dependencies(app), ["Old_Core", "serde"]);
        assert_eq!(index.rust_files().len(), 2);
    }

    #[test]
    fn single_package_and_missing_path_dependency() {
        let workspace = "[workspace]\nmembers = [\"app\"]\n";
        let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n";
        assert!(
            scan_listed(&[
                ("Cargo.toml", workspace),
                ("app/Cargo.toml", manifest),
                ("app/src/lib.rs", ""),
            ])
            .is_some()
        );
        // 消したディレクトリを指し続ける path 依存は証明しない。
        assert!(
            scan_listed(&[
                ("Cargo.toml", workspace),
                (
                    "app/Cargo.toml",
                    "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nold = { path = \"../old\" }\n",
                ),
                ("app/src/lib.rs", ""),
            ])
            .is_none()
        );
        // impact は package が 1 つならソースを読まずに諦める。
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::create_dir_all(root.join("app/src")).unwrap();
        std::fs::write(root.join("Cargo.toml"), workspace).unwrap();
        std::fs::write(root.join("app/Cargo.toml"), manifest).unwrap();
        std::fs::write(root.join("app/src/lib.rs"), "").unwrap();
        assert!(CargoIndex::scan_directory(root, 2).is_none());
        assert!(CargoIndex::scan_directory(root, 1).is_some());
    }

    #[test]
    fn workspace_files_follow_the_directory_walk_rules() {
        assert_eq!(
            WorkspaceFiles::admits(Path::new("target/debug/build.rs")),
            Some(false)
        );
        assert_eq!(
            WorkspaceFiles::admits(Path::new("src/target/mod.rs")),
            Some(true)
        );
        assert_eq!(
            WorkspaceFiles::admits(Path::new("vendor/crate/src/lib.rs")),
            None
        );
        assert_eq!(
            WorkspaceFiles::admits(Path::new("src/vendor/mod.rs")),
            Some(true)
        );
        assert_eq!(
            WorkspaceFiles::admits(Path::new("a/.Cargo/config.toml")),
            None
        );
        let mut files = WorkspaceFiles::default();
        for path in ["Cargo.toml", "a/Cargo.toml", "a/src/lib.RS", "a/README"] {
            assert!(
                files.add(Path::new(path), TreeEntry::File).is_some(),
                "{path}"
            );
        }
        let link = |to_directory| TreeEntry::Symlink { to_directory };
        assert!(files.add(Path::new("AGENTS.md"), link(false)).is_some());
        assert!(files.add(Path::new("docs"), link(true)).is_none());
        assert!(files.add(Path::new("a/src/link.rs"), link(false)).is_none());
        assert!(
            files
                .add(Path::new("a/src/inc.rſ"), TreeEntry::File)
                .is_none()
        );
        assert_eq!(files.manifests, [PathBuf::from("a/Cargo.toml")]);
        assert_eq!(files.rust_files, [PathBuf::from("a/src/lib.RS")]);
    }

    #[test]
    fn lexical_relative_stays_inside_the_root() {
        assert_eq!(
            lexical_relative(Path::new("app"), "../crates/./core"),
            Some(Path::new("crates").join("core"))
        );
        assert_eq!(
            lexical_relative(Path::new(""), "app"),
            Some(PathBuf::from("app"))
        );
        assert_eq!(lexical_relative(Path::new("app"), "../../outside"), None);
        assert_eq!(lexical_relative(Path::new("app"), "/absolute"), None);
    }
}
