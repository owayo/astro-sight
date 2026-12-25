//! 差分の前は取り込めた名前を、差分の後は取り込めなくなった import。
//!
//! 再公開を消す・宣言を別のファイルへ移す・ファイルを改名する変更では、宣言が残るので、宣言を比べるだけでは
//! 直し忘れた import に気付けない。変更前と変更後の木で import の先をたどり、前だけ取り込めるものを証拠にする。
//!
//! 証拠があるときだけ `api.rm` にする。先を決められない import は、どちらの木でも証拠に数えない。

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use aho_corasick::AhoCorasick;
use tree_sitter::Node;

use super::ApiSymbolCandidate;
use super::moved_members::Side;
use crate::commands::git_input::GitBlobBatch;
use crate::engine::parse_budget::{ParseBudget, map_with_budget};
use crate::engine::symbols::PythonModuleExportPolicy;
use crate::engine::{parser, refs};
use crate::language::LangId;
use crate::models::impact::DiffFile;
use crate::models::review::{MovedSymbol, StaleImportSite, StaleImports};
use crate::models::truncation::TruncationInfo;

mod js;
mod names;
mod python;

/// 出力に載せる行の数。
const MAX_SITES: usize = 5;

/// 差分の前と後の木。
struct Trees<'a> {
    dir: &'a Path,
    base: &'a GitBlobBatch,
    /// 差分のファイルの、変更前のパス。
    old: HashSet<&'a str>,
    /// 差分のファイルの、変更後のパス。
    new: HashSet<&'a str>,
    /// 変更後のパスから、改名する前のパスへ。
    old_path_of: HashMap<&'a str, &'a str>,
    /// 変更後の木の、解析の対象のファイル。
    files: OnceCell<Vec<String>>,
}

impl<'a> Trees<'a> {
    fn new(
        dir: &'a str,
        base: &'a GitBlobBatch,
        files: impl Iterator<Item = &'a DiffFile>,
    ) -> Self {
        let mut trees = Self {
            dir: Path::new(dir),
            base,
            old: HashSet::new(),
            new: HashSet::new(),
            old_path_of: HashMap::new(),
            files: OnceCell::new(),
        };
        for file in files {
            let path = |path: &'a str| (path != "/dev/null").then_some(path);
            let (old, new) = (path(&file.old_path), path(&file.new_path));
            trees.old.extend(old);
            trees.new.extend(new);
            trees.old_path_of.extend(new.zip(old));
        }
        trees
    }

    fn files(&self) -> &[String] {
        self.files.get_or_init(|| {
            let files = refs::collect_files(self.dir, None).unwrap_or_default();
            // サブモジュールは別のリポジトリなので、そこに残った import は数えない。
            let dir = self.dir.to_str();
            let submodules = dir.and_then(super::removed::current_gitlinks);
            let submodules = submodules.unwrap_or_default();
            let relative = |path: &PathBuf| {
                let path = path.strip_prefix(self.dir).ok()?;
                let is_inside = submodules.iter().any(|module| path.starts_with(module));
                let path = path.to_str().filter(|_| !is_inside)?;
                Some(crate::git_support::normalize_workspace_separators(path))
            };
            files.iter().filter_map(relative).collect()
        })
    }

    /// `ends` のどれかで終わるパスの、解析の対象のファイル。
    fn ending_with(&self, side: Side, ends: &[String]) -> Vec<String> {
        let files = self.files().iter().map(String::as_str);
        let old = self.old.iter().copied().filter(|_| side == Side::Old);
        let mut found: Vec<String> = files
            .filter(|path| self.has_file(side, path))
            .chain(old)
            .filter(|path| {
                ends.iter().any(|end| {
                    path.strip_suffix(end.as_str())
                        .is_some_and(|rest| rest.is_empty() || rest.ends_with('/'))
                })
            })
            .map(str::to_owned)
            .collect();
        found.sort_unstable();
        found.dedup();
        found
    }

    fn has_file(&self, side: Side, path: &str) -> bool {
        match side {
            Side::Old if self.old.contains(path) => true,
            Side::Old if self.new.contains(path) => false,
            Side::Old | Side::New => self.dir.join(path).is_file(),
        }
    }

