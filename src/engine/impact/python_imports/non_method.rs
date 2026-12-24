//! 局所関数・リテラル・外部 module 名前空間に属する呼出し位置の証明。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tree_sitter::Node;

use super::modules::ModuleResolver;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

mod stdlib;

pub(crate) use stdlib::is_standard_library;

struct LocalFunction {
    name: String,
    scope: std::ops::Range<usize>,
    after: usize,
}

struct LiteralBinding {
    name: String,
    function: usize,
    after: usize,
}

struct Module {
    name: String,
    binding: String,
    receiver: String,
    after: usize,
}

/// 1 回の解析で使い回す、import の名前が workspace の中を指しうるかの証拠。
#[derive(Default)]
pub(crate) struct NamespaceCache {
    pub(super) modules: ModuleResolver,
    directories: Mutex<HashMap<PathBuf, Option<Arc<DirectoryShadows>>>>,
    source_roots: Mutex<HashMap<PathBuf, Arc<SourceRoot>>>,
    snapshot_namespaces: Mutex<HashMap<PathBuf, bool>>,
}

enum SourceRoot {
    Absent,
    Directory(PathBuf),
    Unproven,
}

struct DirectoryShadows {
    roots: HashSet<String>,
    entries: usize,
    /// 配布の設定があり、モジュール名を別のディレクトリへ割り当てうる。
    packaging: bool,
}

impl NamespaceCache {
    /// 差分のファイルの経路 (消した・移したファイルは変更前の経路も) を、モジュールの候補に数える。渡さない
    /// `default()` では、隠しディレクトリや ignore されたファイルと、消えた経路を候補に数えない。
    pub(crate) fn with_changed_files<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let changed = paths
            .into_iter()
            .filter(|path| {
                LangId::from_path(camino::Utf8Path::new(path))
                    .is_ok_and(|lang| lang == LangId::Python)
            })
            .map(PathBuf::from)
            .collect();
        Self {
            modules: ModuleResolver::new(changed),
            ..Self::default()
        }
    }

    /// workspace のどこかに、`name` のモジュールかパッケージがありうるか。初期化子の無いパッケージも数える。
    pub(crate) fn may_define_module(&self, workspace: &Path, name: &str) -> bool {
        workspace
            .to_str()
            .is_none_or(|dir| self.modules.may_define(dir, workspace, name))
    }

    fn snapshot_namespaces_are_visible(&self, workspace: &Path) -> bool {
        *self
            .snapshot_namespaces
            .lock()
            .expect("Python snapshot cache poisoned")
            .entry(workspace.to_owned())
            .or_insert_with(|| snapshot_has_only_regular_entries(workspace))
    }

    fn directory(&self, path: &Path) -> Option<Arc<DirectoryShadows>> {
        self.directories
            .lock()
            .expect("Python namespace cache poisoned")
            .entry(path.to_owned())
            .or_insert_with(|| read_directory(path).map(Arc::new))
            .clone()
    }

    fn source_root(&self, workspace: &Path) -> Arc<SourceRoot> {
        self.source_roots
            .lock()
            .expect("Python source root cache poisoned")
            .entry(workspace.to_owned())
            .or_insert_with(|| {
                let src = workspace.join("src");
                let root = match std::fs::symlink_metadata(&src) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        SourceRoot::Absent
                    }
                    Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
                        match src.canonicalize() {
                            Ok(path) if path.starts_with(workspace) => SourceRoot::Directory(path),
                            _ => SourceRoot::Unproven,
                        }
                    }
                    _ => SourceRoot::Unproven,
                };
                Arc::new(root)
            })
            .clone()
    }
}

/// 呼び出し側のファイルの import が探す、workspace の中のディレクトリ。一覧は最初に要るときに読む。
pub(crate) struct ImportRoots<'a> {
    workspace: &'a Path,
    path: &'a Path,
    cache: &'a NamespaceCache,
    directories: std::cell::OnceCell<Option<Vec<Arc<DirectoryShadows>>>>,
}

impl<'a> ImportRoots<'a> {
    /// `workspace` は正規化した root、`path` は呼び出し側のファイルの絶対パス。
    pub(crate) fn new(workspace: &'a Path, path: &'a Path, cache: &'a NamespaceCache) -> Self {
        Self {
            workspace,
            path,
            cache,
            directories: std::cell::OnceCell::new(),
        }
    }

