//! 別名の import が取り込みうる変更した関数を、再公開しているファイルの import をたどって探す。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::Arc;

use tree_sitter::Node;

use super::{PythonImportCache, may_change_search_path, normalized};
use crate::engine::parser;
use crate::engine::python_scope::collect_targets;
use crate::engine::tree_walk::{Children, Walk, any_node, walk_preorder};
use crate::language::LangId;

/// たどるファイルと名前の組の上限。
const MAX_VISITS: usize = 64;
/// 構文を調べるファイルの大きさの上限。
const MAX_SOURCE_BYTES: usize = 1024 * 1024;

/// 変更した関数。`owner` は変更したファイル、`symbol` は名前の番号。
#[derive(Clone, Copy)]
pub(in crate::engine::impact) struct ChangedFunction<'a> {
    pub(in crate::engine::impact) owner: u32,
    pub(in crate::engine::impact) symbol: u32,
    pub(in crate::engine::impact) file: &'a str,
}

/// 別名の import 1 つ。
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct AliasImport {
    folder: String,
    module: String,
    name: String,
    changes_search_path: bool,
}

/// モジュールの直下で束縛する名前。
#[derive(Default)]
pub(super) struct Exports {
    /// import で束縛する名前から、取り込み元のモジュールと元の名前へ。
    imports: HashMap<String, Vec<(String, String)>>,
    stars: Vec<String>,
    /// def・class・代入などで束縛する名前。
    defined: HashSet<String>,
    /// `convert = rates.convert` のように、同じ名前の属性を渡す名前。
    forwarded: HashSet<String>,
    changes_search_path: bool,
}

impl Exports {
    /// 読めないファイルと構文エラーのあるファイルは `None`。
    fn read(path: &Path) -> Option<Self> {
        let source = parser::read_file(camino::Utf8Path::from_path(path)?).ok()?;
        if source.len() > MAX_SOURCE_BYTES {
            return None;
        }
        let tree = parser::parse_source(&source, LangId::Python).ok()?;
        let root = tree.root_node();
        (!root.has_error()).then(|| Self::collect(root, &source))
    }

    fn collect(root: Node<'_>, source: &[u8]) -> Self {
        let mut exports = Self {
            changes_search_path: may_change_search_path(root, source),
            ..Self::default()
        };
        let text = |node: Node<'_>| {
            let text = node.utf8_text(source).unwrap_or_default();
            normalized(text).into_owned()
        };
        let _ = walk_preorder(root, Children::Named, |node, _| {
            match node.kind() {
                "function_definition" | "class_definition" => {
                    let name = node.child_by_field_name("name");
                    exports.defined.extend(name.map(text));
                }
                "import_from_statement" | "import_statement" => {
                    exports.add_import(node, text);
                }
                "lambda" => {}
                kind => {
                    if kind == "assignment"
                        && let Some(left) = node.child_by_field_name("left")
                        && let Some(right) = node.child_by_field_name("right")
                    {
                        let mut names = HashSet::new();
                        collect_targets(left, source, &mut names);
                        for name in names {
                            let name = normalized(&name).into_owned();
                            let forwards = any_node(right, Children::Named, |node| {
                                node.kind() == "attribute"
                                    && node
                                        .child_by_field_name("attribute")
                                        .is_some_and(|attribute| text(attribute) == name)
                            });
                            if forwards {
                                exports.forwarded.insert(name);
                            } else {
                                exports.defined.insert(name);
                            }
                        }
                    }
                    return ControlFlow::<(), _>::Continue(Walk::Descend);
                }
            }
            ControlFlow::Continue(Walk::Skip)
        });
        exports
    }

    fn add_import(&mut self, node: Node<'_>, text: impl Fn(Node<'_>) -> String) {
        let module = node.child_by_field_name("module_name").map(&text);
        let mut cursor = node.walk();
        if let Some(module) = &module
            && node
                .named_children(&mut cursor)
                .any(|child| child.kind() == "wildcard_import")
        {
            self.stars.push(module.clone());
        }
        let mut cursor = node.walk();
        for name in node.children_by_field_name("name", &mut cursor) {
            let remote = text(name.child_by_field_name("name").unwrap_or(name));
            let local = name.child_by_field_name("alias").map(&text);
            match &module {
                Some(module) => {
                    let local = local.unwrap_or_else(|| remote.clone());
                    let sources = self.imports.entry(local).or_default();
                    sources.push((module.clone(), remote));
                }
                None => {
                    let first = remote.split('.').next().unwrap_or_default();
                    self.defined
                        .insert(local.unwrap_or_else(|| first.to_owned()));
                }
            }
        }
    }

    /// `name` を取り込む import のモジュールと元の名前。`None` なら、ここに見えない所から渡されうる。
    fn sources<'s>(&'s self, name: &'s str) -> Option<Vec<(&'s str, &'s str)>> {
        let imports = self.imports.get(name);
        let visible = imports.is_some() || self.defined.contains(name);
        let lazy = |hook: &str| self.defined.contains(hook) || self.imports.contains_key(hook);
        if self.forwarded.contains(name) || (!visible && lazy("__getattr__")) {
            return None;
        }
        let stars = self.stars.iter().map(|module| (module.as_str(), name));
        let imports = imports.into_iter().flatten();
        Some(
            imports
                .map(|(module, remote)| (module.as_str(), remote.as_str()))
                .chain(stars)
                .collect(),
        )
    }
}

