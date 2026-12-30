//! impact 専用の、import した関数・モジュールの属性・同一ファイルの直下関数の束縛証明。
//! 解決できない参照は従来の判定に残す。

use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use tree_sitter::{Node, Point};
use unicode_normalization::UnicodeNormalization;

use crate::engine::parser;
use crate::engine::tree_walk::{Children, Walk, any_node, walk_preorder};
use crate::language::LangId;
use crate::models::impact::HunkInfo;

pub(super) mod aliases;
mod modules;
pub(super) mod non_method;
mod own_names;
pub(super) mod reexports;
pub(super) mod self_calls;

/// ワークスペースの外のモジュールの名前を指す参照の、定義元の代わり。どのファイルの経路とも一致しない。
const EXTERNAL_MODULE: &str = "<external module>";
/// ワークスペースの外から取り込んだ値の属性を指す参照の、定義元の代わり。値がモジュールとは限らず、
/// `current_app.send()` のように、ワークスペースのクラスのメソッドを呼びうる。
pub(super) const EXTERNAL_VALUE: &str = "<external value>";
/// `import` で辿るモジュールの深さの上限。これより長い属性の連なりはモジュールとして読まない。
const MAX_MODULE_DEPTH: usize = 32;

pub(crate) struct PythonImportIndex {
    /// 参照の識別子ごとの、定義元のファイル。
    owners: HashMap<usize, Arc<Path>>,
    non_method_sites: HashSet<usize>,
}

/// 1 回の impact 走査に閉じた証拠。別の問い合わせへ再利用しない。
#[derive(Default)]
pub(crate) struct PythonImportCache {
    workspace: OnceLock<Option<PathBuf>>,
    packages: Mutex<HashMap<PathBuf, bool>>,
    absolute_modules: Mutex<HashMap<String, Option<String>>>,
    owners: Mutex<HashMap<PathBuf, Option<HashSet<String>>>>,
    pub(crate) namespaces: non_method::NamespaceCache,
    pub(super) source_paths: OnceLock<Vec<Option<String>>>,
    /// 走査した Python ファイル。モジュールとしての最後の名前で引く。
    files: Option<HashMap<String, Vec<String>>>,
    /// ファイルごとの、モジュールの直下で束縛する名前。
    exports: Mutex<HashMap<String, Option<Arc<reexports::Exports>>>>,
    /// 別名の import ごとの、取り込みうる変更した関数。
    traced: Mutex<HashMap<reexports::AliasImport, Vec<(u32, u32)>>>,
    /// 差分のファイルごとの、[`Self::edits_class`]。
    class_edits: Mutex<HashMap<String, bool>>,
}

impl PythonImportCache {
    /// `files` は走査したワークスペースのファイル、`changed` は差分のファイルの経路
    /// ([`non_method::NamespaceCache::with_changed_files`])。
    pub(super) fn new<'a>(
        dir: &Path,
        files: &[PathBuf],
        changed: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        Self {
            files: Some(files_by_module(dir, files)),
            ..Self::with_changed_files(changed)
        }
    }

    /// 走査したファイルの一覧を渡さずに作る。別名の import の取り込み元は、一覧から探さない。
    pub(crate) fn with_changed_files<'a>(changed: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            namespaces: non_method::NamespaceCache::with_changed_files(changed),
            ..Self::default()
        }
    }

    /// 差分のファイル `path` の `hunks` が、クラスに触れているか。消した行は変更後のソースに残らないので、
    /// 前後の 1 行も見る。読めなければ、触れているとみなす。
    pub(super) fn edits_class(&self, dir: &str, path: &str, hunks: &[HunkInfo]) -> bool {
        let mut edits = self
            .class_edits
            .lock()
            .expect("Python class cache poisoned");
        *edits.entry(path.to_owned()).or_insert_with(|| {
            let source = parser::read_file(&camino::Utf8Path::new(dir).join(path)).ok();
            let Some(source) = source else {
                return true;
            };
            let Ok(tree) = parser::parse_source(&source, LangId::Python) else {
                return true;
            };
            any_node(tree.root_node(), Children::Named, |node| {
                let rows = node.start_position().row..=node.end_position().row;
                node.kind() == "class_definition"
                    && hunks.iter().any(|hunk| {
                        hunk.new_start.saturating_sub(2) <= *rows.end()
                            && *rows.start() <= hunk.new_start + hunk.new_count
                    })
            })
        })
    }

    pub(super) fn alias_source(&self, dir: &str, path: &str, module: &str) -> Option<String> {
        if !module.starts_with('.') {
            let mut modules = self
                .absolute_modules
                .lock()
                .expect("Python module cache poisoned");
            return modules
                .entry(module.to_owned())
                .or_insert_with(|| crate::commands::resolve_python_module(dir, module))
                .clone();
        }
        let workspace = self.workspace(dir)?;
        let mut packages = self.packages.lock().expect("Python package cache poisoned");
        let owner =
            resolve_relative_module(workspace, &workspace.join(path), module, &mut packages)?;
        Some(crate::git_support::normalize_workspace_separators(
            owner.strip_prefix(workspace).ok()?.to_str()?,
        ))
    }

    /// `path` に書いた `module` と経路の合うファイルが、ワークスペースにあるか。
    pub(super) fn has_module(&self, dir: &str, path: &str, module: &str) -> bool {
        !self.origin(dir, path, module, false).files.is_empty()
    }

    fn workspace(&self, dir: &str) -> Option<&PathBuf> {
        self.workspace
            .get_or_init(|| Path::new(dir).canonicalize().ok())
            .as_ref()
    }

    /// `names` と経路の合うワークスペースのファイルを列挙する。`names` は、相対 import なら root からの
    /// 経路、絶対 import なら末尾を表す。一覧が無ければ、同じフォルダと root と `src` だけを確かめる。
    fn files_named(
        &self,
        dir: &str,
        folder: &Path,
        names: &[PathBuf],
        relative: bool,
    ) -> Vec<String> {
        if let Some(files) = &self.files {
            return names
                .iter()
                .flat_map(|name| {
                    let same_name = files.get(module_name(name)).into_iter().flatten();
                    same_name.filter(move |file| {
                        let file = Path::new(file);
                        if relative {
                            file == name
                        } else {
                            file.ends_with(name)
                        }
                    })
                })
                .cloned()
                .collect();
        }
        let Some(workspace) = self.workspace(dir) else {
            return Vec::new();
        };
        let mut bases = vec![Path::new("")];
        if !relative {
            bases.extend([folder, Path::new("src")]);
            bases.dedup();
        }
        bases
            .iter()
            .flat_map(|base| names.iter().map(|name| base.join(name)))
            .filter(|file| {
                let path = workspace.join(file);
                path.canonicalize().is_ok_and(|real| real == path)
            })
            .filter_map(|file| {
                file.to_str()
                    .map(crate::git_support::normalize_workspace_separators)
            })
            .collect()
    }

    /// `path` の `from module import ...` が読みうるファイルを調べる。`changes_search_path` は、`path` が
    /// モジュールを探す場所を変えうるか。
    fn origin<'a>(
        &self,
        dir: &str,
        path: &'a str,
        module: &str,
        changes_search_path: bool,
    ) -> ModuleOrigin<'a> {
        let folder = Path::new(path).parent().unwrap_or(Path::new(""));
        let relative = module.starts_with('.');
        let names = module_files(folder, module);
        let source = self.alias_source(dir, path, module);
        let mut files = self.files_named(dir, folder, &names, relative);
        files.extend(source.clone().filter(|source| !files.contains(source)));
        // パッケージでないフォルダのファイルは、同じフォルダにあるモジュールを先に読む。
        let reads_neighbour = || {
            let beside = Path::new(dir).join(folder);
            files.iter().any(|file| {
                names
                    .iter()
                    .any(|name| folder.join(name) == Path::new(file))
            }) && matches!(beside.join("__init__.py").try_exists(), Ok(false))
                && module
                    .split_once('.')
                    .is_none_or(|(package, _)| beside.join(package).join("__init__.py").is_file())
        };
        let reads_another =
            !relative && !changes_search_path && (source.is_some() || reads_neighbour());
        ModuleOrigin {
            folder,
            relative,
            source,
            names,
            reads_another,
            files,
        }
    }
}

/// import に書いたモジュールが指しうるファイル。
struct ModuleOrigin<'a> {
    folder: &'a Path,
    relative: bool,
    /// 1 つに解決できたファイル。
    source: Option<String>,
    /// モジュールの経路。相対 import は root から、絶対 import は探す場所から数える。
    names: Vec<PathBuf>,
    /// 解決できたファイルか隣のファイルを読むと分かるか。
    reads_another: bool,
    /// 経路の合うワークスペースのファイル。
    files: Vec<String>,
}

