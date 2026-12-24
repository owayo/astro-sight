//! 絶対 import のモジュール名を、ワークスペースの中のファイルへ解決する。
//!
//! どのディレクトリが `sys.path` に入るかは分からないので、その名前で読まれうるファイルが 1 つだけの
//! ときに決める。どこから探しても、ワークスペースの中で見つかるならそのファイルになり、外で見つかるなら
//! 変更した関数ではない。1 つも無い名前は、ワークスペースの外のモジュールを指す。

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::commands::{WorkspaceEntryKind, scan_workspace};
use crate::engine::parser;

const INITIALIZER: &str = "__init__";

/// 1 回の解析で使い回す、ファイルの一覧と解決の結果。
#[derive(Default)]
pub(super) struct ModuleResolver {
    /// 差分のファイルの経路。隠しディレクトリや ignore されたファイル、消えた変更前の経路は走査で見つからない。
    changed: Vec<PathBuf>,
    inventory: OnceLock<Option<ModuleInventory>>,
    resolved: Mutex<HashMap<String, Option<PathBuf>>>,
    absent: Mutex<HashMap<(String, Option<String>), bool>>,
    siblings: Mutex<HashMap<PathBuf, Option<Arc<Siblings>>>>,
}

/// ディレクトリの直下にある、モジュールかパッケージになりうる項目。名前は小文字にそろえる。
type Siblings = HashMap<String, Vec<PathBuf>>;

impl ModuleResolver {
    pub(super) fn new(changed: Vec<PathBuf>) -> Self {
        Self {
            changed,
            ..Self::default()
        }
    }

    /// `directory` のファイルに書いた絶対 import `module` が読むファイル。`is_inert` は、パッケージの
    /// ディレクトリに作用を持たない初期化子があるか。
    pub(super) fn resolve(
        &self,
        dir: &str,
        workspace: &Path,
        directory: &Path,
        module: &str,
        is_inert: impl FnMut(&Path) -> bool,
    ) -> Option<PathBuf> {
        let parts: Vec<_> = module.split('.').collect();
        if !parts.iter().all(|part| is_module_name(part)) {
            return None;
        }
        let file = self
            .resolved
            .lock()
            .expect("Python module cache poisoned")
            .entry(module.to_owned())
            .or_insert_with(|| self.inventory(dir, workspace)?.resolve(&parts, is_inert))
            .clone()?;
        // スクリプトは、同じフォルダのモジュールを先に読む。走査で見えない項目もここで見つける。
        let siblings = self.siblings(directory)?;
        let shadowed = siblings
            .get(&parts[0].to_ascii_lowercase())
            .is_some_and(|paths| paths.iter().any(|path| !file.starts_with(path)));
        (!shadowed).then_some(file)
    }

    /// `directory` のパッケージに、子のモジュールになりうる `name` があるか。どこかで import すると、
    /// 初期化子の同じ名前の変数がそのモジュールに変わる。
    pub(super) fn has_submodule(
        &self,
        dir: &str,
        workspace: &Path,
        directory: &Path,
        name: &str,
    ) -> bool {
        let name = name.to_ascii_lowercase();
        self.siblings(directory)
            .is_none_or(|siblings| siblings.contains_key(&name))
            || self
                .inventory(dir, workspace)
                .is_none_or(|inventory| inventory.links.contains(&name))
    }

    /// `module` とその途中のパッケージも、`module` の子のモジュール `attribute` も、ワークスペースの中から
    /// 読まれえないか。一覧を作れないときと、照合できない名前のときは偽。
    pub(super) fn is_absent(
        &self,
        dir: &str,
        workspace: &Path,
        module: &str,
        attribute: Option<&str>,
    ) -> bool {
        let parts: Vec<_> = module.split('.').collect();
        if !parts.iter().all(|part| is_module_name(part)) {
            return false;
        }
        *self
            .absent
            .lock()
            .expect("Python module cache poisoned")
            .entry((module.to_owned(), attribute.map(str::to_owned)))
            .or_insert_with(|| {
                self.inventory(dir, workspace)
                    .is_some_and(|inventory| inventory.lacks(&parts, attribute))
            })
    }

    /// ワークスペースのどこかに、`name` のモジュールかパッケージがありうるか。初期化子の無いパッケージと、root の
    /// 外側のディレクトリも数える。一覧を作れなければ真。
    pub(super) fn may_define(&self, dir: &str, workspace: &Path, name: &str) -> bool {
        let name = name.to_ascii_lowercase();
        self.inventory(dir, workspace).is_none_or(|inventory| {
            inventory.files.contains_key(&name)
                || inventory.links.contains(&name)
                || inventory.package_directories().contains(&name)
        })
    }

    fn inventory(&self, dir: &str, workspace: &Path) -> Option<&ModuleInventory> {
        self.inventory
            .get_or_init(|| ModuleInventory::read(dir, workspace, &self.changed))
            .as_ref()
    }