impl PythonImportCache {
    /// `path` の `from module import name` が取り込みうる、変更した関数 (ファイルとシンボル)。`changed` は、
    /// その名前の変更した関数を返す。別のものを取り込むと分からない関数は残す。
    pub(in crate::engine::impact) fn alias_owners<'a>(
        &self,
        dir: &str,
        path: &str,
        module: &str,
        name: &str,
        changes_search_path: bool,
        changed: impl Fn(&str) -> Vec<ChangedFunction<'a>>,
    ) -> Vec<(u32, u32)> {
        let same_name = changed(name);
        if same_name.is_empty() {
            return Vec::new();
        }
        let import = AliasImport {
            folder: path.rsplit_once('/').map_or("", |(dir, _)| dir).to_owned(),
            module: module.to_owned(),
            name: name.to_owned(),
            changes_search_path,
        };
        let traced = self
            .traced
            .lock()
            .expect("Python alias cache poisoned")
            .get(&import)
            .cloned();
        if let Some(owners) = traced {
            return owners;
        }
        let mut owners = Vec::new();
        if !self.trace_import(dir, path, &import, changed, &mut owners) {
            owners.extend(same_name.iter().map(|f| (f.owner, f.symbol)));
        }
        owners.sort_unstable();
        owners.dedup();
        self.traced
            .lock()
            .expect("Python alias cache poisoned")
            .insert(import, owners.clone());
        owners
    }

    /// 取り込み元の候補から再公開をたどり、届く関数を `found` に足す。見えない所から渡されうるか、
    /// 上限を超えたら、たどり切れないので `false`。
    fn trace_import<'a>(
        &self,
        dir: &str,
        path: &str,
        import: &AliasImport,
        changed: impl Fn(&str) -> Vec<ChangedFunction<'a>>,
        found: &mut Vec<(u32, u32)>,
    ) -> bool {
        let mut visited = HashSet::new();
        let mut pending = vec![(
            path.to_owned(),
            import.module.clone(),
            import.name.clone(),
            import.changes_search_path,
        )];
        while let Some((importer, module, name, changes_search_path)) = pending.pop() {
            let origin = self.origin(dir, &importer, &module, changes_search_path);
            let functions = changed(&name);
            found.extend(
                functions
                    .iter()
                    .filter(|function| origin.may_be(function.file))
                    .map(|function| (function.owner, function.symbol)),
            );
            for file in origin.readable() {
                if !visited.insert((file.clone(), name.clone())) {
                    continue;
                }
                if visited.len() > MAX_VISITS {
                    return false;
                }
                let exports = self.exports(dir, file);
                let sources = exports
                    .as_deref()
                    .and_then(|exports| exports.sources(&name));
                let Some(sources) = sources else {
                    // 変更した関数そのものを持つファイルなら、ほかの取り込み元まで疑わない。
                    if functions.iter().any(|function| function.file == file) {
                        continue;
                    }
                    return false;
                };
                let searches = exports
                    .as_ref()
                    .is_some_and(|exports| exports.changes_search_path);
                pending.extend(sources.into_iter().map(|(module, name)| {
                    (file.clone(), module.to_owned(), name.to_owned(), searches)
                }));
            }
        }
        true
    }

    fn exports(&self, dir: &str, file: &str) -> Option<Arc<Exports>> {
        self.exports
            .lock()
            .expect("Python export cache poisoned")
            .entry(file.to_owned())
            .or_insert_with(|| Exports::read(&Path::new(dir).join(file)).map(Arc::new))
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// `files` を置き、`daily.py` の `from module import convert` が取り込みうる変更したファイル。
    /// 変更したファイルは、`convert` を持つ `rates.py` と `pay/rates.py`。
    fn owners(files: &[(&str, &str)], module: &str) -> Vec<&'static str> {
        const CHANGED: [&str; 2] = ["pay/rates.py", "rates.py"];
        let dir = tempfile::tempdir().unwrap();
        let body = "def convert(amount):\n    return amount\n";
        let mut paths = Vec::new();
        for (path, content) in files
            .iter()
            .copied()
            .chain(CHANGED.map(|path| (path, body)))
        {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content).unwrap();
            paths.push(path);
        }
        let owners_with = |cache: PythonImportCache| {
            let dir = dir.path().to_str().unwrap();
            cache.alias_owners(dir, "daily.py", module, "convert", false, |name| {
                let changed = CHANGED.iter().enumerate();
                changed
                    .filter(|_| name == "convert")
                    .map(|(owner, file)| ChangedFunction {
                        owner: owner as u32,
                        symbol: 0,
                        file,
                    })
                    .collect()
            })
        };
        let owners = owners_with(PythonImportCache::new(dir.path(), &paths, []));
        // 一覧が無くても、root にあるファイルなら同じ結果になる。
        assert_eq!(
            owners,
            owners_with(PythonImportCache::default()),
            "{files:?}"
        );
        let names = owners.iter().map(|&(owner, _)| CHANGED[owner as usize]);
        names.collect()
    }

    #[test]
    fn python_alias_owners_follow_imports_in_the_named_module() {
        const BOTH: &[&str] = &["pay/rates.py", "rates.py"];
        for (api, expected) in [
            ("from rates import convert\n", &["rates.py"][..]),
            ("from rates import *\n", &["rates.py"]),
            (
                "from pay.rates import convert as convert\n",
                &["pay/rates.py"],
            ),
            // 定義と import が混ざるなら、import もたどる。
            (
                "from rates import convert\ndef convert(amount): pass\n",
                &["rates.py"],
            ),
            // 自分で定義する名前、別の名前、関数の中の import、外部のパッケージ。
            ("def convert(amount): pass\n", &[]),
            ("convert = None\n", &[]),
            ("from rates import other as convert\n", &[]),
            ("from rates import other\n", &[]),
            (
                "def convert(amount):\n    from rates import convert\n    return convert(amount)\n",
                &[],
            ),
            ("from numpy import convert\n", &[]),
            // 見える import の外から渡されうる。
            ("import rates\nconvert = rates.convert\n", BOTH),
            ("def __getattr__(name): return load(name)\n", BOTH),
            (
                "def __getattr__(name): pass\ndef convert(amount): pass\n",
                &[],
            ),
            ("def broken(\n", BOTH),
        ] {
            assert_eq!(owners(&[("api.py", api)], "api"), expected, "{api}");
        }
        assert_eq!(owners(&[], "rates"), ["rates.py"]);
        assert_eq!(owners(&[], "numpy"), [""; 0]);
        // パッケージの初期化子、2 段の再公開、循環、上限を超える長さ。
        let package = "try:\n    from .fast import convert\nexcept ImportError:\n    from .rates import convert\n";
        assert_eq!(
            owners(&[("pay/__init__.py", package)], "pay"),
            ["pay/rates.py"]
        );
        let front = ("front.py", "from api import *\n");
        let api = ("api.py", "from rates import convert\n");
        assert_eq!(owners(&[front, api], "front"), ["rates.py"]);
        let api = ("api.py", "from front import *\n");
        assert_eq!(owners(&[front, api], "front"), [""; 0]);
        let chain: Vec<_> = (0..=MAX_VISITS)
            .map(|step| {
                (
                    format!("step{step}.py"),
                    format!("from step{} import *\n", step + 1),
                )
            })
            .collect();
        let chain: Vec<_> = chain
            .iter()
            .map(|(path, content)| (path.as_str(), content.as_str()))
            .collect();
        assert_eq!(owners(&chain, "step0"), BOTH);
        assert_eq!(owners(&chain, "step1"), [""; 0]);
    }

    #[test]
    fn python_module_files_count_dots_from_the_importing_folder() {
        for (folder, module, expected) in [
            ("shop/web", "rates", &["rates.py", "rates/__init__.py"][..]),
            (
                "shop/web",
                "shop.rates",
                &["shop/rates.py", "shop/rates/__init__.py"],
            ),
            (
                "shop/web",
                ".rates",
                &["shop/web/rates.py", "shop/web/rates/__init__.py"],
            ),
            (
                "shop/web",
                "..rates",
                &["shop/rates.py", "shop/rates/__init__.py"],
            ),
            ("shop/web", ".", &["shop/web/__init__.py"]),
            ("shop/web", "...", &["__init__.py"]),
            ("shop/web", "....rates", &[]),
        ] {
            let expected: Vec<_> = expected.iter().map(PathBuf::from).collect();
            let actual = super::super::module_files(Path::new(folder), module);
            assert_eq!(actual, expected, "{folder} {module}");
        }
    }
}