    /// `path` (最後の `/` を除く) のディレクトリに、ファイルがあるか。
    fn has_directory(&self, side: Side, path: &str) -> bool {
        let is_inside = |file: &&str| {
            file.strip_prefix(path)
                .is_some_and(|rest| rest.starts_with('/'))
        };
        if side == Side::Old && self.old.iter().any(is_inside) {
            return true;
        }
        let entries = std::fs::read_dir(self.dir.join(path));
        entries.into_iter().flatten().flatten().any(|entry| {
            let name = entry.file_name();
            let inner = format!("{path}/{}", name.to_string_lossy());
            let is_added = || side == Side::Old && self.new.contains(inner.as_str());
            name != "__pycache__" && !is_added()
        })
    }

    fn read(&self, side: Side, path: &str) -> Option<parser::SourceBuf> {
        if side == Side::Old && self.old.contains(path) {
            return self.base.read(path).map(parser::SourceBuf::Vec);
        }
        if side == Side::Old && self.new.contains(path) {
            return None;
        }
        super::load_new_source(self.dir.to_str()?, path)
    }

    /// 差分で中身か場所の変わった、言語 `L` のファイル。テストに置いた宣言は、公開 API に数えない。
    fn changed<L: Language>(&self) -> Vec<&'a str> {
        let mut paths: Vec<&str> = self.old.iter().copied().collect();
        paths.retain(|path| super::removed_attribution::path_lang(path).is_some_and(L::reads));
        paths.retain(|path| !super::is_test_path(Path::new(path)));
        paths.sort_unstable();
        paths
    }
}

/// モジュールが公開する名前。
#[derive(Default)]
struct Published {
    /// 名前と、宣言の種類。別のモジュールの名前を取り次ぐだけなら `export`。
    names: BTreeMap<String, &'static str>,
    /// 公開名を引き継ぐモジュールの、書いてある経路 (`export * from`・`from … import *`)。
    forwarded: Vec<String>,
    /// Python の `import *` で渡す名前の決まり。
    policy: Option<PythonModuleExportPolicy>,
    /// 書いてあるもののほかにも、公開する名前がありうる。
    is_open: bool,
}

impl Published {
    fn add(&mut self, name: Option<String>, kind: &'static str) {
        match name {
            Some(name) => {
                self.names.insert(name, kind);
            }
            None => self.is_open = true,
        }
    }

    /// 名前を書かずに引き継ぐ側へ、`name` を渡すか。
    fn passes(&self, name: &str) -> Option<bool> {
        match &self.policy {
            Some(policy) => policy.name_is_exported(name),
            // `export *` は、既定の公開を渡さない。
            None => Some(name != "default"),
        }
    }
}

/// 別のモジュールから取り込む所。
struct Import {
    specifier: String,
    /// 公開名。モジュール全体なら `None`。
    name: Option<String>,
    /// 0 始まりの行。
    line: usize,
}

/// import の先。
#[derive(Clone)]
enum Targets {
    /// 探す場所にあるファイル。
    Files(Vec<String>),
    Unknown,
}

/// 名前を渡すモジュールまでの道筋。
enum Link {
    /// 取り込む先から、名前を公開するモジュールまで。`module` は、名前がモジュールを指すときの、そのファイル。
    Found {
        route: Vec<String>,
        module: Option<String>,
    },
    Missing,
    Unknown,
}