    /// `import` 文の `module` が、workspace の外のモジュールを指すと証明できるか。
    ///
    /// 標準ライブラリは配布の設定では置き換わらず、`myapp/logging.py` のような別の場所の同名のファイルにも、
    /// ふつうは隠れない。呼び出し側から見える場所に同名の import 元が無ければ証明する。ほかのモジュールは、
    /// `sys.path` に入るディレクトリが分からないので、workspace のどこにも無いことまで確かめる。
    ///
    /// `attribute` は、モジュールから引く属性。初期化子の無いパッケージは子のモジュールだけを属性に持つので、
    /// その名前の子が無ければ証明する。属性が分からないときは `None` を渡し、パッケージでないことを
    /// [`NamespaceCache::may_define_module`] で確かめる。
    pub(crate) fn proves_external(&self, module: &str, attribute: Option<&str>) -> bool {
        let first = module.split('.').next().unwrap_or(module);
        if first.is_empty()
            || !first
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return false;
        }
        let name = first.to_ascii_lowercase();
        let is_standard = is_standard_library(first);
        self.directories().is_some_and(|directories| {
            directories.iter().all(|directory| {
                !directory.roots.contains(&name) && (!directory.packaging || is_standard)
            })
        }) && (is_standard || self.is_absent(module, attribute))
    }

    /// 同じ名前で読まれうるものがワークスペースのどこにも無いことで、`module` が外のモジュールだと証明できるか。
    ///
    /// [`Self::proves_external`] と違い、標準ライブラリの名前も、別の場所の同名のファイルがあれば証明しない。
    /// 標準ライブラリのほかは、末尾の名前だけが同じものがあるときも証明しない。`backend/main.py` を、配備先で
    /// フォルダの名前を変えて `app.main` として読むことがある。
    pub(super) fn proves_absent(&self, module: &str, attribute: &str) -> bool {
        let first = module.split('.').next().unwrap_or(module);
        let last = module.rsplit('.').next().unwrap_or(module);
        self.is_absent(module, Some(attribute))
            && (is_standard_library(first) || !self.cache.may_define_module(self.workspace, last))
            && self.directories().is_some()
    }

    /// `builtins` には利用者が関数を足しうるので、ファイルが無くても証明しない。
    fn is_absent(&self, module: &str, attribute: Option<&str>) -> bool {
        module != "builtins"
            && self.workspace.to_str().is_some_and(|dir| {
                let modules = &self.cache.modules;
                modules.is_absent(dir, self.workspace, module, attribute)
            })
    }

    fn directories(&self) -> Option<&[Arc<DirectoryShadows>]> {
        self.directories
            .get_or_init(|| shadow_roots(self.workspace, self.path, self.cache))
            .as_deref()
    }
}