    fn siblings(&self, directory: &Path) -> Option<Arc<Siblings>> {
        self.siblings
            .lock()
            .expect("Python sibling cache poisoned")
            .entry(directory.to_owned())
            .or_insert_with(|| read_siblings(directory).map(Arc::new))
            .clone()
    }
}

fn read_siblings(directory: &Path) -> Option<Siblings> {
    let mut siblings = Siblings::new();
    for entry in std::fs::read_dir(directory).ok()? {
        let entry = entry.ok()?;
        let kind = entry.file_type().ok()?;
        let kind = if kind.is_symlink() {
            WorkspaceEntryKind::Symlink
        } else if kind.is_dir() {
            WorkspaceEntryKind::Directory
        } else {
            WorkspaceEntryKind::File
        };
        let path = entry.path();
        if let Some(name) = stem(&path, kind).map(str::to_ascii_lowercase) {
            siblings.entry(name).or_default().push(path);
        }
    }
    Some(siblings)
}

/// import に書ける、ASCII の名前か。`__main__` のような特殊な名前は、実行中のモジュールなどを指しうる。
fn is_module_name(name: &str) -> bool {
    name.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && !name.starts_with(|first: char| first.is_ascii_digit())
        && !name.is_empty()
        && !(name.starts_with("__") && name.ends_with("__"))
}

/// 項目の名前のうち、モジュールの名前になる部分。モジュールになりえなければ `None`。
fn stem(path: &Path, kind: WorkspaceEntryKind) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return (kind != WorkspaceEntryKind::File).then_some(name);
    };
    match extension.to_ascii_lowercase().as_str() {
        // `.pyx` は、同じ名前の拡張モジュールの元になる。
        "py" | "pyw" | "pyc" | "pyo" | "pyi" | "pyx" => (!stem.contains('.')).then_some(stem),
        // 拡張モジュールは `receipt.cpython-312-x86_64-linux-gnu.so` のように、間に印が入る。
        "so" | "pyd" => stem.split('.').next(),
        _ => None,
    }
}

fn is_initializer(stem: &str) -> bool {
    stem.eq_ignore_ascii_case(INITIALIZER)
}

fn is_packaging_config(path: &Path) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| matches!(name, "pyproject.toml" | "setup.cfg" | "setup.py"))
}

/// ワークスペースの中の、import で読まれうるファイルの一覧。
struct ModuleInventory {
    root: PathBuf,
    /// root と、その外側のディレクトリの名前。root がパッケージの中にあると、外側の名前からも読まれる。
    outer: Vec<String>,
    /// モジュール名の末尾 (小文字) ごとの、root からの相対パス。
    files: HashMap<String, Vec<PathBuf>>,
    /// symlink の名前 (小文字)。先にある項目は一覧に無い。
    links: HashSet<String>,
    package_directories: OnceLock<HashSet<String>>,
    configs: Vec<PathBuf>,
    remapping_configs: OnceLock<Option<Vec<parser::SourceBuf>>>,
}

impl ModuleInventory {
    fn read(dir: &str, root: &Path, changed: &[PathBuf]) -> Option<Self> {
        // index の写しの root は元と名前が違う。root がパッケージなら、外側の名前と照合できない。
        let snapshot = root.ancestors().find(|directory| {
            directory
                .join(".git")
                .join(crate::git_support::INDEX_SNAPSHOT_MARKER)
                .is_file()
        });
        if snapshot.is_some_and(|directory| directory.join("__init__.py").exists()) {
            return None;
        }
        let entries = Mutex::new(Vec::new());
        scan_workspace(Path::new(dir), |path, kind| {
            if kind != WorkspaceEntryKind::Directory
                && (stem(path, kind).is_some() || is_packaging_config(path))
            {
                entries
                    .lock()
                    .expect("Python module entries poisoned")
                    .push((path.to_owned(), kind));
            }
        })?;
        let mut entries = entries
            .into_inner()
            .expect("Python module entries poisoned");
        let configs = entries
            .iter()
            .filter(|(path, _)| is_packaging_config(path))
            .map(|(path, _)| root.join(path))
            .collect();
        entries.extend(
            changed
                .iter()
                .map(|path| (path.clone(), WorkspaceEntryKind::File)),
        );
        // 並列に集めた順や、差分との重複に左右されない一覧にする。走査で分かった種類を残す。
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        entries.dedup_by(|later, earlier| later.0 == earlier.0);

        let mut inventory = Self {
            root: root.to_owned(),
            outer: names_from_inside(root).map(str::to_owned).collect(),
            files: HashMap::new(),
            links: HashSet::new(),
            package_directories: OnceLock::new(),
            configs,
            remapping_configs: OnceLock::new(),
        };
        for (path, kind) in entries {
            let Some(last) = stem(&path, kind)
                .and_then(|stem| inventory.names(&path, stem).next())
                .map(str::to_ascii_lowercase)
            else {
                continue;
            };
            if kind == WorkspaceEntryKind::Symlink {
                inventory.links.insert(last);
            } else {
                inventory.files.entry(last).or_default().push(path);
            }
        }
        Some(inventory)
    }