/// 言語ごとの、モジュールの読み方と探し方。
trait Language {
    fn reads(lang: LangId) -> bool;
    fn published(path: &str, root: Node<'_>, source: &[u8]) -> Published;
    /// ファイルの中の、経路と名前が `is_wanted` を満たす取り込む所。
    fn imports(
        root: Node<'_>,
        source: &[u8],
        is_wanted: &dyn Fn(&str, Option<&str>) -> bool,
    ) -> Vec<Import>;
    fn targets(&self, trees: &Trees<'_>, side: Side, importer: &str, specifier: &str) -> Targets;
    /// `path` のモジュールから、`name` の名前で取り込めるモジュールのファイル。
    fn submodule(trees: &Trees<'_>, side: Side, path: &str, name: &str) -> Option<String>;
    /// `impact` が追うので、ここでは出さない公開名か。
    fn is_left_to_impact(name: &str, kind: &str) -> bool;
    /// `path` のモジュールを指すファイルに、必ず現れる字句のどれか。
    fn words(path: &str) -> Vec<String>;
    /// `specifier` が、`words` のモジュールを指しうるか。
    fn may_name(specifier: &str, words: &[String]) -> bool;
    /// 先を決められない `specifier` が、`path` を指すように見えるか。
    fn resembles(&self, specifier: &str, path: &str) -> bool;
    /// 使う側が書くモジュールの名前。
    fn module_name(path: &str) -> String;
}

struct Linker<'a, L> {
    trees: &'a Trees<'a>,
    language: L,
    modules: HashMap<(Side, String), Option<Rc<Published>>>,
    /// 取り込む側のフォルダと経路から、その先へ。
    targets: HashMap<(Side, String, String), Targets>,
}

impl<L: Language> Linker<'_, L> {
    fn targets(&mut self, side: Side, importer: &str, specifier: &str) -> Targets {
        let folder = importer.rsplit_once('/').map_or("", |(folder, _)| folder);
        let key = (side, folder.to_owned(), specifier.to_owned());
        if let Some(known) = self.targets.get(&key) {
            return known.clone();
        }
        let targets = self.language.targets(self.trees, side, importer, specifier);
        self.targets.insert(key, targets.clone());
        targets
    }

    fn module(&mut self, side: Side, path: &str) -> Option<Rc<Published>> {
        let key = (side, path.to_owned());
        if let Some(known) = self.modules.get(&key) {
            return known.clone();
        }
        let read = || {
            let source = self.trees.read(side, path)?;
            let (tree, lang) = parser::parse_file(camino::Utf8Path::new(path), &source).ok()?;
            let published = L::published(path, tree.root_node(), &source);
            L::reads(lang).then(|| Rc::new(published))
        };
        // パッケージのディレクトリ。
        let module = match path.ends_with('/') {
            true => Some(Rc::default()),
            false => read(),
        };
        self.modules.insert(key, module.clone());
        module
    }

    fn provides(&mut self, side: Side, files: Vec<String>, name: &str) -> Link {
        let mut visited = HashSet::new();
        let mut pending: Vec<_> = files.into_iter().map(|file| vec![file]).collect();
        let mut is_unknown = false;
        while let Some(route) = pending.pop() {
            let Some(file) = route.last().filter(|file| visited.insert((*file).clone())) else {
                continue;
            };
            let Some(module) = self.module(side, file) else {
                is_unknown = true;
                continue;
            };
            if route.len() > 1 {
                match module.passes(name) {
                    Some(true) => {}
                    Some(false) => continue,
                    None => is_unknown = true,
                }
            }
            if module.names.contains_key(name) {
                let module = None;
                return Link::Found { route, module };
            }
            if let Some(module) = L::submodule(self.trees, side, file, name) {
                let module = Some(module);
                return Link::Found { route, module };
            }
            is_unknown |= module.is_open;
            for specifier in &module.forwarded {
                match self.targets(side, file, specifier) {
                    Targets::Files(files) => pending.extend(files.into_iter().map(|next| {
                        let mut route = route.clone();
                        route.push(next);
                        route
                    })),
                    Targets::Unknown => is_unknown = true,
                }
            }
        }
        if is_unknown {
            Link::Unknown
        } else {
            Link::Missing
        }
    }

    /// 変更前に `file` から取り込めた名前。決まらないものは入れない。
    fn names_before(&mut self, file: &str) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        let mut visited = HashSet::new();
        let mut pending = vec![(file.to_owned(), true)];
        while let Some((file, is_direct)) = pending.pop() {
            if !visited.insert(file.clone()) {
                continue;
            }
            let Some(module) = self.module(Side::Old, &file) else {
                continue;
            };
            let is_passed = |name: &&String| is_direct || module.passes(name) == Some(true);
            names.extend(module.names.keys().filter(is_passed).cloned());
            for specifier in &module.forwarded {
                if let Targets::Files(files) = self.targets(Side::Old, &file, specifier) {
                    pending.extend(files.into_iter().map(|file| (file, false)));
                }
            }
        }
        names
    }