impl ModuleOrigin<'_> {
    /// `file` を読みうるか。
    fn may_be(&self, file: &str) -> bool {
        let path = Path::new(file);
        self.source.as_deref() == Some(file)
            || self.names.iter().any(|name| {
                if self.relative {
                    return self.source.is_none() && path == name;
                }
                // スクリプトとして実行すると隣を、そうでなければ root か src を先に読む。
                let near = [self.folder, Path::new(""), Path::new("src")];
                path.ends_with(name)
                    && (!self.reads_another || near.iter().any(|base| base.join(name) == path))
            })
    }

    fn readable(&self) -> impl Iterator<Item = &String> {
        self.files.iter().filter(|file| self.may_be(file))
    }
}

/// Python のファイルを、モジュールとしての最後の名前で引けるようにする。
fn files_by_module(dir: &Path, files: &[PathBuf]) -> HashMap<String, Vec<String>> {
    let mut named: HashMap<String, Vec<String>> = HashMap::new();
    for file in files {
        if file.extension().is_some_and(|extension| extension == "py")
            && let Some(file) = file.strip_prefix(dir).ok().and_then(Path::to_str)
        {
            let file = crate::git_support::normalize_workspace_separators(file);
            let name = module_name(Path::new(&file)).to_owned();
            named.entry(name).or_default().push(file);
        }
    }
    named
}

/// モジュールとしての最後の名前 (`shop/rates.py` と `shop/rates/__init__.py` は `rates`)。
fn module_name(file: &Path) -> &str {
    let named = if file.ends_with("__init__.py") {
        file.parent().and_then(Path::file_name)
    } else {
        file.file_stem()
    };
    named.and_then(|name| name.to_str()).unwrap_or_default()
}

/// `module` が指しうる経路。相対 import は `folder` から数えて root からの経路にする。絶対 import は
/// 探す場所からの経路のままにする。パッケージの初期化子は確かめない。
fn module_files(folder: &Path, module: &str) -> Vec<PathBuf> {
    let name = module.trim_start_matches('.');
    let base = match module.len() - name.len() {
        0 => Path::new(""),
        dots => match folder.ancestors().nth(dots - 1) {
            Some(base) => base,
            None => return Vec::new(),
        },
    };
    if name.is_empty() {
        return vec![base.join("__init__.py")];
    }
    let base = base.join(name.replace('.', "/"));
    vec![base.with_extension("py"), base.join("__init__.py")]
}

/// ファイルが、モジュールを探す場所 (`sys.path`) を変えうるか。
pub(super) fn may_change_search_path(root: Node<'_>, source: &[u8]) -> bool {
    let text = |node: Node<'_>| node.utf8_text(source).unwrap_or_default();
    memchr::memmem::find(source, b"sys.path").is_some()
        || walk_preorder(root, Children::Named, |node, _| {
            let mut cursor = node.walk();
            if node.kind() == "import_from_statement"
                && node
                    .child_by_field_name("module_name")
                    .is_some_and(|module| text(module) == "sys")
                && node.named_children(&mut cursor).any(|name| {
                    name.kind() == "wildcard_import"
                        || text(name.child_by_field_name("name").unwrap_or(name)) == "path"
                })
            {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(Walk::Descend)
        })
        .is_break()
}

impl PythonImportIndex {
    pub(crate) fn build(
        mut root: Node<'_>,
        source: &[u8],
        dir: &str,
        path: &str,
        changed_names: &HashMap<String, usize>,
        cache: &PythonImportCache,
        allow_local_functions: bool,
    ) -> Option<Self> {
        while let Some(parent) = root.parent() {
            root = parent;
        }
        if root.has_error() {
            return None;
        }
        let workspace = cache
            .workspace
            .get_or_init(|| Path::new(dir).canonicalize().ok())
            .as_ref()?;
        let ref_path = workspace.join(path);
        let import_roots = non_method::ImportRoots::new(workspace, &ref_path, &cache.namespaces);
        let non_method_sites = if allow_local_functions {
            non_method::sites(root, source, &import_roots, |name| {
                changed_names.contains_key(name)
            })
        } else {
            HashSet::new()
        };
        let bindings =
            TopLevelBindings::collect(root, source, changed_names, allow_local_functions);
        let owners = (!bindings.names.is_empty())
            .then(|| {
                Usage::scan(
                    root,
                    source,
                    changed_names,
                    &bindings,
                    allow_local_functions,
                )
            })
            .flatten()
            .map(|usage| {
                FileProof {
                    root,
                    source,
                    dir,
                    workspace,
                    path: &ref_path,
                    import_roots: &import_roots,
                    cache,
                    bindings,
                    lookup_is_dynamic: OnceCell::new(),
                    may_replace_modules: OnceCell::new(),
                }
                .owners(&usage, changed_names)
            })
            .unwrap_or_default();
        Some(Self {
            owners,
            non_method_sites,
        })
    }

    pub(crate) fn is_non_method_site(&self, node: Node<'_>) -> bool {
        self.non_method_sites.contains(&node.id())
    }

    /// `names` と同じ名前の識別子のうち、`root` のファイル自身の変数か呼び出しの引数の名前で、ほかの
    /// ファイルの関数を指さない位置。
    pub(crate) fn own_names(
        root: Node<'_>,
        source: &[u8],
        names: &HashMap<String, usize>,
    ) -> HashSet<Point> {
        own_names::sites(root, source, names)
    }

    /// `path` のファイルに書いた `from module import name` (`imports` の 1 つずつ) が取り込む関数の、定義元の
    /// ファイル。ワークスペースの外のものなら、どのファイルとも一致しない経路 ([`EXTERNAL_MODULE`])。決められなければ
    /// `None`。
    pub(crate) fn imported_owners(
        root: Node<'_>,
        source: &[u8],
        dir: &str,
        path: &str,
        imports: &[(&str, &str)],
        cache: &PythonImportCache,
    ) -> Vec<Option<Arc<Path>>> {
        let Some(workspace) = cache.workspace(dir) else {
            return vec![None; imports.len()];
        };
        let path = workspace.join(path);
        let import_roots = non_method::ImportRoots::new(workspace, &path, &cache.namespaces);
        let proof = FileProof {
            root,
            source,
            dir,
            workspace,
            path: &path,
            import_roots: &import_roots,
            cache,
            bindings: TopLevelBindings::default(),
            lookup_is_dynamic: OnceCell::new(),
            may_replace_modules: OnceCell::new(),
        };
        let owner =
            |&(module, name): &_| proof.function_owner(&Origin::Member { module, name }, name);
        imports.iter().map(owner).collect()
    }

    /// `build` に渡した木の参照 `node` が指す関数の、定義元のファイル。ワークスペースの外のものなら、どのファイルとも
    /// 一致しない経路 ([`EXTERNAL_MODULE`]・[`EXTERNAL_VALUE`])。
    pub(crate) fn owner(&self, node: Node<'_>, _source: &[u8]) -> Option<&Path> {
        self.owners.get(&node.id()).map(AsRef::as_ref)
    }
}

/// 束縛の出所。
#[derive(PartialEq)]
enum Origin<'a> {
    /// 同じファイルの直下の関数。
    Function,
    /// `from module import name`。
    Member { module: &'a str, name: &'a str },
    /// `import module as x`。`import a.b` が束縛するのは `a`。
    Module(&'a str),
}

impl<'a> Origin<'a> {
    /// import 文の項目 `item` が束縛する名前と、その出所。
    fn of_import(statement: Node<'_>, item: Node<'_>, source: &'a [u8]) -> Option<(&'a str, Self)> {
        let text = |node: Node<'_>| node.utf8_text(source).ok();
        let local = text(bound_name(item)?)?;
        let alias = item.child_by_field_name("alias");
        let imported = if alias.is_some() {
            item.child_by_field_name("name")?
        } else {
            item
        };
        let origin = if statement.kind() == "import_from_statement" {
            Self::Member {
                module: text(statement.child_by_field_name("module_name")?)?,
                name: text(imported)?,
            }
        } else if alias.is_some() {
            Self::Module(text(imported)?)
        } else {
            Self::Module(local)
        };
        Some((local, origin))
    }

    /// 束縛した値から属性 `rest` を辿った先を、モジュールとして読むときの名前。
    fn module(&self, rest: &[&str]) -> Option<String> {
        let mut path = match self {
            Self::Function => return None,
            Self::Member { module, name } if module.ends_with('.') => format!("{module}{name}"),
            Self::Member { module, name } => format!("{module}.{name}"),
            Self::Module(module) => (*module).to_owned(),
        };
        for name in rest {
            path.push('.');
            path.push_str(name);
        }
        Some(path)
    }
}

/// import 文の項目が束縛する変数。`import a.b` は `a`、`import a.b as c` と `from m import a as c` は `c`。
fn bound_name(item: Node<'_>) -> Option<Node<'_>> {
    item.child_by_field_name("alias")
        .or_else(|| item.named_child(0))
}

struct Binding<'a> {
    origin: Origin<'a>,
    after: usize,
}

/// モジュール直下の無条件の文による束縛。
#[derive(Default)]
struct TopLevelBindings<'a> {
    names: HashMap<Cow<'a, str>, Vec<Binding<'a>>>,
    /// ここで数えた、宣言の名前と import の項目。
    counted: HashSet<usize>,
}