/// 対象のメソッドを呼ばないと証明した呼び出しの、関数名の識別子。モジュールの証明は workspace の走査が
/// 要りうるので、`is_target` の名前を呼ぶときだけ行う。
pub(crate) fn sites(
    root: Node<'_>,
    source: &[u8],
    import_roots: &ImportRoots<'_>,
    is_target: impl Fn(&str) -> bool,
) -> HashSet<usize> {
    if source.len() > 1024 * 1024 || root.has_error() {
        return HashSet::new();
    }
    let mut ancestors = Vec::<Node<'_>>::new();
    let mut function_scopes = Vec::<(usize, usize)>::new();
    let mut functions = Vec::new();
    let mut literals = Vec::new();
    let mut calls = Vec::new();
    let mut ignored = HashSet::new();
    let traversal = walk_preorder(root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        while function_scopes
            .last()
            .is_some_and(|(scope, _)| *scope >= depth)
        {
            function_scopes.pop();
        }
        if node.kind() == "function_definition" {
            function_scopes.push((depth, node.id()));
        }
        if node.kind() == "identifier"
            && node.utf8_text(source).ok().is_none_or(|name| {
                !name.is_ascii()
                    || matches!(
                        name,
                        "__builtins__"
                            | "getattr"
                            | "delattr"
                            | "meta_path"
                            | "path_hooks"
                            | "path_importer_cache"
                            | "sys"
                            | "chdir"
                            | "fchdir"
                            | "import_module"
                    )
            })
            || node.kind() == "lambda"
        {
            return ControlFlow::Break(());
        }
        if node.kind() == "function_definition"
            && let Some(parent) = ancestors.last()
        {
            let direct_function = parent.kind() == "module"
                || (parent.kind() == "block"
                    && ancestors
                        .get(ancestors.len().saturating_sub(2))
                        .is_some_and(|owner| owner.kind() == "function_definition"));
            let scope = direct_function.then(|| parent.byte_range());
            if let Some(scope) = scope
                && let Some(name) = node.child_by_field_name("name")
                && let Ok(text) = name.utf8_text(source)
            {
                ignored.insert(name.id());
                functions.push(LocalFunction {
                    name: text.to_owned(),
                    scope,
                    after: node.end_byte(),
                });
            }
        }
        if node.kind() == "call" {
            calls.push((node, function_scopes.last().map(|(_, function)| *function)));
        }
        // 関数直下で初期化した空リストだけを扱い、条件付きの代入や closure は証明しない。
        if node.kind() == "assignment"
            && let [.., function, block, statement] = ancestors.as_slice()
            && function.kind() == "function_definition"
            && block.kind() == "block"
            && statement.kind() == "expression_statement"
            && let (Some(left), Some(right)) = (
                node.child_by_field_name("left"),
                node.child_by_field_name("right"),
            )
            && left.kind() == "identifier"
            && right.kind() == "list"
            && right.named_child_count() == 0
            && let Ok(name) = left.utf8_text(source)
        {
            ignored.insert(left.id());
            literals.push(LiteralBinding {
                name: name.to_owned(),
                function: function.id(),
                after: node.end_byte(),
            });
        }
        ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    if traversal.is_break() {
        return HashSet::new();
    }
    let mut modules = Vec::new();
    let mut cursor = root.walk();
    for statement in root
        .named_children(&mut cursor)
        .filter(|node| node.kind() == "import_statement")
    {
        let mut cursor = statement.walk();
        for imported in statement.children_by_field_name("name", &mut cursor) {
            let (module, alias) = if imported.kind() == "aliased_import" {
                (
                    imported.child_by_field_name("name"),
                    imported.child_by_field_name("alias"),
                )
            } else {
                (Some(imported), None)
            };
            let Some(module) = module.and_then(|node| node.utf8_text(source).ok()) else {
                continue;
            };
            let Some(binding) =
                super::bound_name(imported).and_then(|node| node.utf8_text(source).ok())
            else {
                continue;
            };
            let alias = alias.and_then(|node| node.utf8_text(source).ok());
            ignored.insert(imported.id());
            modules.push(Module {
                name: module.to_owned(),
                binding: binding.to_owned(),
                receiver: alias.unwrap_or(module).to_owned(),
                after: statement.end_byte(),
            });
        }
    }
    let Some(blocked) = super::blocked_names(root, source, &ignored) else {
        return HashSet::new();
    };
    let mut counts = HashMap::<&str, usize>::new();
    for name in functions
        .iter()
        .map(|function| function.name.as_str())
        .chain(modules.iter().map(|module| module.binding.as_str()))
        .chain(literals.iter().map(|literal| literal.name.as_str()))
    {
        *counts.entry(name).or_default() += 1;
    }
    let mut sites = HashSet::new();
    let functions: HashMap<_, _> = functions
        .iter()
        .map(|function| (function.name.as_str(), function))
        .collect();
    let modules: HashMap<_, _> = modules
        .iter()
        .map(|module| (module.receiver.as_str(), module))
        .collect();
    let literals: HashMap<_, _> = literals
        .iter()
        .map(|literal| (literal.name.as_str(), literal))
        .collect();
    for (call, function) in calls {
        let Some(callee) = call.child_by_field_name("function") else {
            continue;
        };
        if callee.kind() == "identifier" {
            let Ok(name) = callee.utf8_text(source) else {
                continue;
            };
            if !blocked.contains(name)
                && counts.get(name) == Some(&1)
                && functions.get(name).is_some_and(|function| {
                    function.after < call.start_byte()
                        && function.scope.contains(&call.start_byte())
                })
            {
                sites.insert(callee.id());
            }
        } else if callee.kind() == "attribute" {
            let (Some(receiver), Some(member)) = (
                callee.child_by_field_name("object"),
                callee.child_by_field_name("attribute"),
            ) else {
                continue;
            };
            if matches!(receiver.kind(), "string" | "concatenated_string") {
                sites.insert(member.id());
                continue;
            }
            let Ok(receiver) = receiver.utf8_text(source) else {
                continue;
            };
            if literals.get(receiver).is_some_and(|literal| {
                Some(literal.function) == function
                    && literal.after < call.start_byte()
                    && !blocked.contains(receiver)
                    && counts.get(receiver) == Some(&1)
            }) || modules.get(receiver).is_some_and(|module| {
                module.after < call.start_byte()
                    && !blocked.contains(&module.binding)
                    && counts.get(module.binding.as_str()) == Some(&1)
                    && member.utf8_text(source).is_ok_and(|member| {
                        is_target(member)
                            && import_roots.proves_external(&module.name, Some(member))
                    })
            }) {
                sites.insert(member.id());
            }
        }
    }
    sites
}

// 外部 module の実装は実行せず、観測した workspace に同名の import 元が無いことを確かめる。
fn shadow_roots(
    workspace: &Path,
    path: &Path,
    cache: &NamespaceCache,
) -> Option<Vec<Arc<DirectoryShadows>>> {
    if !cache.snapshot_namespaces_are_visible(workspace) {
        return None;
    }
    let mut current = path.parent()?.canonicalize().ok()?;
    if !current.starts_with(workspace) {
        return None;
    }
    let mut directories = Vec::new();
    let mut entries = 0usize;
    loop {
        let directory = cache.directory(&current)?;
        entries = entries.checked_add(directory.entries)?;
        if entries > 4096 {
            return None;
        }
        directories.push(directory);
        if current == workspace {
            match cache.source_root(workspace).as_ref() {
                SourceRoot::Absent => {}
                SourceRoot::Unproven => return None,
                SourceRoot::Directory(path) => {
                    let directory = cache.directory(path)?;
                    if !directories
                        .iter()
                        .any(|existing| Arc::ptr_eq(existing, &directory))
                    {
                        entries = entries.checked_add(directory.entries)?;
                        if entries > 4096 {
                            return None;
                        }
                        directories.push(directory);
                    }
                }
            }
            return Some(directories);
        }
        if !current.pop() {
            return None;
        }
    }
}

// snapshot が省いたリンクを「モジュールがない」証拠にしない。固定 tree の mode だけ読む。
fn snapshot_has_only_regular_entries(workspace: &Path) -> bool {
    if !crate::git_support::is_inside_index_snapshot(workspace) {
        return true;
    }
    let check = || {
        let tree = crate::git_support::index_snapshot_tree(workspace)?;
        let mut child = crate::git_support::git_command_for_dir(workspace)
            .args(["ls-tree", "-r", "-z", "--format=%(objectmode)"])
            .arg(tree)
            .current_dir(workspace)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let output = crate::commands::read_bytes_limited_and_drain(
            child.stdout.take()?,
            1024 * 1024,
            "Python snapshot modes",
        );
        if !child.wait().ok()?.success() {
            return None;
        }
        let output = output.ok()?;
        let modes = output.strip_suffix(b"\0")?;
        (!modes.is_empty()
            && modes
                .split(|byte| *byte == 0)
                .all(|mode| matches!(mode, b"100644" | b"100755")))
        .then_some(())
    };
    check().is_some()
}

fn read_directory(path: &Path) -> Option<DirectoryShadows> {
    let mut roots = HashSet::new();
    let mut entries = 0usize;
    let mut packaging = false;
    for entry in std::fs::read_dir(path).ok()? {
        entries += 1;
        if entries > 4096 {
            return None;
        }
        let name = entry.ok()?.file_name().to_str()?.to_ascii_lowercase();
        if name.ends_with(".pth")
            || matches!(name.as_str(), "sitecustomize.py" | "usercustomize.py")
        {
            return None;
        }
        packaging |= matches!(name.as_str(), "pyproject.toml" | "setup.cfg" | "setup.py");
        if [".py", ".pyi", ".pyw", ".pyc", ".pyo", ".pyd", ".so"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
        {
            roots.insert(name.split('.').next()?.to_owned());
        }
        roots.insert(name);
    }
    Some(DirectoryShadows {
        roots,
        entries,
        packaging,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;

    /// `path` に置いたファイルの、対象のメソッドを呼ばないと証明した呼び出し。どの名前も対象にする。
    fn sites(
        root: Node<'_>,
        source: &[u8],
        workspace: &Path,
        path: &Path,
        cache: &NamespaceCache,
    ) -> HashSet<usize> {
        let import_roots = ImportRoots::new(workspace, path, cache);
        super::sites(root, source, &import_roots, |_| true)
    }

    /// 標準ライブラリの名前は呼び出し側から見える場所だけ、ほかの名前は workspace の全体で、同名のモジュールが
    /// 無いことを確かめる。
    #[test]
    fn python_namespace_checks_the_whole_workspace_for_other_modules() {
        for (file, source, proven) in [
            ("tools/rates.py", "import rates\nrates.convert(1)\n", 0),
            ("tools/rates.py", "import rates as r\nr.convert(1)\n", 0),
            (
                "libs/shop/rates.py",
                "import shop.rates\nshop.rates.convert(1)\n",
                0,
            ),
            (
                "libs/shop/rates.py",
                "import shop.rates as r\nr.convert(1)\n",
                0,
            ),
            (
                "tools/rates/convert.py",
                "import rates\nrates.convert(1)\n",
                0,
            ),
            ("keep.txt", "import __main__\n__main__.convert(1)\n", 0),
            ("tools/fees.py", "import rates\nrates.convert(1)\n", 1),
            (
                "tools/fees.py",
                "import shop.rates\nshop.rates.convert(1)\n",
                1,
            ),
            (
                "tools/logging.py",
                "import logging\nlogging.convert(1)\n",
                1,
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let workspace = dir.path().canonicalize().unwrap();
            let file = workspace.join(file);
            std::fs::create_dir(workspace.join("jobs")).unwrap();
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, "").unwrap();
            let tree = parser::parse_source(source.as_bytes(), LangId::Python).unwrap();
            let found = sites(
                tree.root_node(),
                source.as_bytes(),
                &workspace,
                &workspace.join("jobs/caller.py"),
                &NamespaceCache::default(),
            );
            assert_eq!(found.len(), proven, "{}: {source}", file.display());
        }
    }

    /// workspace の走査は、標準ライブラリでないモジュールから対象の名前を呼ぶときに、1 度だけ行う。
    #[test]
    fn python_namespace_walks_the_workspace_once_for_a_target_call() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        for directory in ["jobs", "tools"] {
            std::fs::create_dir(workspace.join(directory)).unwrap();
        }
        let path = workspace.join("jobs/caller.py");
        let cache = NamespaceCache::default();
        let import_roots = ImportRoots::new(&workspace, &path, &cache);
        let proven = |source: &str| {
            let tree = parser::parse_source(source.as_bytes(), LangId::Python).unwrap();
            super::sites(tree.root_node(), source.as_bytes(), &import_roots, |name| {
                name == "convert"
            })
            .len()
        };
        assert_eq!(proven("import rates\nrates.load(1)\n"), 0);
        assert_eq!(proven("import logging\nlogging.convert(1)\n"), 1);
        // まだ走査していないので、ここで足したファイルが見える。
        std::fs::write(workspace.join("tools/rates.py"), "").unwrap();
        assert_eq!(proven("import rates\nrates.convert(1)\n"), 0);
        // 走査した後に足したファイルは見ない。
        std::fs::write(workspace.join("tools/fees.py"), "").unwrap();
        assert_eq!(proven("import fees\nfees.convert(1)\n"), 1);
    }

    #[test]
    fn python_namespace_snapshot_failure_is_cached_for_one_query() {
        for marker in ["invalid", "0000000000000000000000000000000000000000"] {
            let dir = tempfile::tempdir().unwrap();
            let workspace = dir.path().canonicalize().unwrap();
            let git = workspace.join(".git");
            std::fs::create_dir(&git).unwrap();
            let path = git.join(crate::git_support::INDEX_SNAPSHOT_MARKER);
            std::fs::write(&path, marker).unwrap();
            let cache = NamespaceCache::default();
            assert!(!cache.snapshot_namespaces_are_visible(&workspace));
            std::fs::remove_file(&path).unwrap();
            assert!(!cache.snapshot_namespaces_are_visible(&workspace));
            assert!(NamespaceCache::default().snapshot_namespaces_are_visible(&workspace));
        }
    }

    #[test]
    fn python_namespace_packaging_configs_keep_module_calls_unproven() {
        let source = b"import helper\n\ndef local():\n    return 0\n\nlocal()\n\", \".join(values)\nhelper.join(value)\n";
        let tree = parser::parse_source(source, LangId::Python).unwrap();
        assert!(!tree.root_node().has_error());
        for config in ["pyproject.toml", "setup.cfg", "setup.py"] {
            for directory in ["", "nested", "src"] {
                let dir = tempfile::tempdir().unwrap();
                let workspace = dir.path().canonicalize().unwrap();
                std::fs::create_dir(workspace.join("nested")).unwrap();
                std::fs::create_dir(workspace.join("src")).unwrap();
                std::fs::write(workspace.join(directory).join(config), "").unwrap();
                let result = sites(
                    tree.root_node(),
                    source,
                    &workspace,
                    &workspace.join("nested/caller.py"),
                    &NamespaceCache::default(),
                );
                let mut found = Vec::new();
                let _: ControlFlow<()> =
                    walk_preorder(tree.root_node(), Children::Named, |node, _| {
                        if result.contains(&node.id()) {
                            found.push(node.utf8_text(source).unwrap().to_owned());
                        }
                        ControlFlow::Continue(Walk::Descend)
                    });
                assert_eq!(found, ["local", "join"], "{directory}/{config}");
            }
        }
    }

    /// 配布の設定は標準ライブラリを置き換えられない。同名の import 元・`.pth`・上限・読めない snapshot は、
    /// 標準ライブラリでも証明を止める。
    #[test]
    fn python_namespace_standard_library_is_proven_despite_packaging_configs() {
        let source =
            b"import subprocess\nimport helper\nsubprocess.run(value)\nhelper.run(value)\n";
        let tree = parser::parse_source(source, LangId::Python).unwrap();
        let proven_lines = |entries: &[&str]| {
            let dir = tempfile::tempdir().unwrap();
            let workspace = dir.path().canonicalize().unwrap();
            for directory in ["nested", "src", ".git"] {
                std::fs::create_dir(workspace.join(directory)).unwrap();
            }
            for entry in entries {
                std::fs::write(workspace.join(entry), "").unwrap();
            }
            let result = sites(
                tree.root_node(),
                source,
                &workspace,
                &workspace.join("nested/caller.py"),
                &NamespaceCache::default(),
            );
            let mut lines = Vec::new();
            let _: ControlFlow<()> = walk_preorder(tree.root_node(), Children::Named, |node, _| {
                if result.contains(&node.id()) {
                    lines.push(node.start_position().row);
                }
                ControlFlow::Continue(Walk::Descend)
            });
            lines
        };
        assert_eq!(proven_lines(&[]), [2, 3]);
        for config in ["pyproject.toml", "setup.cfg", "setup.py"] {
            for directory in ["", "nested/", "src/"] {
                let config = format!("{directory}{config}");
                assert_eq!(proven_lines(&[&config]), [2], "{config}");
                for shadow in [
                    "subprocess.py",
                    "subprocess",
                    "paths.pth",
                    "sitecustomize.py",
                ] {
                    let shadow = format!("{directory}{shadow}");
                    assert!(
                        proven_lines(&["pyproject.toml", &shadow]).is_empty(),
                        "{shadow}"
                    );
                }
            }
        }
        let snapshot = format!(".git/{}", crate::git_support::INDEX_SNAPSHOT_MARKER);
        assert!(proven_lines(&["pyproject.toml", &snapshot]).is_empty());
        let files: Vec<_> = (0..4096).map(|index| format!("file{index}.txt")).collect();
        let entries: Vec<_> = files.iter().map(String::as_str).collect();
        assert!(proven_lines(&entries).is_empty());
    }

    #[test]
    fn python_namespace_src_root_keeps_local_shadows_and_invalid_roots_unproven() {
        let source = b"import helper\nhelper.join(value)\n";
        let tree = parser::parse_source(source, LangId::Python).unwrap();
        for shadow in ["helper.py", "helper.pyc", "helper.pyd", "helper"] {
            let dir = tempfile::tempdir().unwrap();
            let workspace = dir.path().canonicalize().unwrap();
            std::fs::create_dir(workspace.join("src")).unwrap();
            std::fs::write(workspace.join("src").join(shadow), "").unwrap();
            assert!(
                sites(
                    tree.root_node(),
                    source,
                    &workspace,
                    &workspace.join("caller.py"),
                    &NamespaceCache::default()
                )
                .is_empty(),
                "{shadow}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        std::fs::create_dir(workspace.join("src")).unwrap();
        assert_eq!(
            sites(
                tree.root_node(),
                source,
                &workspace,
                &workspace.join("caller.py"),
                &NamespaceCache::default()
            )
            .len(),
            1
        );
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        std::fs::write(workspace.join("src"), "").unwrap();
        assert!(
            sites(
                tree.root_node(),
                source,
                &workspace,
                &workspace.join("caller.py"),
                &NamespaceCache::default()
            )
            .is_empty()
        );
    }

    #[test]
    fn python_namespace_src_root_shares_the_ancestor_entry_budget_without_double_counting() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        let src = workspace.join("src");
        std::fs::create_dir(&src).unwrap();
        for index in 0..4095 {
            std::fs::write(src.join(format!("file{index}.txt")), "").unwrap();
        }
        let cache = NamespaceCache::default();
        assert!(shadow_roots(&workspace, &workspace.join("caller.py"), &cache).is_some());
        assert!(shadow_roots(&workspace, &src.join("caller.py"), &cache).is_some());
        std::fs::write(workspace.join("one_more.txt"), "").unwrap();
        assert!(
            shadow_roots(
                &workspace,
                &workspace.join("caller.py"),
                &NamespaceCache::default()
            )
            .is_none()
        );
    }

    #[test]
    fn python_namespace_cache_is_limited_to_one_query_including_failed_lookups() {
        let source = b"import helper\nhelper.join(value)\n";
        let tree = parser::parse_source(source, LangId::Python).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        let path = workspace.join("caller.py");
        let cache = NamespaceCache::default();
        assert_eq!(
            sites(tree.root_node(), source, &workspace, &path, &cache).len(),
            1
        );
        std::fs::write(
            workspace.join("helper.py"),
            "from project import Owner\njoin = Owner.join\n",
        )
        .unwrap();
        assert_eq!(
            sites(tree.root_node(), source, &workspace, &path, &cache).len(),
            1
        );
        assert!(
            sites(
                tree.root_node(),
                source,
                &workspace,
                &path,
                &NamespaceCache::default()
            )
            .is_empty()
        );

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        let path = workspace.join("caller.py");
        let cache = NamespaceCache::default();
        std::fs::write(workspace.join("paths.pth"), "").unwrap();
        assert!(sites(tree.root_node(), source, &workspace, &path, &cache).is_empty());
        std::fs::remove_file(workspace.join("paths.pth")).unwrap();
        assert!(sites(tree.root_node(), source, &workspace, &path, &cache).is_empty());
        assert_eq!(
            sites(
                tree.root_node(),
                source,
                &workspace,
                &path,
                &NamespaceCache::default()
            )
            .len(),
            1
        );
    }

    #[test]
    fn python_namespace_cache_preserves_the_combined_ancestor_entry_budget() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        let nested = workspace.join("nested");
        std::fs::create_dir(&nested).unwrap();
        for index in 0..4095 {
            std::fs::write(workspace.join(format!("file{index}.txt")), "").unwrap();
        }
        std::fs::write(nested.join("caller.py"), "").unwrap();
        let cache = NamespaceCache::default();
        assert!(shadow_roots(&workspace, &workspace.join("caller.py"), &cache).is_some());
        assert!(shadow_roots(&workspace, &nested.join("caller.py"), &cache).is_none());
        assert!(shadow_roots(&workspace, &workspace.join("caller.py"), &cache).is_some());
        std::fs::write(workspace.join("one_more.txt"), "").unwrap();
        assert!(
            shadow_roots(
                &workspace,
                &workspace.join("caller.py"),
                &NamespaceCache::default()
            )
            .is_none()
        );
    }

    #[test]
    fn python_non_method_sites_distinguish_three_static_call_forms() {
        let source = b"import os.path\n\ndef label(words: list[str]) -> str:\n    return \", \".join(words)\n\ndef location(root, name):\n    return os.path.join(root, name)\n\ndef chain(words):\n    out = []\n    def join(word):\n        out.append(word)\n    for word in words:\n        join(word)\n    return out\n";
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        let tree = parser::parse_source(source, LangId::Python).unwrap();
        let result = sites(
            tree.root_node(),
            source,
            &workspace,
            &workspace.join("labels.py"),
            &NamespaceCache::default(),
        );
        let mut found = Vec::new();
        let _: ControlFlow<()> = walk_preorder(tree.root_node(), Children::Named, |node, _| {
            if result.contains(&node.id()) {
                found.push(node.utf8_text(source).unwrap().to_owned());
            }
            ControlFlow::Continue(Walk::Descend)
        });
        assert_eq!(found, ["join", "join", "join"]);
    }

    #[test]
    fn python_non_method_sites_ignore_syntax_that_binds_other_names() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        for tail in [
            "def find(root: Optional[helper.Path]) -> list[str]: pass\n",
            "model.eval()\ntrain(vars=True)\n",
            "if (size := len(value)): pass\n",
            "match value:\n    case 0 | Point(x=[first, *_]): pass\n",
        ] {
            let source = format!("import helper\n{tail}helper.join(value)\n");
            let tree = parser::parse_source(source.as_bytes(), LangId::Python).unwrap();
            assert!(!tree.root_node().has_error(), "{source}");
            let result = sites(
                tree.root_node(),
                source.as_bytes(),
                &workspace,
                &workspace.join("caller.py"),
                &NamespaceCache::default(),
            );
            assert_eq!(result.len(), 1, "{source}");
        }
    }

    #[test]
    fn python_non_method_sites_keep_dynamic_or_shadowed_bindings_unproven() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        for source in [
            "import helper\nhelper = other\nhelper.join(value)\n",
            "import helper\nhelper.join = method\nhelper.join(value)\n",
            "import helper\nimport other as helper\nhelper.join(value)\n",
            "import helper\ndef use(helper):\n    return helper.join(value)\n",
            "def join(part):\n    return part\nimport join . helper\njoin(value)\n",
            "import helper\nfrom library import *\nhelper.join(value)\n",
            "import helper\nexec(code)\nhelper.join(value)\n",
            "import helper\nvalue: list[exec(code)]\nhelper.join(value)\n",
            "import helper\nvalue: list[globals()]\nhelper.join(value)\n",
            "import helper\n__builtins__[\"exec\"](code)\nhelper.join(value)\n",
            "import helper\nimport builtins as b\nb.exec(code)\nhelper.join(value)\n",
            "import helper\nexec code\nhelper.join(value)\n",
            "import helper\ndef first[helper](item): pass\nhelper.join(value)\n",
            "import helper\nif (helper := other): pass\nhelper.join(value)\n",
            "import helper\nvalue: list[(helper := other)]\nhelper.join(value)\n",
            "import helper\nmatch value:\n    case [*helper]: pass\nhelper.join(value)\n",
            "import sys\nsys.path.insert(0, \"src\")\nimport helper\nhelper.join(value)\n",
            "import sys as s\ns.path.append(\"src\")\nimport helper\nhelper.join(value)\n",
            "from sys import path as paths\npaths.insert(0, \"src\")\nimport helper\nhelper.join(value)\n",
            "import os\nos.chdir(\"src\")\nimport helper\nhelper.join(value)\n",
            "from os import chdir as move\nmove(\"src\")\nimport helper\nhelper.join(value)\n",
            "def use(join):\n    return join(value)\n",
            "def use(value):\n    def join(part):\n        return part\n    join = value.join\n    return join(value)\n",
            "def use(value):\n    def join(part):\n        return part\n    return value.join(1)\n",
            "def use(value):\n    def join(part):\n        return part\n    return relay(value).join(1)\n",
        ] {
            let tree = parser::parse_source(source.as_bytes(), LangId::Python).unwrap();
            assert!(!tree.root_node().has_error(), "{source}");
            assert!(
                sites(
                    tree.root_node(),
                    source.as_bytes(),
                    &workspace,
                    &workspace.join("caller.py"),
                    &NamespaceCache::default()
                )
                .is_empty(),
                "{source}"
            );
        }
    }

    #[test]
    fn python_non_method_sites_keep_local_modules_and_lookup_failures_unproven() {
        let source = b"import helper\nhelper.join(value)\n";
        let tree = parser::parse_source(source, LangId::Python).unwrap();
        for shadow in [
            "helper.py",
            "helper.pyi",
            "helper.pyc",
            "helper.pyo",
            "helper.pyd",
            "helper.cpython-315-x86_64-linux-gnu.so",
            "helper",
            "sitecustomize.py",
            "paths.pth",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let workspace = dir.path().canonicalize().unwrap();
            std::fs::write(workspace.join(shadow), "").unwrap();
            assert!(
                sites(
                    tree.root_node(),
                    source,
                    &workspace,
                    &workspace.join("caller.py"),
                    &NamespaceCache::default()
                )
                .is_empty(),
                "{shadow}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        assert!(
            sites(
                tree.root_node(),
                source,
                &workspace,
                &workspace.join("missing/caller.py"),
                &NamespaceCache::default()
            )
            .is_empty()
        );
        let oversized = vec![b' '; 1024 * 1024 + 1];
        assert!(
            sites(
                tree.root_node(),
                &oversized,
                &workspace,
                &workspace.join("caller.py"),
                &NamespaceCache::default()
            )
            .is_empty()
        );
    }

    #[test]
    fn python_non_method_node_kinds_exist() {
        let language = LangId::Python.ts_language();
        for kind in [
            "identifier",
            "lambda",
            "function_definition",
            "module",
            "block",
            "call",
            "import_statement",
            "aliased_import",
            "attribute",
            "string",
            "concatenated_string",
            "assignment",
            "expression_statement",
            "list",
            "for_in_clause",
        ] {
            assert!(
                tree_sitter::Query::new(&language, &format!("({kind}) @probe")).is_ok(),
                "{kind}"
            );
        }
    }
}