    /// 差分のファイル `path` から取り込めなくなったもの。
    fn loss(&mut self, path: &str) -> Loss {
        if !self.trees.has_file(Side::New, path) {
            return Loss {
                is_gone: true,
                names: self.names_before(path),
            };
        }
        let before = self.module(Side::Old, path);
        let after = self.module(Side::New, path);
        let mut names: BTreeSet<String> = match (&before, &after) {
            // 引き継ぐモジュールの名前は、そのモジュールの側で比べる。
            (Some(before), Some(after)) if before.forwarded == after.forwarded => {
                before.names.keys().cloned().collect()
            }
            _ => self.names_before(path),
        };
        names.retain(|name| {
            matches!(
                self.provides(Side::New, vec![path.to_owned()], name),
                Link::Missing
            )
        });
        Loss {
            is_gone: false,
            names,
        }
    }

    /// `import` が、変更前だけ取り込めたか。取り込めたなら、名前を渡さなくなったモジュールを返す。
    fn broken(&mut self, importer: &str, import: &Import) -> Option<Export> {
        let before = self.trees.old_path_of.get(importer).copied();
        let before = before.unwrap_or(importer);
        let specifier = &import.specifier;
        let old = self.targets(Side::Old, before, specifier);
        let new = self.targets(Side::New, importer, specifier);
        let (Targets::Files(old), Targets::Files(new)) = (old, new) else {
            return None;
        };
        let link = match &import.name {
            Some(name) => self.provides(Side::Old, old.clone(), name),
            None => Link::Unknown,
        };
        if new.is_empty() {
            // 取り込む側だけを移したときは、元のモジュールが残っている。
            let is_gone = |file: &&String| !self.trees.has_file(Side::New, file);
            let file = old.iter().find(is_gone)?.clone();
            let name = import.name.clone();
            let name = name.filter(|_| matches!(link, Link::Found { .. }));
            return Some(Export { file, name });
        }
        let name = import.name.as_deref()?;
        let Link::Found { route, module } = link else {
            return None;
        };
        if !matches!(self.provides(Side::New, new, name), Link::Missing) {
            return None;
        }
        if let Some(file) = module {
            // `from shop import rates` の `rates`。
            let name = None;
            return (route.len() == 1).then_some(Export { file, name });
        }
        let file = route.into_iter().rev().find(|file| {
            let is_missing = |link| matches!(link, Link::Missing);
            !self.trees.has_file(Side::New, file)
                || is_missing(self.provides(Side::New, vec![file.clone()], name))
        })?;
        // 途中のモジュールが無くなったときは、それを直に取り込む所で出す。
        self.trees.has_file(Side::New, &file).then(|| Export {
            file,
            name: Some(name.to_owned()),
        })
    }
}

/// 差分のファイルから取り込めなくなったもの。
struct Loss {
    /// ファイルごと無くなった。
    is_gone: bool,
    names: BTreeSet<String>,
}

/// ファイルと、その公開名。モジュール全体なら名前は無い。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Export {
    file: String,
    name: Option<String>,
}

#[derive(Default)]
pub(super) struct BrokenImports {
    /// 取り込めなくなったものと、残った行。
    sites: BTreeMap<Export, BTreeSet<(String, usize)>>,
    /// 公開名の種類。
    kinds: HashMap<Export, &'static str>,
    /// 使う側の書く修飾名。宣言そのものは残るので、`api.rm` に新しく出すときの名前にする。
    labels: HashMap<Export, String>,
    /// 無くなったファイルの、使う側が書くモジュールの名前。
    modules: HashMap<String, String>,
    /// 取り込む行の残っていない、消した再公開。
    unused: Vec<Export>,
    /// 取り込めなくなったものを指すように見えて、先を決められない行。ファイルごとに、(取り込む側, 行, 経路)。
    unresolved: BTreeMap<String, BTreeSet<(String, usize, String)>>,
}

impl BrokenImports {
    pub(super) fn find(
        dir: &str,
        base: &GitBlobBatch,
        files: &[DiffFile],
        renames: &[DiffFile],
    ) -> Self {
        let mut found = Self::default();
        // 変えたファイルだけを展開した木では、残った行を探せない。
        let marker = crate::git_support::API_SNAPSHOT_MARKER;
        if crate::git_support::snapshot_tree(dir, marker).is_some() {
            return found;
        }
        let trees = Trees::new(dir, base, files.iter().chain(renames));
        found.read(&trees, js::Js::new(dir));
        found.read(&trees, python::Python);
        names::read(&trees, &mut found);
        found
    }