    /// `path` を import するときの名前を、内側から並べる。`__init__` はディレクトリの名前で読まれる。
    fn names<'a>(&'a self, path: &'a Path, stem: &'a str) -> impl Iterator<Item = &'a str> {
        (!is_initializer(stem))
            .then_some(stem)
            .into_iter()
            .chain(path.parent().into_iter().flat_map(names_from_inside))
            .chain(self.outer.iter().map(String::as_str))
    }

    /// `path` を `parts` の名前で import できるか。名前は `same` で比べる。
    fn matches(&self, path: &Path, parts: &[&str], same: fn(&str, &str) -> bool) -> bool {
        stem(path, WorkspaceEntryKind::File).is_some_and(|stem| {
            let mut names = self.names(path, stem);
            parts
                .iter()
                .rev()
                .all(|part| names.next().is_some_and(|name| same(name, part)))
        })
    }

    /// モジュール `parts` として読まれうるファイル。拡張モジュール・バイトコード・スタブや、大文字小文字
    /// だけが違うものも含む。
    fn candidates<'a>(&'a self, parts: &'a [&'a str]) -> impl Iterator<Item = &'a Path> {
        parts
            .last()
            .and_then(|last| self.files.get(&last.to_ascii_lowercase()))
            .into_iter()
            .flatten()
            .map(PathBuf::as_path)
            .filter(|path| self.matches(path, parts, str::eq_ignore_ascii_case))
    }

    /// 候補 `path` が、綴りもそろった `.py` のソースか。
    fn is_exact_source(&self, path: &Path, parts: &[&str]) -> bool {
        let name = path.file_name().and_then(OsStr::to_str);
        (name == Some("__init__.py")
            || name.and_then(|name| name.strip_suffix(".py")) == parts.last().copied())
            && self.matches(path, parts, |name, part| name == part)
    }

    /// `parts` のどれかと同じ名前の symlink があるか。
    fn may_be_linked(&self, parts: &[&str]) -> bool {
        parts
            .iter()
            .any(|part| self.links.contains(&part.to_ascii_lowercase()))
    }

    /// `module` とその途中のパッケージの候補も、`module` の子のモジュール `attribute` の候補も無いか。
    fn lacks(&self, module: &[&str], attribute: Option<&str>) -> bool {
        let absent = |parts: &[&str]| self.candidates(parts).next().is_none();
        !self.may_be_linked(module)
            && (1..=module.len()).all(|end| absent(&module[..end]))
            && attribute.is_none_or(|attribute| absent(&[module, &[attribute]].concat()))
            // 配布の設定で付けた名前は、ファイルの経路に現れない。
            && self.remapping_configs().is_some_and(|configs| {
                !configs.iter().any(|text| assigns_package(text, module[0]))
            })
    }

    /// 下にモジュールのあるディレクトリの名前 (小文字)。root とその外側も数える。
    fn package_directories(&self) -> &HashSet<String> {
        self.package_directories.get_or_init(|| {
            self.files
                .values()
                .flatten()
                .filter_map(|path| path.parent())
                .flat_map(names_from_inside)
                .chain(self.outer.iter().map(String::as_str))
                .map(str::to_ascii_lowercase)
                .collect()
        })
    }

    /// モジュール `parts` の候補が 1 つだけなら、そのファイル。
    fn resolve(&self, parts: &[&str], mut is_inert: impl FnMut(&Path) -> bool) -> Option<PathBuf> {
        if self.may_be_linked(parts) {
            return None;
        }
        let mut candidates = self.candidates(parts);
        let path = candidates.next()?;
        if candidates.next().is_some() || !self.is_exact_source(path, parts) {
            return None;
        }
        // `from shop import receipt` は、先に見つかった `shop` の属性を読む。同じ名前のモジュールや、
        // 作用を持つ初期化子がどこかにあれば、属性がこのファイルとは限らない。
        for end in 1..parts.len() {
            let package = &parts[..end];
            if !self.candidates(package).all(|init| {
                init.file_name() == Some(OsStr::new("__init__.py"))
                    && self.is_exact_source(init, package)
                    && init
                        .parent()
                        .is_some_and(|directory| is_inert(&self.root.join(directory)))
            }) {
                return None;
            }
        }
        let file = self.root.join(path);
        let module = if path.file_name() == Some(OsStr::new("__init__.py")) {
            file.parent()?.to_owned()
        } else {
            file.with_extension("")
        };
        // 初期化子の無いディレクトリ (namespace package) を通る名前は決めない。
        let mut packages = module.ancestors().skip(1).take(parts.len() - 1);
        if !packages.all(|package| package.starts_with(&self.root) && is_inert(package)) {
            return None;
        }
        if self.may_be_remapped(parts.last()?) {
            return None;
        }
        let file = file.canonicalize().ok()?;
        file.starts_with(&self.root).then_some(file)
    }

    /// パッケージのディレクトリやファイルを付け替えうる配布の設定。読めないものがあれば `None`。
    fn remapping_configs(&self) -> Option<&[parser::SourceBuf]> {
        self.remapping_configs
            .get_or_init(|| {
                self.configs
                    .iter()
                    .map(|path| parser::read_file(camino::Utf8Path::from_path(path)?).ok())
                    .filter(|text| text.as_ref().is_none_or(|text| remaps_packages(text)))
                    .collect()
            })
            .as_deref()
    }

    /// 配布の設定がパッケージの置き場所を付け替えて、`last` で終わるモジュールを別のファイルにしうるか。
    fn may_be_remapped(&self, last: &str) -> bool {
        let Some(configs) = self.remapping_configs() else {
            return true;
        };
        // 付け替えてもファイル名は変わらないので、同じ名前のファイルがほかに無ければ影響しない。
        // 名前ごと変える設定には、その名前が現れる。
        let same_names = self
            .files
            .get(&last.to_ascii_lowercase())
            .map_or(0, Vec::len);
        configs
            .iter()
            .any(|text| same_names > 1 || contains(text, last))
    }
}