impl<'a> TopLevelBindings<'a> {
    fn collect(
        root: Node<'_>,
        source: &'a [u8],
        changed_names: &HashMap<String, usize>,
        allow_local_functions: bool,
    ) -> Self {
        let mut found = Self::default();
        let mut cursor = root.walk();
        for statement in root.named_children(&mut cursor) {
            match statement.kind() {
                "function_definition" if allow_local_functions => {
                    if let Some(name) = statement.child_by_field_name("name")
                        && let Ok(text) = name.utf8_text(source)
                        && changed_names.contains_key(text)
                    {
                        found.add(text, Origin::Function, name, statement);
                    }
                }
                "import_statement" | "import_from_statement" => {
                    let mut items = statement.walk();
                    for item in statement.children_by_field_name("name", &mut items) {
                        let Some((name, origin)) = Origin::of_import(statement, item, source)
                        else {
                            continue;
                        };
                        let relative = matches!(&origin, Origin::Member { module, .. } if module.starts_with('.'));
                        if allow_local_functions || relative {
                            found.add(name, origin, item, statement);
                        }
                    }
                }
                _ => {}
            }
        }
        found
    }

    fn add(&mut self, name: &'a str, origin: Origin<'a>, node: Node<'_>, statement: Node<'_>) {
        self.counted.insert(node.id());
        let bindings = self.names.entry(normalized(name)).or_default();
        // `import shop.receipt` と `import shop.ledger` は、どちらも同じ `shop` を束縛する。
        let same_module = matches!(origin, Origin::Module(_))
            && bindings.iter().any(|binding| binding.origin == origin);
        if !same_module {
            bindings.push(Binding {
                origin,
                after: statement.end_byte(),
            });
        }
    }
}

/// 参照のファイルの中での、名前の現れ方。
#[derive(Default)]
struct Usage<'tree> {
    /// 直下の無条件の文のほかで束縛し直しうる名前。
    blocked: HashSet<String>,
    /// 束縛を証明できる位置にある、変更した名前の変数。
    names: Vec<Node<'tree>>,
    /// 束縛を証明できる位置にある、import した名前から変更した名前まで点でつないだ属性
    /// (`shop.receipt.total`)。
    members: Vec<Node<'tree>>,
    /// 値として使う (渡す・代入する・代入先になる) 変数か、変数から点でつないだ属性。
    values: Vec<Node<'tree>>,
    imports: Vec<Node<'tree>>,
}

impl<'tree> Usage<'tree> {
    fn scan(
        root: Node<'tree>,
        source: &[u8],
        changed_names: &HashMap<String, usize>,
        bindings: &TopLevelBindings<'_>,
        with_modules: bool,
    ) -> Option<Self> {
        let mut usage = Self::default();
        let text = |node: Node<'_>| node.utf8_text(source).unwrap_or_default();
        let is_imported = |node: Node<'_>| bindings.names.contains_key(&*normalized(text(node)));
        usage.blocked = scan_names(root, source, &bindings.counted, |node, place| {
            // クラスの中の `__x` は別の名前に変換されるので、書いた綴りで照合できない。
            let provable = |names: &[Node<'_>]| {
                place.provable
                    && !(place.in_class
                        && names
                            .iter()
                            .any(|name| crate::commands::python_mangling_sensitive(text(*name))))
            };
            match node.kind() {
                "identifier" if !matches!(place.role, Role::Label | Role::Import) => {
                    if changed_names.contains_key(text(node)) && provable(&[node]) {
                        usage.names.push(node);
                    }
                    if with_modules && place.role == Role::Value && is_imported(node) {
                        usage.values.push(node);
                    }
                }
                "attribute" if with_modules && place.role != Role::Receiver => {
                    let Some(names) = dotted_names(node) else {
                        return;
                    };
                    let changed = names[1..]
                        .iter()
                        .any(|name| changed_names.contains_key(text(*name)));
                    if changed && is_imported(names[0]) && provable(&names) {
                        usage.members.push(node);
                    }
                    if place.role == Role::Value {
                        usage.values.push(node);
                    }
                }
                "import_statement" | "import_from_statement" if with_modules => {
                    usage.imports.push(node);
                }
                _ => {}
            }
        })?;
        Some(usage)
    }
}

/// 点でつないだ名前の識別子。`shop.receipt.total` なら `shop`・`receipt`・`total`。
fn dotted_names(node: Node<'_>) -> Option<Vec<Node<'_>>> {
    let mut names = Vec::new();
    let mut current = node;
    while current.kind() == "attribute" {
        names.push(current.child_by_field_name("attribute")?);
        current = current.child_by_field_name("object")?;
    }
    names.push(current);
    names.reverse();
    (current.kind() == "identifier").then_some(names)
}

/// 参照のファイル 1 つ分の、参照から定義元のファイルへの証明。
struct FileProof<'a> {
    root: Node<'a>,
    source: &'a [u8],
    dir: &'a str,
    workspace: &'a Path,
    path: &'a Path,
    import_roots: &'a non_method::ImportRoots<'a>,
    cache: &'a PythonImportCache,
    bindings: TopLevelBindings<'a>,
    lookup_is_dynamic: OnceCell<bool>,
    may_replace_modules: OnceCell<bool>,
}

impl<'a> FileProof<'a> {
    fn owners(
        &self,
        usage: &Usage<'_>,
        changed_names: &HashMap<String, usize>,
    ) -> HashMap<usize, Arc<Path>> {
        let mut owners = HashMap::new();
        let mut functions = HashMap::new();
        for &node in &usage.names {
            let name = self.text(node);
            let Some(binding) = self.binding(node, name, &usage.blocked) else {
                continue;
            };
            let owner = functions
                .entry(name)
                .or_insert_with(|| self.function_owner(&binding.origin, name));
            owners.extend(owner.clone().map(|owner| (node.id(), owner)));
        }
        if usage.members.is_empty() {
            return owners;
        }
        let exposed = self.exposed_modules(usage);
        let imported = self.imported_modules(usage);
        let mut members = HashMap::new();
        for names in usage.members.iter().filter_map(|node| dotted_names(*node)) {
            let texts: Vec<_> = names.iter().map(|name| self.text(*name)).collect();
            let Some(binding) = self
                .binding(names[0], texts[0], &usage.blocked)
                .filter(|_| !self.is_submodule_variable(texts[0]))
            else {
                continue;
            };
            for (index, name) in texts.iter().enumerate().take(MAX_MODULE_DEPTH).skip(1) {
                if !changed_names.contains_key(*name) {
                    continue;
                }
                let Some(module) = binding.origin.module(&texts[1..index]) else {
                    continue;
                };
                let owner = members
                    .entry((module, *name))
                    .or_insert_with_key(|(module, name)| {
                        self.member_owner(module, name, &exposed, &imported)
                    });
                owners.extend(owner.clone().map(|owner| (names[index].id(), owner)));
            }
        }
        owners
    }

    /// 属性として読んだ `module.name` の定義元。`exposed` はこのファイルで属性を書き換えられうるモジュール、
    /// `imported` は [`Self::imported_modules`]。
    fn member_owner(
        &self,
        module: &str,
        name: &str,
        exposed: &HashSet<String>,
        imported: &HashSet<&str>,
    ) -> Option<Arc<Path>> {
        if let Some(owner) = self.resolve(module) {
            return (!self.is_exposed(&owner, exposed) && self.defines(&owner, name))
                .then_some(owner);
        }
        if is_exposed_name(module, exposed) || !self.is_external(module, name) {
            return None;
        }
        // `import os` で読める `os.path` は、標準ライブラリのモジュール。
        let is_module = imported.contains(module) || module == "os.path";
        let owner = if is_module {
            EXTERNAL_MODULE
        } else {
            EXTERNAL_VALUE
        };
        Some(Path::new(owner).into())
    }