    fn read<L: Language>(&mut self, trees: &Trees<'_>, language: L) {
        let mut linker = Linker {
            trees,
            language,
            modules: HashMap::new(),
            targets: HashMap::new(),
        };
        let losses: Vec<(&str, Loss)> = trees
            .changed::<L>()
            .into_iter()
            .map(|path| (path, linker.loss(path)))
            .filter(|(_, loss)| loss.is_gone || !loss.names.is_empty())
            .collect();
        if losses.is_empty() {
            return;
        }
        let mut wanted = Wanted::default();
        for (path, loss) in &losses {
            let before = linker.module(Side::Old, path);
            for name in &loss.names {
                let kind = before.as_ref().and_then(|module| module.names.get(name));
                match kind {
                    Some(kind) if L::is_left_to_impact(name, kind) => {}
                    Some(&"import") => {
                        wanted.borrowed.insert(name.clone());
                        wanted.lenders.extend(L::words(path));
                    }
                    _ => {
                        wanted.names.insert(name.clone());
                    }
                }
            }
            if loss.is_gone || loss.names.contains("default") {
                wanted.words.extend(L::words(path));
            }
        }
        for words in [&mut wanted.words, &mut wanted.lenders] {
            words.retain(|word| !word.is_empty());
        }
        for (importer, imports) in importers::<L>(trees, &wanted) {
            for import in imports {
                let Some(export) = linker.broken(&importer, &import) else {
                    self.note_unresolved(&mut linker, &losses, &importer, &import);
                    continue;
                };
                let kind = export.name.as_ref().and_then(|name| {
                    let module = linker.module(Side::Old, &export.file)?;
                    Some((name.clone(), *module.names.get(name)?))
                });
                if kind.is_some_and(|(name, kind)| L::is_left_to_impact(&name, kind)) {
                    continue;
                }
                self.add(export, &importer, import.line);
            }
        }
        for (path, loss) in losses {
            if loss.is_gone {
                let name = L::module_name(path);
                self.modules.insert(path.to_owned(), name);
            }
            let before = linker.module(Side::Old, path);
            for (name, kind) in before.iter().flat_map(|module| &module.names) {
                let export = Export {
                    file: path.to_owned(),
                    name: Some(name.clone()),
                };
                let is_unused = !loss.is_gone
                    && *kind == "export"
                    && loss.names.contains(name)
                    && !self.unresolved.contains_key(path)
                    && !self.sites.contains_key(&export);
                if is_unused {
                    self.unused.push(export.clone());
                }
                self.kinds.insert(export, kind);
            }
        }
    }

    /// `importer` の `line` 行を、直し忘れとして覚える。
    fn add(&mut self, export: Export, importer: &str, line: usize) {
        if export.file != importer {
            let sites = self.sites.entry(export).or_default();
            sites.insert((importer.to_owned(), line));
        }
    }

    /// 先を決められない import が、取り込めなくなったものを指すように見えれば覚える。
    fn note_unresolved<L: Language>(
        &mut self,
        linker: &mut Linker<'_, L>,
        losses: &[(&str, Loss)],
        importer: &str,
        import: &Import,
    ) {
        let specifier = &import.specifier;
        if !matches!(
            linker.targets(Side::New, importer, specifier),
            Targets::Unknown
        ) {
            return;
        }
        let is_lost = |loss: &Loss| match &import.name {
            Some(name) => loss.names.contains(name),
            None => loss.is_gone,
        };
        let found = losses.iter().find(|(path, loss)| {
            is_lost(loss) && *path != importer && linker.language.resembles(specifier, path)
        });
        if let Some((path, _)) = found {
            let lines = self.unresolved.entry((*path).to_owned()).or_default();
            lines.insert((importer.to_owned(), import.line, specifier.clone()));
        }
    }