fn contains(text: &[u8], word: &str) -> bool {
    memchr::memmem::find(text, word.as_bytes()).is_some()
}

/// 配布の設定 `text` が、パッケージのディレクトリやファイルを別の名前に付け替えうるか。
fn remaps_packages(text: &[u8]) -> bool {
    let count = |word: &str| memchr::memmem::find_iter(text, word.as_bytes()).count();
    ["package_dir", "package-dir", "force-include"]
        .iter()
        .any(|word| contains(text, word))
        // `[tool.uv.sources]` は依存の取得元で、配置を変えない。
        || contains(text, "hatch") && count("sources") > count("uv.sources")
}

/// 配布の設定 `text` が、`name` で始まる名前にディレクトリやファイルを割り当てうるか。`'shop': 'src'` や
/// `"src" = "shop"` のような対応の片側に現れる名前を数え、依存の一覧などに現れるだけの名前は数えない。
fn assigns_package(text: &[u8], name: &str) -> bool {
    let is_name = |byte: &u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
    let is_filler = |byte: &u8| matches!(byte, b' ' | b'\t' | b'\'' | b'"');
    memchr::memmem::find_iter(text, name.as_bytes()).any(|start| {
        let (before, after) = (&text[..start], &text[start + name.len()..]);
        if before.last().is_some_and(is_name) || after.first().is_some_and(is_name) {
            return false;
        }
        let before = before.iter().rev().find(|byte| !is_filler(byte));
        let mut after = after
            .iter()
            .skip_while(|byte| is_name(byte) || **byte == b'.')
            .skip_while(|byte| is_filler(byte));
        matches!(before, Some(b'=' | b':'))
            || match after.next() {
                Some(b':') => true,
                // `shop==1.0` は、依存の版。
                Some(b'=') => after.next() != Some(&b'='),
                _ => false,
            }
    })
}