    /// `import` 文に書いたモジュールと、その途中のパッケージ。
    fn imported_modules(&self, usage: &Usage<'_>) -> HashSet<&'a str> {
        let mut modules = HashSet::new();
        for statement in &usage.imports {
            if statement.kind() != "import_statement" {
                continue;
            }
            let mut items = statement.walk();
            for item in statement.children_by_field_name("name", &mut items) {
                let module = self.text(item.child_by_field_name("name").unwrap_or(item));
                modules.insert(module);
                modules.extend(module.match_indices('.').map(|(end, _)| &module[..end]));
            }
        }
        modules
    }

    fn text(&self, node: Node<'_>) -> &'a str {
        node.utf8_text(self.source).unwrap_or_default()
    }

    /// 参照 `node` より前にあり、変数 `name` を束縛するただ 1 つの文。
    fn binding(
        &self,
        node: Node<'_>,
        name: &str,
        blocked: &HashSet<String>,
    ) -> Option<&Binding<'a>> {
        let name = normalized(name);
        match self.bindings.names.get(&*name)?.as_slice() {
            [binding] if binding.after <= node.start_byte() && !blocked.contains(&*name) => {
                Some(binding)
            }
            _ => None,
        }
    }

    /// パッケージの初期化子の変数 `name` が、同名の子のモジュールの import で束縛し直されうるか。
    fn is_submodule_variable(&self, name: &str) -> bool {
        self.path.ends_with("__init__.py")
            && self.path.parent().is_none_or(|directory| {
                self.cache.namespaces.modules.has_submodule(
                    self.dir,
                    self.workspace,
                    directory,
                    &normalized(name),
                )
            })
    }

    /// `origin` で束縛した関数 `name` の定義元。別名のデータフローは証明しない。
    fn function_owner(&self, origin: &Origin<'_>, name: &str) -> Option<Arc<Path>> {
        match origin {
            Origin::Function => self.path.canonicalize().ok().map(Arc::from),
            Origin::Member {
                module,
                name: imported,
            } if *imported == name => match self.resolve(module) {
                Some(owner) => self.defines(&owner, name).then_some(owner),
                None => self
                    .is_external(module, name)
                    .then(|| Path::new(EXTERNAL_MODULE).into()),
            },
            _ => None,
        }
    }

    /// `module` の `name` が、ワークスペースの外のものと証明できるか。ワークスペースのどこにも候補が無いことを
    /// 求めるので、このファイルが `sys.path` に何を足しても結果は変わらない。
    fn is_external(&self, module: &str, name: &str) -> bool {
        self.import_roots.proves_absent(module, name)
            && !*self.may_replace_modules.get_or_init(|| {
                crate::commands::python_modules_may_be_replaced(self.root, self.source)
            })
    }

    /// `owner` が、無装飾の関数 `name` を直下で 1 回だけ定義しているか。
    fn defines(&self, owner: &Path, name: &str) -> bool {
        self.cache
            .owners
            .lock()
            .expect("Python owner cache poisoned")
            .entry(owner.to_owned())
            .or_insert_with(|| direct_function_names(owner))
            .as_ref()
            .is_some_and(|names| names.contains(name))
    }

    /// import に書いた `module` が読むファイル。
    fn resolve(&self, module: &str) -> Option<Arc<Path>> {
        let packages = || {
            self.cache
                .packages
                .lock()
                .expect("Python package cache poisoned")
        };
        let owner = if module.starts_with('.') {
            resolve_relative_module(self.workspace, self.path, module, &mut packages())
                .filter(|owner| !self.hides_rival(owner))?
        } else {
            let dynamic = self.lookup_is_dynamic.get_or_init(|| {
                crate::commands::python_module_lookup_is_dynamic(self.root, self.source)
            });
            if *dynamic {
                return None;
            }
            self.cache.namespaces.modules.resolve(
                self.dir,
                self.workspace,
                self.path.parent()?,
                module,
                |package| package_is_inert(package, &mut packages()),
            )?
        };
        Some(owner.into())
    }

    /// index の写しが書き出さなかった symlink や submodule に、`owner` と同じ名前のモジュールがありうるか。
    fn hides_rival(&self, owner: &Path) -> bool {
        let module = owner.with_extension("");
        let rival = match module.parent() {
            Some(package) if module.ends_with("__init__") => package.with_extension("py"),
            _ => module.join("__init__.py"),
        };
        let view = crate::git_support::tree_view(Path::new(self.dir));
        rival
            .strip_prefix(self.workspace)
            .map_or(true, |rival| view.hides(rival))
    }

    /// このファイルの中で属性を書き換えられうるモジュールの名前。値として使ったものと、代入先に現れる名前や
    /// 直下の無条件の文のほかで import した名前が指すもの。
    fn exposed_modules(&self, usage: &Usage<'_>) -> HashSet<String> {
        let mut imports: HashMap<_, Vec<_>> = HashMap::new();
        for statement in &usage.imports {
            let mut items = statement.walk();
            for item in statement.children_by_field_name("name", &mut items) {
                if let Some((name, origin)) = Origin::of_import(*statement, item, self.source) {
                    imports.entry(normalized(name)).or_default().push(origin);
                }
            }
        }
        let modules = |name: &str, rest: &[&str]| -> Vec<String> {
            imports
                .get(&*normalized(name))
                .into_iter()
                .flatten()
                .filter_map(|origin| origin.module(rest))
                .collect()
        };
        let mut exposed: HashSet<_> = usage
            .blocked
            .iter()
            .flat_map(|name| modules(name, &[]))
            .collect();
        for names in usage.values.iter().filter_map(|node| dotted_names(*node)) {
            let texts: Vec<_> = names.iter().map(|name| self.text(*name)).collect();
            // 代入先に現れる名前なら、途中の値の属性へ代入しているかもしれない。
            let first = if usage.blocked.contains(&*normalized(texts[0])) {
                1
            } else {
                texts.len()
            };
            for end in (first..=texts.len()).take(MAX_MODULE_DEPTH) {
                exposed.extend(modules(texts[0], &texts[1..end]));
            }
        }
        exposed
    }

    /// `exposed` のどれかを通して、`owner` のモジュールの属性を書き換えられうるか。
    fn is_exposed(&self, owner: &Path, exposed: &HashSet<String>) -> bool {
        fn names(path: &Path) -> Vec<&str> {
            path.iter()
                .map(|name| name.to_str().unwrap_or_default())
                .collect()
        }
        let owner = owner.with_extension("");
        let (Ok(owner), Ok(path)) = (
            owner.strip_prefix(self.workspace),
            self.path.strip_prefix(self.workspace),
        ) else {
            return true;
        };
        let mut module = names(owner);
        module.pop_if(|name| *name == "__init__");
        let mut directory = names(path);
        directory.pop();
        exposed.iter().any(|exposed| {
            let suffix = exposed.trim_start_matches('.');
            let dots = exposed.len() - suffix.len();
            // 空白や全角の綴りが混ざる名前は、同じモジュールかを照合できない。
            if !suffix
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.'))
                || dots > directory.len() + 1
            {
                return true;
            }
            let package = match dots {
                0 => &[],
                dots => &directory[..directory.len() + 1 - dots],
            };
            let path: Vec<_> = package.iter().copied().chain(suffix.split('.')).collect();
            let is_itself_or_parent = (1..=module.len()).any(|end| module[..end].ends_with(&path));
            // `report.receipt` のような、別のモジュールの名前空間にある同じ名前は、同じモジュールを指しうる。
            // このモジュールの中の同じ名前は違う。
            let is_same_named =
                path.last() == module.last() && !module.ends_with(&path[..path.len() - 1]);
            is_itself_or_parent || is_same_named
        })
    }
}

/// `exposed` のどれかを通して、ワークスペースの外の `module` の属性を書き換えられうるか。
fn is_exposed_name(module: &str, exposed: &HashSet<String>) -> bool {
    let last = module.rsplit('.').next();
    exposed.iter().any(|exposed| {
        // 空白や全角の綴りが混ざる名前は、同じモジュールかを照合できない。
        !exposed
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.'))
            || exposed.rsplit('.').next() == last
            || module
                .strip_prefix(exposed.as_str())
                .is_some_and(|rest| rest.starts_with('.'))
    })
}

fn resolve_relative_module(
    workspace: &Path,
    ref_path: &Path,
    module: &str,
    packages: &mut HashMap<PathBuf, bool>,
) -> Option<PathBuf> {
    let dots = module.bytes().take_while(|byte| *byte == b'.').count();
    if dots == 0 {
        return None;
    }
    let mut base = ref_path.parent()?.to_path_buf();
    for level in 0..dots {
        // namespace package や workspace 外の package の名前解決は証明しない。
        if !base.starts_with(workspace) || !package_is_inert(&base, packages) {
            return None;
        }
        if level + 1 < dots {
            base = base.parent()?.to_path_buf();
        }
    }
    let suffix = &module[dots..];
    if !suffix.is_empty() {
        let parts: Vec<_> = suffix.split('.').collect();
        for (index, part) in parts.iter().enumerate() {
            if part.is_empty() || part.contains(['/', '\\']) {
                return None;
            }
            base.push(part);
            if index + 1 < parts.len() && !package_is_inert(&base, packages) {
                return None;
            }
        }
    }
    let package = base.join("__init__.py");
    let module_file = base.with_extension("py");
    let owner = match (module_file.try_exists().ok()?, package.try_exists().ok()?) {
        (true, false) if !suffix.is_empty() => module_file,
        (false, true) => package,
        _ => return None,
    };
    let owner = owner.canonicalize().ok()?;
    owner.starts_with(workspace).then_some(owner)
}

/// 初期化による __path__ の変更や循環 import を証明の外に残す。
fn package_is_inert(path: &Path, packages: &mut HashMap<PathBuf, bool>) -> bool {
    *packages.entry(path.to_owned()).or_insert_with(|| {
        let init = path.join("__init__.py");
        let Some(source) =
            camino::Utf8Path::from_path(&init).and_then(|path| parser::read_file(path).ok())
        else {
            return false;
        };
        let Ok(tree) = parser::parse_source(&source, LangId::Python) else {
            return false;
        };
        let root = tree.root_node();
        let mut cursor = root.walk();
        !root.has_error()
            && root.named_children(&mut cursor).all(|node| {
                matches!(node.kind(), "comment" | "pass_statement")
                    || (node.kind() == "expression_statement"
                        && node.named_child_count() == 1
                        && node.named_child(0).is_some_and(|child| {
                            child.kind() == "string"
                                && child
                                    .utf8_text(&source)
                                    .ok()
                                    .is_some_and(|text| text.starts_with(['\'', '"']))
                        }))
            })
    })
}

fn direct_function_names(path: &Path) -> Option<HashSet<String>> {
    let source = parser::read_file(camino::Utf8Path::from_path(path)?).ok()?;
    let tree = parser::parse_source(&source, LangId::Python).ok()?;
    direct_function_names_in_source(tree.root_node(), &source)
}

pub(super) fn direct_function_names_in_source(
    root: Node<'_>,
    source: &[u8],
) -> Option<HashSet<String>> {
    let mut definitions = HashMap::new();
    let mut ignored = HashSet::new();
    let mut cursor = root.walk();
    for node in root.named_children(&mut cursor) {
        // decorator や条件付き定義は実体が別関数になる可能性がある。
        if node.kind() == "function_definition" {
            let name = node.child_by_field_name("name")?;
            let text = name.utf8_text(source).ok()?;
            *definitions.entry(text.to_owned()).or_insert(0usize) += 1;
            ignored.insert(name.id());
        }
    }
    let blocked = blocked_names(root, source, &ignored)?;
    Some(
        definitions
            .into_iter()
            .filter_map(|(name, count)| {
                (count == 1 && !blocked.contains(&*normalized(&name))).then_some(name)
            })
            .collect(),
    )
}

pub(super) fn attribute_is_plain_write(node: Node<'_>) -> bool {
    let Some(attribute) = node.parent().filter(|parent| parent.kind() == "attribute") else {
        return false;
    };
    attribute
        .child_by_field_name("attribute")
        .is_some_and(|field| field.id() == node.id())
        && attribute.parent().is_some_and(|parent| {
            parent.kind() == "assignment"
                && parent
                    .child_by_field_name("left")
                    .is_some_and(|left| left.id() == attribute.id())
        })
}

/// Python は識別子を NFKC に正規化して名前を引く。
fn normalized(name: &str) -> Cow<'_, str> {
    if name.is_ascii() {
        name.into()
    } else {
        name.nfkc().collect::<String>().into()
    }
}