    /// 先を決められず、直し忘れかを確かめられなかった import の申告。
    pub(super) fn notices(&self) -> impl Iterator<Item = TruncationInfo> {
        self.unresolved.iter().map(|(path, lines)| {
            let examples: Vec<String> = lines
                .iter()
                .take(MAX_SITES)
                .map(|(file, line, specifier)| format!("{file}:{} from {specifier:?}", line + 1))
                .collect();
            TruncationInfo::unresolved_imports(path, lines.len(), &examples)
        })
    }

    /// 証拠のある削除と移動を、`removed` にまとめる。
    pub(super) fn settle(
        self,
        added_before: &[ApiSymbolCandidate],
        added: &mut Vec<ApiSymbolCandidate>,
        moved: &mut Vec<MovedSymbol>,
        removed: &mut Vec<ApiSymbolCandidate>,
        dead: &mut Vec<ApiSymbolCandidate>,
    ) -> HashMap<(String, String), StaleImports> {
        let mut stale: BTreeMap<(String, String), BTreeSet<(String, usize)>> = BTreeMap::new();
        for (Export { file, name }, sites) in self.sites {
            let module = self.modules.get(&file);
            let is_same = |candidate: &ApiSymbolCandidate| {
                candidate.file == file && Some(&candidate.name) == name.as_ref()
            };
            let is_moved =
                |symbol: &MovedSymbol| symbol.from == file && Some(&symbol.name) == name.as_ref();
            if let Some(index) = dead.iter().position(is_same) {
                removed.push(dead.remove(index));
            } else if let Some(index) = moved.iter().position(is_moved) {
                let symbol = moved.remove(index);
                let is_target = |candidate: &&ApiSymbolCandidate| {
                    candidate.file == symbol.to && candidate.name == symbol.name
                };
                added.extend(added_before.iter().find(is_target).cloned());
                removed.push(candidate(&symbol.from, &symbol.name, &symbol.kind));
            } else if !removed.iter().any(is_same) {
                let export = Export {
                    file: file.clone(),
                    name: name.clone(),
                };
                let (name, kind) = match (module, &name) {
                    // 無くなったファイルは、名前ごとに分けない。
                    (Some(module), _) => (module, "module"),
                    (None, Some(name)) => (
                        self.labels.get(&export).unwrap_or(name),
                        self.kinds.get(&export).copied().unwrap_or("export"),
                    ),
                    (None, None) => continue,
                };
                let is_known = |candidate: &ApiSymbolCandidate| {
                    candidate.file == file && candidate.name == *name
                };
                if !removed.iter().any(is_known) {
                    removed.push(candidate(&file, name, kind));
                }
                let key = (file.clone(), name.clone());
                stale.entry(key).or_default().extend(sites);
                continue;
            }
            let key = (file.clone(), name.unwrap_or_default());
            stale.entry(key).or_default().extend(sites);
        }
        for Export { file, name } in self.unused {
            let Some(name) = name else { continue };
            let is_same =
                |candidate: &&ApiSymbolCandidate| candidate.file == file && candidate.name == name;
            let is_moved = |symbol: &MovedSymbol| symbol.from == file && symbol.name == name;
            if removed.iter().chain(&*dead).find(is_same).is_none() && !moved.iter().any(is_moved) {
                dead.push(candidate(&file, &name, "export"));
            }
        }
        let stale = stale.into_iter().map(|(key, sites)| {
            let observed = sites.len();
            let sites: Vec<StaleImportSite> = sites
                .into_iter()
                .take(MAX_SITES)
                .map(|(file, line)| StaleImportSite { file, line })
                .collect();
            let omitted = observed - sites.len();
            (
                key,
                StaleImports {
                    observed,
                    omitted,
                    sites,
                },
            )
        });
        stale.collect()
    }
}

fn candidate(file: &str, name: &str, kind: &str) -> ApiSymbolCandidate {
    ApiSymbolCandidate {
        name: name.to_owned(),
        inline_module: None,
        kind: kind.to_owned(),
        file: file.to_owned(),
        signature: String::new(),
    }
}