/// `path` のディレクトリの名前を、内側から並べる。
fn names_from_inside(path: &Path) -> impl Iterator<Item = &str> {
    path.components()
        .rev()
        .filter_map(|component| match component {
            // 読めない名前も 1 段として数え、どのモジュール名とも合わせない。
            Component::Normal(name) => Some(name.to_str().unwrap_or_default()),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFINITION: &str = "def total(): pass\n";

    fn workspace(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    /// `from` のディレクトリのファイルから `module` を import したときの、root からの相対パス。
    fn resolve_with(
        resolver: &ModuleResolver,
        dir: &Path,
        from: &str,
        module: &str,
    ) -> Option<String> {
        let root = dir.canonicalize().unwrap();
        let file = resolver.resolve(
            dir.to_str().unwrap(),
            &root,
            &root.join(from),
            module,
            |package| {
                std::fs::read_to_string(package.join("__init__.py"))
                    .is_ok_and(|text| text.is_empty())
            },
        )?;
        Some(crate::git_support::normalize_workspace_separators(
            file.strip_prefix(&root).unwrap().to_str().unwrap(),
        ))
    }

    fn resolve(files: &[(&str, &str)], from: &str, module: &str) -> Option<String> {
        let dir = workspace(files);
        resolve_with(&ModuleResolver::default(), dir.path(), from, module)
    }

    /// どのディレクトリが `sys.path` に入っていても同じファイルになる配置。
    #[test]
    fn a_module_with_one_candidate_resolves_from_any_directory() {
        for (files, from, module, expected) in [
            (&["receipt.py"][..], "", "receipt", "receipt.py"),
            (
                &["tools/receipt.py"],
                "tools",
                "receipt",
                "tools/receipt.py",
            ),
            (&["tools/receipt.py"], "", "receipt", "tools/receipt.py"),
            (
                &["shop/__init__.py", "shop/receipt.py"],
                "shop",
                "shop.receipt",
                "shop/receipt.py",
            ),
            (
                &[
                    "src/app/__init__.py",
                    "src/app/shop/__init__.py",
                    "src/app/shop/receipt.py",
                ],
                "tests",
                "app.shop.receipt",
                "src/app/shop/receipt.py",
            ),
            (
                &["shop/__init__.py", "shop/receipt/__init__.py"],
                "",
                "shop.receipt",
                "shop/receipt/__init__.py",
            ),
            (&["shop/__init__.py"], "", "shop", "shop/__init__.py"),
            // 作用を持たない初期化子や、別の経路のファイル、モジュールでない同名のファイルは妨げない。
            (
                &[
                    "shop/__init__.py",
                    "shop/receipt.py",
                    "tests/shop/__init__.py",
                    "other/receipt.py",
                    "other/shop/note.py",
                    "shop/receipt.json",
                    "shop/receipt.test.py",
                    "docs/shop.md",
                ],
                "tools",
                "shop.receipt",
                "shop/receipt.py",
            ),
        ] {
            let mut files: Vec<_> = files.iter().map(|path| (*path, "")).collect();
            files.push(("tests/keep.txt", ""));
            files.push(("tools/keep.txt", ""));
            assert_eq!(
                resolve(&files, from, module).as_deref(),
                Some(expected),
                "{files:?} {module}"
            );
        }
    }

    #[test]
    fn modules_without_exactly_one_plain_candidate_stay_unresolved() {
        let package = [("shop/__init__.py", ""), ("shop/receipt.py", DEFINITION)];
        for extra in [
            // 同じ名前で読まれうる別のファイル。
            ("other/shop/receipt.py", ""),
            ("shop/receipt/__init__.py", ""),
            ("shop/receipt.pyi", ""),
            ("shop/receipt.pyw", ""),
            ("shop/receipt.pyc", ""),
            ("shop/receipt.pyd", ""),
            ("shop/receipt.pyx", ""),
            ("shop/receipt.cpython-312-x86_64-linux-gnu.so", ""),
            ("other/shop/receipt.abi3.so", ""),
            ("other/SHOP/Receipt.py", ""),
            // 先に見つかった同名のモジュールの属性を読みうる。
            ("other/shop.py", ""),
            ("other/shop.pyd", ""),
            ("other/shop/__init__.py", "import invoice as receipt\n"),
            ("other/shop/__init__.pyi", ""),
            ("other/Shop/__init__.py", ""),
        ] {
            let mut files = package.to_vec();
            files.push(extra);
            assert_eq!(resolve(&files, "", "shop.receipt"), None, "{extra:?}");
        }
        for (files, module) in [
            (&[("shop/receipt.py", "")][..], "shop.receipt"),
            (
                &[("shop/__init__.py", "X = 1\n"), ("shop/receipt.py", "")],
                "shop.receipt",
            ),
            (&[("Shop.py", "")], "shop"),
            (&[("shop.PY", "")], "shop"),
            (&[("__main__.py", "")], "__main__"),
            (&[("店.py", "")], "店"),
            (&[("shop.py", "")], "shop "),
            (&[("shop.py", "")], ""),
            (&[], "shop"),
        ] {
            assert_eq!(resolve(files, "", module), None, "{files:?} {module}");
        }
    }

    /// 走査が見ないファイルも、参照のファイルと同じディレクトリにあれば先に読まれる。
    #[test]
    fn modules_beside_the_importing_file_come_first() {
        for (sibling, resolved) in [
            ("tools/receipt.py", false),
            ("tools/receipt/data.txt", false),
            ("tools/Receipt.py", false),
            ("tools/receipt.pyc", false),
            ("tools/receipt.txt", true),
            ("other/receipt.py", true),
        ] {
            let dir = workspace(&[
                (".ignore", "/tools/\n/other/\n"),
                ("shop/receipt.py", DEFINITION),
                ("tools/keep.txt", ""),
                (sibling, ""),
            ]);
            let found = resolve_with(&ModuleResolver::default(), dir.path(), "tools", "receipt");
            assert_eq!(found.is_some(), resolved, "{sibling}");
        }
    }

    #[test]
    fn packaging_configs_that_rename_directories_keep_same_named_files_unresolved() {
        for (path, text, resolved) in [
            ("setup.py", "setup(package_dir={'shop': 'legacy'})\n", false),
            (
                "setup.cfg",
                "[options]\npackage_dir =\n    shop = legacy\n",
                false,
            ),
            (
                "pyproject.toml",
                "[tool.setuptools]\npackage-dir = {shop = \"legacy\"}\n",
                false,
            ),
            (
                "pyproject.toml",
                "[tool.hatch.build.targets.wheel.force-include]\n",
                false,
            ),
            (
                "pyproject.toml",
                "[tool.hatch.build.targets.wheel.sources]\n",
                false,
            ),
            (
                "libs/pyproject.toml",
                "[tool.setuptools.package-dir]\n",
                false,
            ),
            ("pyproject.toml", "[project]\nname = \"shop\"\n", true),
            (
                "pyproject.toml",
                "[build-system]\nrequires = [\"hatchling\"]\n[tool.uv.sources]\n",
                true,
            ),
        ] {
            let files = [
                (path, text),
                ("shop/__init__.py", ""),
                ("shop/receipt.py", DEFINITION),
            ];
            // 同じファイル名がほかに無ければ、設定によらず決まる。
            assert!(
                resolve(&files, "", "shop.receipt").is_some(),
                "{path}: {text}"
            );
            let files = [&files[..], &[("legacy/receipt.py", DEFINITION)]].concat();
            assert_eq!(
                resolve(&files, "", "shop.receipt").is_some(),
                resolved,
                "{path}: {text}"
            );
        }
        // 名前ごと付け替える設定。
        for (text, resolved) in [
            (
                "setup(package_dir={'shop.receipt': 'vendor/impl'})\n",
                false,
            ),
            ("setup(package_dir={'': 'lib'})\n", true),
        ] {
            let files = [
                ("setup.py", text),
                ("shop/__init__.py", ""),
                ("shop/receipt.py", DEFINITION),
                ("vendor/impl/__init__.py", DEFINITION),
            ];
            let found = resolve(&files, "", "shop.receipt");
            assert_eq!(found.is_some(), resolved, "{text}");
        }
    }

    /// 走査で見えない差分のファイルや、消えた変更前の経路も候補に数える。
    #[test]
    fn changed_files_count_as_candidates_even_when_the_walk_misses_them() {
        let dir = workspace(&[
            (".github/scripts/release.py", DEFINITION),
            ("tools/release.py", DEFINITION),
            ("legacy/shop/__init__.py", ""),
            ("legacy/shop/receipt.py", DEFINITION),
            ("tests/keep.txt", ""),
        ]);
        let resolved = |changed: &[&str], module: &str| {
            let resolver = ModuleResolver::new(changed.iter().map(PathBuf::from).collect());
            resolve_with(&resolver, dir.path(), "tests", module)
        };
        assert!(resolved(&[], "release").is_some());
        assert_eq!(resolved(&[".github/scripts/release.py"], "release"), None);
        // 一覧にあるファイルと重なっても 1 つに数える。
        assert!(resolved(&["tools/release.py"], "release").is_some());
        assert!(resolved(&["shop/receipt.pyi"], "release").is_some());
        for gone in ["shop/receipt.py", "shop/__init__.py", "shop.py"] {
            assert_eq!(resolved(&[gone], "shop.receipt"), None, "{gone}");
        }
        assert!(resolved(&[], "shop.receipt").is_some());
        // 候補が変更したファイルだけなら、それが定義元になる。
        assert_eq!(
            resolve_with(
                &ModuleResolver::new(vec![".github/scripts/deploy.py".into()]),
                workspace(&[
                    (".github/scripts/deploy.py", DEFINITION),
                    ("tests/keep.txt", "")
                ])
                .path(),
                "tests",
                "deploy"
            )
            .as_deref(),
            Some(".github/scripts/deploy.py")
        );
    }

    /// ワークスペース自身がパッケージの中にあると、root の外側の名前からも読まれる。
    #[test]
    fn modules_named_from_outside_the_workspace_count_as_candidates() {
        let dir = workspace(&[
            ("shop/receipt.py", DEFINITION),
            ("shop/vendor/shop/__init__.py", ""),
            ("shop/vendor/shop/receipt.py", DEFINITION),
            ("shop/vendor/shop/note.py", DEFINITION),
        ]);
        let shop = dir.path().join("shop");
        let resolved = |module: &str| resolve_with(&ModuleResolver::default(), &shop, "", module);
        assert_eq!(resolved("shop.receipt"), None);
        assert_eq!(
            resolved("shop.note").as_deref(),
            Some("vendor/shop/note.py")
        );
        std::fs::remove_file(shop.join("vendor/shop/receipt.py")).unwrap();
        // 初期化子の無い root は namespace package なので決めない。
        assert_eq!(resolved("shop.receipt"), None);
        std::fs::write(shop.join("__init__.py"), "").unwrap();
        assert_eq!(resolved("shop.receipt").as_deref(), Some("receipt.py"));

        // index の写しでは root の名前が分からない。
        let files = [("shop/__init__.py", ""), ("shop/receipt.py", DEFINITION)];
        for (initializer, expected) in [(false, Some("shop/receipt.py")), (true, None)] {
            let snapshot = workspace(&files);
            crate::git_support::fake_snapshot_record(snapshot.path(), "");
            if initializer {
                std::fs::write(snapshot.path().join("__init__.py"), "").unwrap();
            }
            let found = resolve_with(
                &ModuleResolver::default(),
                snapshot.path(),
                "",
                "shop.receipt",
            );
            assert_eq!(found.as_deref(), expected);
        }
    }

    #[test]
    fn omitted_snapshot_entries_keep_modules_unresolved() {
        for (entry, resolved) in [
            ("", true),
            ("other/shop", false),
            ("other/receipt.py", false),
            ("other/shop/__init__.py", false),
            ("docs/receipt.md", true),
            ("docs/note", true),
        ] {
            let snapshot = workspace(&[("shop/__init__.py", ""), ("shop/receipt.py", DEFINITION)]);
            let record = if entry.is_empty() {
                String::new()
            } else {
                format!(r#"{{"path":"{entry}","kind":"symlink","target":"unknown"}}"#)
            };
            crate::git_support::fake_snapshot_record(snapshot.path(), &record);
            let found = resolve_with(
                &ModuleResolver::default(),
                snapshot.path(),
                "",
                "shop.receipt",
            );
            assert_eq!(found.is_some(), resolved, "{entry}");
        }
        let snapshot = workspace(&[("shop/__init__.py", ""), ("shop/receipt.py", DEFINITION)]);
        crate::git_support::fake_snapshot_record(
            snapshot.path(),
            r#"{"path":"vendor/lib","kind":"gitlink"}"#,
        );
        let found = resolve_with(
            &ModuleResolver::default(),
            snapshot.path(),
            "",
            "shop.receipt",
        );
        assert_eq!(found, None);
    }

    fn is_absent_with(
        resolver: &ModuleResolver,
        dir: &Path,
        module: &str,
        attribute: Option<&str>,
    ) -> bool {
        let root = dir.canonicalize().unwrap();
        resolver.is_absent(dir.to_str().unwrap(), &root, module, attribute)
    }

    fn is_absent(files: &[(&str, &str)], module: &str, attribute: Option<&str>) -> bool {
        is_absent_with(
            &ModuleResolver::default(),
            workspace(files).path(),
            module,
            attribute,
        )
    }

    #[test]
    fn a_module_is_absent_only_when_no_file_can_be_loaded_under_its_name() {
        for (path, module, absent) in [
            ("tools/receipt.py", "receipt", false),
            ("tools/receipt/__init__.py", "receipt", false),
            ("tools/receipt.pyi", "receipt", false),
            ("tools/receipt.pyw", "receipt", false),
            ("tools/receipt.pyc", "receipt", false),
            ("tools/receipt.pyx", "receipt", false),
            ("tools/receipt.pyd", "receipt", false),
            (
                "tools/receipt.cpython-312-x86_64-linux-gnu.so",
                "receipt",
                false,
            ),
            ("tools/Receipt.PY", "receipt", false),
            // 途中のパッケージと、名前の全体。
            ("libs/shop.py", "shop.receipt", false),
            ("libs/shop/__init__.py", "shop.receipt", false),
            ("libs/shop/receipt.py", "shop.receipt", false),
            ("libs/shop/receipt/__init__.py", "shop.receipt.entry", false),
            ("libs/other/receipt.py", "shop.receipt", true),
            ("tools/receipts.py", "receipt", true),
            ("tools/receipt.json", "receipt", true),
            ("tools/receipt.test.py", "receipt", true),
            // 照合できない名前。
            ("keep.txt", "receipt ", false),
            ("keep.txt", "店", false),
            ("keep.txt", "__main__", false),
            ("keep.txt", "", false),
        ] {
            assert_eq!(
                is_absent(&[(path, "")], module, Some("total")),
                absent,
                "{path} {module}"
            );
        }
    }

    /// 初期化子の無いパッケージは、子のモジュールだけを属性に持つ。子のモジュールは、自身を関数に差し替えうる。
    #[test]
    fn packages_without_an_initializer_provide_only_their_submodules() {
        for (path, submodule_is_absent, defined) in [
            ("tools/receipt/total.py", false, true),
            ("tools/receipt/note.py", true, true),
            ("tools/receipt/parts/note.py", true, true),
            ("tools/receipt/data.txt", true, false),
            ("tools/note.py", true, false),
        ] {
            let dir = workspace(&[(path, "")]);
            let resolver = ModuleResolver::default();
            let root = dir.path().canonicalize().unwrap();
            assert_eq!(
                is_absent_with(&resolver, dir.path(), "receipt", Some("total")),
                submodule_is_absent,
                "{path}"
            );
            assert_eq!(
                resolver.may_define(dir.path().to_str().unwrap(), &root, "Receipt"),
                defined,
                "{path}"
            );
        }
        // root の外側のディレクトリも、パッケージでありうる。
        let dir = workspace(&[("shop/receipt.py", DEFINITION)]);
        let shop = dir.path().join("shop").canonicalize().unwrap();
        let resolver = ModuleResolver::default();
        assert!(!is_absent_with(&resolver, &shop, "shop.receipt", None));
        assert!(!is_absent_with(&resolver, &shop, "shop", Some("receipt")));
        assert!(is_absent_with(&resolver, &shop, "shop.note", Some("total")));
        for (name, defined) in [("shop", true), ("receipt", true), ("other", false)] {
            assert_eq!(
                resolver.may_define(shop.to_str().unwrap(), &shop, name),
                defined,
                "{name}"
            );
        }
    }

    /// 一覧に現れない置き場所がありうるときは、無いとは言わない。
    #[test]
    fn modules_that_the_list_may_miss_are_not_absent() {
        for (path, text, absent) in [
            (
                "libs/setup.py",
                "setup(package_dir={'receipt': 'src'})\n",
                false,
            ),
            (
                "libs/setup.cfg",
                "[options]\npackage_dir =\n    receipt.api = src\n",
                false,
            ),
            (
                "libs/pyproject.toml",
                "[tool.setuptools]\npackage-dir = {receipt = \"src\"}\n",
                false,
            ),
            (
                "libs/pyproject.toml",
                "[tool.hatch.build.targets.wheel.force-include]\n\"src\" = \"receipt/api\"\n",
                false,
            ),
            // 依存の一覧に現れるだけの名前。
            (
                "libs/setup.py",
                "import receipt\nsetup(package_dir={'': 'src'}, install_requires=['receipt', 'receipt==1'], include_dirs=[receipt.path()])\n",
                true,
            ),
            (
                "libs/setup.cfg",
                "[options]\npackage_dir =\n    = src\ninstall_requires =\n    receipt\n    receipt==1\n",
                true,
            ),
            (
                "libs/pyproject.toml",
                "[tool.setuptools]\npackage-dir = {\"\" = \"src\"}\n[project]\nname = \"receipt-api\"\ndependencies = [\"receipt>=1\"]\n",
                true,
            ),
            // 置き場所を付け替えない設定。
            ("pyproject.toml", "[project]\nname = \"receipt\"\n", true),
        ] {
            assert_eq!(
                is_absent(&[(path, text)], "receipt", Some("total")),
                absent,
                "{path}: {text}"
            );
        }
        for (entry, absent) in [
            (
                r#"{"path":"docs/note","kind":"symlink","target":"unknown"}"#,
                true,
            ),
            (
                r#"{"path":"libs/receipt","kind":"symlink","target":"unknown"}"#,
                false,
            ),
            (
                r#"{"path":"libs/receipt/__init__.py","kind":"symlink","target":"unknown"}"#,
                false,
            ),
            (r#"{"path":"vendor/lib","kind":"gitlink"}"#, false),
        ] {
            let snapshot = workspace(&[]);
            crate::git_support::fake_snapshot_record(snapshot.path(), entry);
            assert_eq!(
                is_absent_with(
                    &ModuleResolver::default(),
                    snapshot.path(),
                    "receipt",
                    Some("total")
                ),
                absent,
                "{entry}"
            );
        }
        let dir = workspace(&[(".github/scripts/receipt.py", DEFINITION)]);
        for (changed, absent) in [
            (vec![], true),
            (vec![".github/scripts/receipt.py".into()], false),
            // 消えた変更前の経路。
            (vec!["tools/receipt/__init__.py".into()], false),
        ] {
            let resolver = ModuleResolver::new(changed);
            assert_eq!(
                is_absent_with(&resolver, dir.path(), "receipt", Some("total")),
                absent,
                "{:?}",
                resolver.changed
            );
        }
    }

    /// 走査は、要るときに 1 度だけ行う。
    #[test]
    fn the_workspace_is_walked_once_per_resolver() {
        let dir = workspace(&[
            ("shop/__init__.py", ""),
            ("shop/receipt.py", DEFINITION),
            ("shop/note.py", DEFINITION),
        ]);
        let resolver = ModuleResolver::default();
        let resolved = |module: &str| resolve_with(&resolver, dir.path(), "", module);
        assert_eq!(resolved("os. path"), None);
        assert!(!is_absent_with(&resolver, dir.path(), "os. path", None));
        assert!(resolver.inventory.get().is_none());
        assert!(resolved("shop.receipt").is_some());
        // 後から増えたファイルは、同じ解析の中では見ない。
        for name in ["receipt", "note"] {
            std::fs::create_dir_all(dir.path().join("other/shop")).unwrap();
            std::fs::write(dir.path().join(format!("other/shop/{name}.py")), "").unwrap();
        }
        std::fs::write(dir.path().join("other/late.py"), "").unwrap();
        assert!(resolved("shop.receipt").is_some());
        assert!(resolved("shop.note").is_some());
        assert!(is_absent_with(&resolver, dir.path(), "late", None));
        let fresh = ModuleResolver::default();
        assert_eq!(resolve_with(&fresh, dir.path(), "", "shop.receipt"), None);
        assert_eq!(resolve_with(&fresh, dir.path(), "", "shop.note"), None);
        assert!(!is_absent_with(&fresh, dir.path(), "late", None));
    }
}