fn collect_names(
    node: Node<'_>,
    source: &[u8],
    ignored: &HashSet<usize>,
    names: &mut HashSet<String>,
) {
    let mut pending = vec![node];
    while let Some(node) = pending.pop() {
        // 引数の注釈は名前を束縛しない。注釈の中の代入式は blocked_names の走査で拾う。
        if ignored.contains(&node.id()) || node.kind() == "type" {
            continue;
        }
        if node.kind() == "identifier" {
            if let Ok(name) = node.utf8_text(source) {
                names.insert(normalized(name).into_owned());
            }
        } else {
            // 引数の既定値も、名前を読むだけで束縛しない。
            let default_value =
                matches!(node.kind(), "default_parameter" | "typed_default_parameter")
                    .then(|| node.child_by_field_name("value"))
                    .flatten();
            let mut cursor = node.walk();
            pending.extend(
                node.named_children(&mut cursor)
                    .filter(|child| Some(*child) != default_value),
            );
        }
    }
}

/// 名前の役割。
#[derive(Clone, Copy, PartialEq)]
enum Role {
    /// 値として使う。
    Value,
    /// 呼び出す関数。
    Callee,
    /// 属性を読む受け手。
    Receiver,
    /// 属性・キーワード引数・宣言の名前。変数を参照しない。
    Label,
    /// import 文の中。
    Import,
}

/// 走査で子へ引き継ぐ、ノードの位置。
#[derive(Clone, Copy)]
struct Place {
    role: Role,
    /// 直下の束縛を読むと証明できる位置か。型の位置・import 文の中・クラスの本体で直に評価する位置は
    /// 証明しない。クラスの本体の名前空間は、メタクラスが用意しうる。
    provable: bool,
    /// クラスの本体の中 (メソッドの中を含む) か。
    in_class: bool,
}

/// scope をまたぐ同名再束縛を見落とさないよう、木全体で保守的に無効化する。
/// 返す名前は NFKC に正規化してある。
fn blocked_names(
    root: Node<'_>,
    source: &[u8],
    ignored: &HashSet<usize>,
) -> Option<HashSet<String>> {
    scan_names(root, source, ignored, |_, _| {})
}