/// 探す取り込み方。
#[derive(Default)]
struct Wanted {
    /// 取り込めなくなった公開名。
    names: BTreeSet<String>,
    /// 無くなったモジュールを指す経路に現れる字句。
    words: Vec<String>,
    /// モジュールが自分で使うために取り込んでいた名前。よくある名前なので、`lenders` と一緒に現れる
    /// ファイルだけを読む。
    borrowed: BTreeSet<String>,
    /// `borrowed` のモジュールを指す経路に現れる字句。
    lenders: Vec<String>,
}

/// 変更後の木から、`wanted` のどれかを取り込みうる所を集める。
fn importers<L: Language>(trees: &Trees<'_>, wanted: &Wanted) -> Vec<(String, Vec<Import>)> {
    let matcher = |words: Vec<&String>| {
        let matcher = AhoCorasick::new(&words).ok();
        matcher.filter(|_| !words.is_empty())
    };
    let direct = matcher(wanted.names.iter().chain(&wanted.words).collect());
    let borrowed = matcher(wanted.borrowed.iter().collect());
    let lenders = matcher(wanted.lenders.iter().collect());
    let has = |matcher: &Option<AhoCorasick>, source: &[u8]| {
        matcher.as_ref().is_some_and(|words| words.is_match(source))
    };
    let is_wanted = |specifier: &str, name: Option<&str>| {
        name.is_some_and(|name| {
            wanted.names.contains(name)
                || wanted.borrowed.contains(name) && L::may_name(specifier, &wanted.lenders)
        }) || L::may_name(specifier, &wanted.words)
    };
    scan(trees, L::reads, |path, source| {
        if !has(&direct, source) && !(has(&borrowed, source) && has(&lenders, source)) {
            return None;
        }
        let (tree, _) = parser::parse_file(camino::Utf8Path::new(path), source).ok()?;
        let imports = L::imports(tree.root_node(), source, &is_wanted);
        (!imports.is_empty()).then_some(imports)
    })
}

/// 変更後の木の、`is_read` の言語のファイルを `read` で読み、パスの順に並べる。大きいファイルは、同時に
/// 読む数を抑える。
fn scan<T: Send + Sync>(
    trees: &Trees<'_>,
    is_read: impl Fn(LangId) -> bool,
    read: impl Fn(&str, &[u8]) -> Option<T> + Sync,
) -> Vec<(String, T)> {
    let dir = trees.dir;
    let read = |path: &&String| {
        let absolute = dir.join(path);
        let source = parser::read_file(camino::Utf8Path::from_path(&absolute)?).ok()?;
        Some(((*path).clone(), read(path, &source)?))
    };
    let size = |path: &&String| {
        let metadata = std::fs::metadata(dir.join(path));
        metadata.map_or(0, |metadata| metadata.len())
    };
    let is_source =
        |path: &&String| refs::detect_source_lang(&dir.join(path)).is_some_and(&is_read);
    let files: Vec<&String> = trees.files().iter().filter(is_source).collect();
    let pool = refs::build_bounded_pool().ok();
    let scanned = pool
        .and_then(|pool| {
            pool.install(|| map_with_budget(&files, ParseBudget::default(), size, read).ok())
        })
        .unwrap_or_else(|| files.iter().map(read).collect());
    let mut found: Vec<_> = scanned.into_iter().flatten().collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

/// JavaScript・TypeScript の import の先を、差分の前と後の木で調べる。
pub(super) struct JsTargets<'a> {
    trees: Trees<'a>,
    js: js::Js<'a>,
}

impl<'a> JsTargets<'a> {
    pub(super) fn new(
        dir: &'a str,
        base: &'a GitBlobBatch,
        files: &'a [DiffFile],
        renames: &'a [DiffFile],
    ) -> Self {
        Self {
            trees: Trees::new(dir, base, files.iter().chain(renames)),
            js: js::Js::new(dir),
        }
    }

    /// `importer` に書いた `specifier` の先が 1 つに決まれば、そのファイル。
    pub(super) fn only(&self, side: Side, importer: &str, specifier: &str) -> Option<String> {
        let importer = match side {
            Side::Old => self.trees.old_path_of.get(importer).copied(),
            Side::New => None,
        }
        .unwrap_or(importer);
        match self.js.targets(&self.trees, side, importer, specifier) {
            Targets::Files(mut files) if files.len() == 1 => files.pop(),
            Targets::Files(_) | Targets::Unknown => None,
        }
    }
}