/// [`blocked_names`] と同じ走査で、訪れたノードをその位置とともに `visit` へ渡す。
fn scan_names<'tree>(
    root: Node<'tree>,
    source: &[u8],
    ignored: &HashSet<usize>,
    mut visit: impl FnMut(Node<'tree>, Place),
) -> Option<HashSet<String>> {
    if root.has_error() {
        return None;
    }
    let mut blocked = HashSet::new();
    // 属性・キーワード引数・宣言の名前 (label) の `exec` などは変数を参照しない。ただし、組み込みの
    // モジュールを取り出せるファイルでは、`b.exec(...)` が組み込み関数を指しうる。
    let mut has_builtin_label = false;
    let mut reaches_builtins_module = false;
    let mut pending = vec![(
        root,
        Place {
            role: Role::Value,
            provable: true,
            in_class: false,
        },
    )];
    while let Some((node, place)) = pending.pop() {
        if node.is_missing()
            || matches!(
                node.kind(),
                "wildcard_import" | "type_alias_statement" | "exec_statement"
            )
        {
            return None;
        }
        match node.kind() {
            "identifier" => match &*normalized(node.utf8_text(source).unwrap_or_default()) {
                "exec" | "eval" | "globals" | "locals" | "vars" if place.role == Role::Label => {
                    has_builtin_label = true;
                }
                "builtins" | "__builtin__" | "import_module" => reaches_builtins_module = true,
                "__path__" | "__package__" | "__getattr__" | "__dict__" | "__setattr__"
                | "f_globals" | "__globals__" | "f_locals" | "modules" | "__class__"
                | "__getattribute__" | "__spec__" | "exec" | "eval" | "globals" | "locals"
                | "vars" | "setattr" | "__import__" | "__builtins__" => return None,
                _ => {}
            },
            "import_statement" | "import_from_statement" => {
                let mut cursor = node.walk();
                for name in node
                    .children_by_field_name("name", &mut cursor)
                    .filter(|item| !ignored.contains(&item.id()))
                    .filter_map(bound_name)
                {
                    collect_names(name, source, ignored, &mut blocked);
                }
            }
            "assignment" | "augmented_assignment" | "for_statement" | "for_in_clause" => {
                if let Some(left) = node.child_by_field_name("left") {
                    collect_names(left, source, ignored, &mut blocked);
                }
            }
            "as_pattern" => {
                if let Some(alias) = node.child_by_field_name("alias") {
                    collect_names(alias, source, ignored, &mut blocked);
                }
            }
            // Python 2 の `except Error, name:`。
            "except_clause" => {
                let mut cursor = node.walk();
                for name in node.children_by_field_name("value", &mut cursor).skip(1) {
                    collect_names(name, source, ignored, &mut blocked);
                }
            }
            // パターンの中の as は alias フィールドを持たないので、捕捉に限らず名前を全部集める。
            "case_clause" => {
                let mut cursor = node.walk();
                for pattern in node.named_children(&mut cursor) {
                    if pattern.kind() == "case_pattern" {
                        collect_names(pattern, source, ignored, &mut blocked);
                    }
                }
            }
            // PEP 695 の型引数の宣言は独自の scope に名前を束縛する。
            "function_definition" | "class_definition"
                if node.child_by_field_name("type_parameters").is_some() =>
            {
                return None;
            }
            "function_definition" | "class_definition" | "named_expression" => {
                if let Some(name) = node.child_by_field_name("name") {
                    collect_names(name, source, ignored, &mut blocked);
                }
            }
            "parameters" | "lambda_parameters" | "global_statement" | "nonlocal_statement"
            | "delete_statement" => collect_names(node, source, ignored, &mut blocked),
            _ => {}
        }
        visit(node, place);
        let field = |name: &str| node.child_by_field_name(name);
        let (label, receiver, callee, body) = match node.kind() {
            "attribute" => (field("attribute"), field("object"), None, None),
            "call" => (None, None, field("function"), None),
            "keyword_argument" => (field("name"), None, None, None),
            "function_definition" | "class_definition" => {
                (field("name"), None, None, field("body"))
            }
            "lambda" => (None, None, None, field("body")),
            _ => (None, None, None, None),
        };
        let in_import = place.role == Role::Import
            || matches!(
                node.kind(),
                "import_statement" | "import_from_statement" | "future_import_statement"
            );
        let is_class = node.kind() == "class_definition";
        let mut cursor = node.walk();
        pending.extend(node.named_children(&mut cursor).map(|child| {
            let is = |field: Option<Node<'_>>| field == Some(child);
            let role = if in_import {
                Role::Import
            } else if is(label) {
                Role::Label
            } else if is(receiver) {
                Role::Receiver
            } else if is(callee) {
                Role::Callee
            } else {
                Role::Value
            };
            let provable = if is(body) {
                !is_class
            } else {
                place.provable && !in_import && node.kind() != "type"
            };
            (
                child,
                Place {
                    role,
                    provable,
                    in_class: place.in_class || is_class && is(body),
                },
            )
        }));
    }
    if blocked.contains("__name__") || (has_builtin_label && reaches_builtins_module) {
        return None;
    }
    Some(blocked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("pkg/nested")).unwrap();
        std::fs::write(dir.path().join("pkg/__init__.py"), "").unwrap();
        std::fs::write(
            dir.path().join("pkg/nested/__init__.py"),
            "\"\"\"Package.\"\"\"\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("pkg/cli.py"), "def main():\n    return 0\n").unwrap();
        dir
    }

    fn last_owner(source: &str, dir: &Path, path: &str) -> Option<PathBuf> {
        last_owner_of("main", source, dir, path, true)
    }

    /// `path` に置いた `source` で、最後に現れる識別子 `name` の定義元。
    fn last_owner_of(
        name: &str,
        source: &str,
        dir: &Path,
        path: &str,
        allow_local_functions: bool,
    ) -> Option<PathBuf> {
        let tree = parser::parse_source(source.as_bytes(), LangId::Python).unwrap();
        let root = tree.root_node();
        let cache = PythonImportCache::default();
        let changed_names = HashMap::from([(name.to_owned(), 0)]);
        let index = PythonImportIndex::build(
            root,
            source.as_bytes(),
            dir.to_str().unwrap(),
            path,
            &changed_names,
            &cache,
            allow_local_functions,
        )?;
        let mut pending = vec![root];
        let mut last = None;
        while let Some(node) = pending.pop() {
            if node.kind() == "identifier"
                && node.utf8_text(source.as_bytes()).unwrap() == name
                && last.is_none_or(|previous: Node<'_>| previous.start_byte() < node.start_byte())
            {
                last = Some(node);
            }
            let mut cursor = node.walk();
            pending.extend(node.named_children(&mut cursor));
        }
        index.owner(last?, source.as_bytes()).map(Path::to_path_buf)
    }

    #[test]
    fn relative_import_proof_checks_scope_and_usage_boundaries() {
        let dir = fixture();
        let owner = dir.path().join("pkg/cli.py").canonicalize().unwrap();
        for source in [
            "from .cli import main\nmain()\n",
            "from .cli import (main,)\ndef run():\n    return main()\n",
            "from .cli import main\ncallback = main\n",
            "from .cli import main\nresult = lambda: main()\n",
            "from .cli import main\nresult = [main() for item in items]\n",
            "from .cli import main\nresult = {item: main() for item in items if main()}\n",
            "from .cli import main\nclass Box:\n    def run(self):\n        return main()\n",
            "from .cli import main\nclass Box:\n    run = lambda self: [main() for item in items]\n",
            "from .cli import main\n@main\ndef run(): pass\n",
            "from .cli import main\ndef run(value=main()): pass\n",
        ] {
            assert_eq!(
                last_owner(source, dir.path(), "pkg/runner.py"),
                Some(owner.clone()),
                "{source}"
            );
            // 参照を作業ツリーから読む staged の直接の解析でも、相対 import の証明は同じ。
            assert_eq!(
                last_owner_of("main", source, dir.path(), "pkg/runner.py", false),
                Some(owner.clone()),
                "{source}"
            );
        }
        for tail in [
            "result = lambda main: main()\n",
            "result = [main() for main in handlers]\n",
            "def run(main):\n    return main()\n",
            "def run():\n    from legacy import main\n    return main()\n",
            "def run():\n    nonlocal main\n    return main()\n",
            "for main in []: pass\nmain()\n",
            "with context() as main: pass\nmain()\n",
            "try: pass\nexcept Exception as main: pass\nmain()\n",
            "del main\nmain()\n",
            "main += value\nmain()\n",
            "main, other = pair\nmain()\n",
            "if condition:\n    from .cli import main\nmain()\n",
            "from .cli import main\nmain()\n",
            "from .cli import helper as main\nmain()\n",
            "class Box:\n    callback = main\n",
            "class Box:\n    callback = [main() for item in items]\n",
            "class Box:\n    def run(self, value=main()): pass\n",
            "class Box:\n    @main\n    def run(self): pass\n",
            "class Box:\n    def run(self) -> main: pass\n",
            "value: main\n",
            "other(main=1)\n",
            "obj.main()\n",
            "globals().update(values)\nmain()\n",
            "match value:\n    case main: pass\nmain()\n",
            "if (main := value): pass\nmain()\n",
            "__package__ = 'other'\nmain()\n",
        ] {
            let source = format!("from .cli import main\n{tail}");
            assert_eq!(
                last_owner(&source, dir.path(), "pkg/runner.py"),
                None,
                "{source}"
            );
        }
    }

    #[test]
    fn relative_import_proof_requires_unique_local_package_resolution() {
        let dir = fixture();
        let source = "from ..cli import main\nmain()\n";
        assert_eq!(
            last_owner(source, dir.path(), "pkg/nested/runner.py"),
            Some(dir.path().join("pkg/cli.py").canonicalize().unwrap())
        );
        assert_eq!(
            last_owner(
                "from ...cli import main\nmain()\n",
                dir.path(),
                "pkg/nested/runner.py"
            ),
            None
        );
        std::fs::create_dir_all(dir.path().join("pkg/cli")).unwrap();
        std::fs::write(dir.path().join("pkg/cli/__init__.py"), "def main(): pass\n").unwrap();
        assert_eq!(
            last_owner(
                "from .cli import main\nmain()\n",
                dir.path(),
                "pkg/runner.py"
            ),
            None
        );
        std::fs::remove_file(dir.path().join("pkg/cli/__init__.py")).unwrap();
        std::fs::write(dir.path().join("pkg/__init__.py"), "__path__ = ['other']\n").unwrap();
        assert_eq!(
            last_owner(
                "from .cli import main\nmain()\n",
                dir.path(),
                "pkg/runner.py"
            ),
            None
        );
    }

    /// `tail` を import する側・import 先・同じファイルで定義する側に置いたとき、
    /// 後ろの `main()` の所有元が決まるか。
    fn proofs_with(tail: &str) -> [bool; 3] {
        let dir = fixture();
        let target = dir.path().join("pkg/cli.py");
        let runner = dir.path().join("pkg/runner.py");
        std::fs::write(&runner, "").unwrap();
        let proven = |source: &str, owner: &Path| {
            let found = last_owner(source, dir.path(), "pkg/runner.py");
            assert!(
                found
                    .as_ref()
                    .is_none_or(|found| *found == owner.canonicalize().unwrap()),
                "{source}"
            );
            found.is_some()
        };
        let importing = proven(&format!("from .cli import main\n{tail}main()\n"), &target);
        let local = proven(&format!("def main(): pass\n{tail}main()\n"), &runner);
        std::fs::write(&target, format!("def main(): pass\n{tail}")).unwrap();
        let imported = proven("from .cli import main\nmain()\n", &target);
        [importing, imported, local]
    }

    #[test]
    fn python_binding_proof_ignores_syntax_that_binds_other_names() {
        for tail in [
            "def names(lines) -> list[str]: pass\n",
            "def names(lines: dict[str, list[int]], *rest: tuple[int, ...]): pass\n",
            "def names(run: Annotated[Session, Depends(main)]): pass\n",
            "class Box:\n    items: list[int] = []\n    def eval(self): pass\n    class vars: pass\n",
            "size: list[(count := int)]\n",
            "model.eval()\nmodel.vars = train(eval=True, globals=scope)\n",
            "if (size := len(items)) > 3: pass\n",
            // import 文が束縛するのは、別名か先頭の名前だけ。
            "from legacy import main as legacy_main\n",
            "import legacy.main\n",
            "import main.legacy as legacy\n",
            "from main import helper\n",
            // 引数の既定値は名前を読むだけ。
            "def run(callback=main, *, other: Callable = main): pass\n",
            "match value:\n    case 0 | 'a' | None: pass\n    case Point(x=1, y=[first, *_]) as point if (size := first): pass\n",
        ] {
            assert_eq!(proofs_with(tail), [true; 3], "{tail}");
        }
    }

    #[test]
    fn python_binding_proof_stops_at_syntax_that_can_rebind_the_name() {
        for tail in [
            // 型引数の中で評価される式。
            "value: list[exec(code)]\n",
            "def run(value: dict[str, globals()]): pass\n",
            "value: list[(main := other)]\n",
            // PEP 695 の宣言。
            "def first[T](value: T) -> T: pass\n",
            "class Box[T]: pass\n",
            "type Items[T] = list[T]\n",
            "type Items = int\n",
            // 代入式と case の束縛。
            "[(main := item) for item in items]\n",
            "match value:\n    case {'k': main}: pass\n",
            "match value:\n    case Point(x=main): pass\n",
            "match value:\n    case [*main]: pass\n",
            "match value:\n    case (1 | 2) as main: pass\n",
            "match value:\n    case {**main}: pass\n",
            "match value:\n    case 0, [Point(x=0, y=(1 as main))]: pass\n",
            "match value:\n    case 0 if (main := other): pass\n",
            "match value:\n    case 0: main = other\n",
            // 組み込みのモジュールや関数そのもの。
            "import builtins\nbuiltins.exec(code)\n",
            "def run(): b.exec(code, scope)\nimport builtins as b\n",
            "from six.moves import builtins as b\nb.vars(module)['main'] = other\n",
            "import __builtin__\n__builtin__.eval(code)\n",
            "importlib.import_module('builtins').exec(code)\n",
            "from importlib import import_module as load\nload('builtins').exec(code)\n",
            "importlib.__import__('builtins').exec(code)\n",
            "__builtins__['exec'](code)\n",
            "monkeypatch.setattr(module, 'main', other)\n",
            "run = exec\nrun(code)\n",
            // import 文の束縛。
            "import main\n",
            "import main.legacy\n",
            "import legacy as main\n",
            "def run():\n    from legacy import helper as main\n",
            // Python 2 の文。
            "try: pass\nexcept Error, main: pass\n",
            "exec 'main = other'\n",
            "exec code in scope\n",
            // Python は識別子を NFKC に正規化する。
            "if (ｍａｉｎ := other): pass\n",
            "match value:\n    case ｍａｉｎ: pass\n",
            "import ｂｕｉｌｔｉｎｓ as b\nb.exec(code)\n",
        ] {
            assert_eq!(proofs_with(tail), [false; 3], "{tail}");
        }
    }

    /// 絶対 import と、モジュールの属性として読む形。
    #[test]
    fn absolute_and_module_attribute_proofs_find_the_defining_file() {
        let dir = fixture();
        let owner = dir.path().join("pkg/cli.py").canonicalize().unwrap();
        for source in [
            "from pkg.cli import main\nmain()\n",
            "from . import cli\ncli.main()\n",
            "from . import cli as c\nc.main()\n",
            "from pkg import cli\ncli.main()\n",
            "import pkg.cli\npkg.cli.main()\n",
            "import pkg.cli as c\nc.main()\n",
            "import pkg.nested\nimport pkg.cli\npkg.cli.main()\n",
            "import pkg . cli\npkg . cli \\\n . main()\n",
            // 属性の値を渡すだけなら、モジュールの属性は変わらない。
            "from . import cli\nregister(cli.main)\n",
            "import pkg.cli\nregister(pkg.cli.VERSION, pkg.nested)\npkg.cli.main.cache_clear()\n",
            "from . import cli\nclass Box(cli.Base):\n    def run(self):\n        self.main = cli.main()\n",
            "from . import cli\ndef run(value=cli.main()): pass\n",
            "from . import cli\nresult = [cli.main() for item in items]\n",
            // 同じ名前の、別のモジュールの値や属性。
            "from . import cli\nfrom web.pkg import pkg\nserve(pkg)\ncli.main()\n",
            "import pkg.cli as c\nfrom web import cli\nclass Box(cli.Base): pass\nc.main()\n",
        ] {
            assert_eq!(
                last_owner(source, dir.path(), "pkg/runner.py"),
                Some(owner.clone()),
                "{source}"
            );
            assert_eq!(
                last_owner_of("main", source, dir.path(), "pkg/runner.py", false),
                None,
                "{source}"
            );
        }
    }

    /// 関数と同じ名前のモジュールでは、関数を渡してもモジュールは渡らない。
    #[test]
    fn modules_named_like_their_function_can_pass_the_function() {
        let dir = fixture();
        let owner = dir.path().join("pkg/main.py");
        std::fs::write(&owner, "def main(): pass\n").unwrap();
        for (tail, expected) in [
            ("register(m.main)\n", Some(owner.canonicalize().unwrap())),
            ("register(m)\n", None),
        ] {
            let source = format!("from . import main as m\n{tail}m.main()\n");
            assert_eq!(
                last_owner(&source, dir.path(), "pkg/runner.py"),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn module_attribute_proof_stops_when_the_module_can_be_replaced_or_changed() {
        let dir = fixture();
        for source in [
            // 受け手の束縛。
            "cli.main()\nfrom . import cli\n",
            "from . import cli\nfrom . import nested as cli\ncli.main()\n",
            "from . import cli\nif flag:\n    from . import cli\ncli.main()\n",
            "from . import cli\ndef run(cli):\n    return cli.main()\n",
            "from . import cli\ndef run():\n    global cli\n    cli = other\ncli.main()\n",
            // 証明しない位置と受け手。
            "from . import cli\nclass Box:\n    value = cli.main()\n",
            "from . import cli\nclass Box:\n    def run(self, value=cli.main()): pass\n",
            "from . import cli\nvalue: cli.main\n",
            "from . import cli\ncli.load().main()\n",
            "from . import cli\ncli.table['x'].main()\n",
            "from . import cli\ncli.missing.main()\n",
            "from pkg.cli import main as cli\ncli.main()\n",
            // モジュールを値として渡すか、属性へ代入する。
            "from . import cli\nconfigure(cli)\ncli.main()\n",
            "from . import cli\nmodule = cli\ncli.main()\n",
            "from . import cli\ncli.main = other\ncli.main()\n",
            "from . import cli\n(cli).main = other\ncli.main()\n",
            "from . import cli\ndel cli.main\ncli.main()\n",
            "from . import cli\nfor cli.main in items: pass\ncli.main()\n",
            "import pkg.cli\nconfigure(pkg)\npkg.cli.main()\n",
            "import pkg.cli\nconfigure(pkg.cli)\npkg.cli.main()\n",
            // 同じモジュールへ届く別の名前。
            "import pkg.cli as c\nimport pkg\npkg.cli.main = other\nc.main()\n",
            "import pkg.cli as c\nfrom . import cli\nconfigure(cli)\nc.main()\n",
            "from . import cli as c\nimport pkg.cli as other\nother.main = value\nc.main()\n",
            "import pkg.cli as c\nimport pkg . cli as other\nconfigure(other)\nc.main()\n",
            "import pkg.cli as c\nimport pkg.report as report\nreport.cli.main = other\nc.main()\n",
            "import pkg.cli as c\nimport pkg.report as report\nconfigure(report.cli)\nc.main()\n",
            "import pkg.cli as c\ndef patch():\n    import pkg\n    pkg.cli.main = other\nc.main()\n",
            "import pkg.cli as c\ndef patch():\n    import report\n    report.cli.main = other\nc.main()\n",
            // モジュールの探索を変えるファイル。
            "import sys\nsys.path.insert(0, 'legacy')\nimport pkg.cli\npkg.cli.main()\n",
            "import sys\nsys.path.insert(0, 'legacy')\nfrom pkg.cli import main\nmain()\n",
        ] {
            assert_eq!(
                last_owner(source, dir.path(), "pkg/runner.py"),
                None,
                "{source}"
            );
        }
        // モジュールが関数を直に 1 回だけ定義していない。
        for text in [
            "from legacy import main\n",
            "def main(): pass\nmain = decorate(main)\n",
            "@decorate\ndef main(): pass\n",
            "class main: pass\n",
            "def main(): pass\ndef main(): pass\n",
        ] {
            std::fs::write(dir.path().join("pkg/cli.py"), text).unwrap();
            for source in [
                "from . import cli\ncli.main()\n",
                "from pkg.cli import main\nmain()\n",
            ] {
                assert_eq!(
                    last_owner(source, dir.path(), "pkg/runner.py"),
                    None,
                    "{text}{source}"
                );
            }
        }
    }

    /// ワークスペースの外のモジュールの名前と属性。値がモジュールと分からない属性は区別する。
    #[test]
    fn names_outside_the_workspace_have_no_defining_file() {
        let dir = fixture();
        for (source, expected) in [
            (
                "from subprocess import main\nmain()\n",
                Some(EXTERNAL_MODULE),
            ),
            (
                "from numpy import main\nregister(main)\n",
                Some(EXTERNAL_MODULE),
            ),
            (
                "import subprocess\nregister(subprocess.main)\n",
                Some(EXTERNAL_MODULE),
            ),
            (
                "import subprocess as run\nrun.main()\n",
                Some(EXTERNAL_MODULE),
            ),
            ("import os\nos.path.main()\n", Some(EXTERNAL_MODULE)),
            (
                "from os import path as p\np.main()\n",
                Some(EXTERNAL_MODULE),
            ),
            ("import scipy.stats\nscipy.main()\n", Some(EXTERNAL_MODULE)),
            (
                "import scipy.stats\nscipy.stats.main()\n",
                Some(EXTERNAL_MODULE),
            ),
            ("import scipy\nscipy.stats.main()\n", Some(EXTERNAL_VALUE)),
            ("from torch import nn\nnn.main()\n", Some(EXTERNAL_VALUE)),
            ("import sys\nsys.stdout.main()\n", Some(EXTERNAL_VALUE)),
            // 別のモジュールの同じ名前や、途中のパッケージを通して書き換えうる。
            ("import os\nconfigure(os)\nos.path.main()\n", None),
            ("import os\nos.path.main = other\nos.path.main()\n", None),
            (
                "import scipy.stats\nfrom web import stats\nconfigure(stats)\nscipy.stats.main()\n",
                None,
            ),
            (
                "import subprocess\nconfigure(subprocess.PIPE)\nsubprocess.main()\n",
                Some(EXTERNAL_MODULE),
            ),
            (
                "from subprocess import main\nmain = wrap(main)\nmain()\n",
                None,
            ),
            // 同じ名前で読まれうるものがある (`pkg/cli.py`・`pkg/nested`)。
            ("from app.cli import main\nmain()\n", None),
            ("from app import cli\ncli.main()\n", None),
            ("from nested import main\nmain()\n", None),
            ("from builtins import main\nmain()\n", None),
            ("from __main__ import main\nmain()\n", None),
            ("from ..other import main\nmain()\n", None),
        ] {
            assert_eq!(
                last_owner(source, dir.path(), "pkg/runner.py"),
                expected.map(PathBuf::from),
                "{source}"
            );
            // 参照を作業ツリーから読む staged の直接の解析では使わない。
            assert_eq!(
                last_owner_of("main", source, dir.path(), "pkg/runner.py", false),
                None,
                "{source}"
            );
        }
    }

    /// パッケージの初期化子の変数は、同名の子のモジュールがどこかで import されると変わる。
    #[test]
    fn module_attribute_proof_in_an_initializer_checks_its_submodules() {
        let dir = fixture();
        std::fs::create_dir(dir.path().join("web")).unwrap();
        for (source, submodule) in [
            ("from pkg import cli\ncli.main()\n", "cli.py"),
            ("import pkg.cli as command\ncommand.main()\n", "command.py"),
            ("import pkg.cli as command\ncommand.main()\n", "command.so"),
        ] {
            assert!(
                last_owner(source, dir.path(), "web/__init__.py").is_some(),
                "{source}"
            );
            let submodule = dir.path().join("web").join(submodule);
            std::fs::write(&submodule, "").unwrap();
            assert_eq!(last_owner(source, dir.path(), "web/__init__.py"), None);
            // 初期化子でないファイルの変数は、子のモジュールの import で変わらない。
            assert!(
                last_owner(source, dir.path(), "web/views.py").is_some(),
                "{source}"
            );
            std::fs::remove_file(submodule).unwrap();
        }
    }

    /// クラスの中の `__x` は `_Box__x` に変換され、書いた綴りの束縛を読まない。
    #[test]
    fn names_mangled_in_a_class_stay_unproven() {
        let dir = fixture();
        std::fs::write(dir.path().join("pkg/cli.py"), "def __main(): pass\n").unwrap();
        for (source, proven) in [
            ("from .cli import __main\ndef run():\n    __main()\n", true),
            ("from . import cli\ndef run():\n    cli.__main()\n", true),
            (
                "from .cli import __main\nclass Box:\n    def run(self):\n        __main()\n",
                false,
            ),
            (
                "from . import cli\nclass Box:\n    def run(self):\n        cli.__main()\n",
                false,
            ),
            (
                "from . import cli as __cli\nclass Box:\n    def run(self):\n        __cli.__main()\n",
                false,
            ),
        ] {
            let found = last_owner_of("__main", source, dir.path(), "pkg/runner.py", true);
            assert_eq!(found.is_some(), proven, "{source}");
        }
    }

    #[test]
    fn python_import_node_kinds_exist_in_the_grammar() {
        for kind in [
            "identifier",
            "dotted_name",
            "import_from_statement",
            "import_statement",
            "aliased_import",
            "parenthesized_expression",
            "for_in_clause",
            "attribute",
            "keyword_argument",
            "type",
            "class_definition",
            "lambda",
            "list_comprehension",
            "set_comprehension",
            "dictionary_comprehension",
            "generator_expression",
            "comment",
            "pass_statement",
            "expression_statement",
            "string",
            "function_definition",
            "wildcard_import",
            "named_expression",
            "case_clause",
            "case_pattern",
            "type_alias_statement",
            "exec_statement",
            "call",
            "assignment",
            "augmented_assignment",
            "for_statement",
            "as_pattern",
            "parameters",
            "lambda_parameters",
            "global_statement",
            "nonlocal_statement",
            "delete_statement",
            "default_parameter",
            "typed_default_parameter",
            "except_clause",
            "future_import_statement",
        ] {
            tree_sitter::Query::new(&LangId::Python.ts_language(), &format!("({kind}) @node"))
                .unwrap_or_else(|error| panic!("{kind}: {error}"));
        }
    }
}
