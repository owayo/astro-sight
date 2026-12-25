//! 差分の中の package の lib crate を、版 (旧 = base、新 = 作業ツリー) ごとに開く (Issue #300)。
//!
//! module のファイルは、crate root (`src/lib.rs`) から `mod` 宣言をたどって引く: inline の module、
//! `name.rs` と `name/mod.rs` (両方あるか、どちらも無ければ決められない)、静的な `#[path = "…"]`
//! (Rust reference の規則。`#[path]` で開いたファイルは `mod.rs` と同じ扱い)。`cfg_attr` の中の
//! `path` や、`#[path]` の付いた inline module の中の `mod x;` は決められない。差分に無いパスは旧新で
//! 同じ中身なので、索引を旧新で共有する。

use super::parsed_files::{FileKey, Side};
use super::*;
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

/// ファイルを開いた結果 (共有する)。
#[derive(Clone)]
enum Cached {
    File(File),
    /// 構文エラー。
    Unparsed,
    /// 無い・読めない。
    Missing,
}

/// crate root から `mod` 宣言をたどってファイルを開く上限 (ファイル → module の逆引きの木)。
const MAX_TREE_FILES: usize = 10_000;

/// ファイル → (module の経路, `mod.rs` と同じ扱いか) の木。
type ModuleTree = HashMap<String, Vec<(Vec<String>, bool)>>;

/// module の経路を crate root から `mod` 宣言でたどった結果。
pub(crate) enum Located {
    /// 中身のファイルと、ファイルの中の inline module の経路。
    Found(File, Vec<String>),
    /// その経路の module が無い。
    Absent,
    /// たどれない (場所を決められない・読めない・構文エラー・条件で分けた別々の中身)。
    Unknown,
}

/// 版の、package の lib crate。
pub(crate) struct CrateVersion<'a> {
    /// lib root のパス (`dir` 相対)。
    root: String,
    /// この版のパスの中身 (無ければ None)。
    read: SourceReader<'a>,
    /// 差分の中のパスを読む版 (旧か新か)。
    side: Side,
    /// 差分の中のパス (旧新とも)。ほかのパスは旧新で同じ中身なので、索引を旧新で共有する。
    changed: Rc<HashSet<String>>,
    /// 差分に無いファイルの索引 (旧新で共有)。
    shared: Rc<RefCell<HashMap<FileKey, Cached>>>,
    /// この版の差分の中のファイルの索引。
    own: RefCell<HashMap<FileKey, Cached>>,
    /// パスの有無。
    exists: RefCell<HashMap<String, bool>>,
    /// crate root から全ての `mod` 宣言をたどった木。必要になったときに作る。たどれなければ None。
    tree: OnceCell<Option<ModuleTree>>,
    /// ファイルの module の置き場と条件 (Issue #305)。必要になったときに作る。
    placements: OnceCell<super::placements::Placements>,
    /// 開いたファイルの読んだ量 (索引を作ったときだけ数える)。
    bytes: std::cell::Cell<usize>,
    /// 新しく開くファイルの大きさの上限 (1 つ, 合計)。超えるファイルは解析せず、開けないことにする
    /// (覚えない)。
    limit: std::cell::Cell<Option<(usize, usize)>>,
    /// 上限で開かなかったファイルがある。
    limited: std::cell::Cell<bool>,
    /// 検出の間に読んで解析したファイル (ほかの版・用途と使い回す)。構文木を並列に解放するので、最後に捨てる。
    parsed: Rc<ParsedFiles<'a>>,
}

impl<'a> CrateVersion<'a> {
    fn new(
        root: String,
        read: SourceReader<'a>,
        side: Side,
        parsed: Rc<ParsedFiles<'a>>,
        changed: Rc<HashSet<String>>,
        shared: Rc<RefCell<HashMap<FileKey, Cached>>>,
    ) -> Self {
        Self {
            root,
            read,
            side,
            parsed,
            changed,
            shared,
            own: RefCell::new(HashMap::new()),
            exists: RefCell::new(HashMap::new()),
            tree: OnceCell::new(),
            placements: OnceCell::new(),
            bytes: std::cell::Cell::new(0),
            limit: std::cell::Cell::new(None),
            limited: std::cell::Cell::new(false),
        }
    }

    /// 同じ版の別 target のソースを列挙する。manifest や module を変更した場合と、木をたどれない場合は None。
    pub(crate) fn unchanged_target_files(
        &self,
        manifest: &str,
        root: String,
    ) -> Option<BTreeSet<String>> {
        if self.changed.contains(manifest) {
            return None;
        }
        let target = CrateVersion::new(
            root,
            Box::new(|path| self.read(path)),
            self.side,
            self.parsed.clone(),
            self.changed.clone(),
            self.shared.clone(),
        );
        let placements = target.placements();
        if placements.incomplete.is_some() || !placements.unknown.is_empty() {
            return None;
        }
        let mut paths = BTreeSet::new();
        for placement in placements.files.values().flatten() {
            placement.index.as_ref()?;
            if self.changed.contains(&placement.file) {
                return None;
            }
            paths.insert(placement.file.clone());
        }
        Some(paths)
    }

    /// crate root のパス (`dir` 相対)。
    pub(crate) fn root_path(&self) -> &str {
        &self.root
    }

    /// 新しく開くファイルの大きさの上限 (1 つ, 合計) を置く・外す。
    pub(crate) fn set_limit(&self, limit: Option<(usize, usize)>) {
        self.limit.set(limit);
    }

    /// 上限で開かなかったファイルがあるか。
    pub(crate) fn limited(&self) -> bool {
        self.limited.get()
    }

    /// ファイルの module の置き場と条件 (Issue #305)。
    pub(crate) fn placements(&self) -> &super::placements::Placements {
        self.placements
            .get_or_init(|| super::placements::walk(self))
    }

    /// パス `path` の中身 (この版)。
    pub(crate) fn read(&self, path: &str) -> Option<Vec<u8>> {
        (self.read)(path)
    }

    /// この版の package `package` の lib target の edition (決められなければ None)。
    pub(crate) fn edition(
        &self,
        package: &str,
    ) -> Option<crate::engine::rust_edition::RustEdition> {
        use crate::engine::rust_edition::{ManifestUnreadable, library_edition};
        library_edition(std::path::Path::new(package), |manifest| {
            let path = manifest.to_str().ok_or(ManifestUnreadable)?;
            Ok(self.read(&crate::git_support::normalize_workspace_separators(path)))
        })
    }

    /// この版の package `package` の lib target の extern prelude に入る crate の名前
    /// ([`lib_extern_prelude`])。manifest を読めなければ None。
    pub(crate) fn extern_prelude(&self, package: &str) -> Option<HashSet<String>> {
        lib_extern_prelude(self.read(&manifest_path(package)))
    }

    /// パス `path` の中身を読む版 (差分に無いパスは旧新で同じ)。
    fn side_of(&self, path: &str) -> Side {
        if self.changed.contains(path) {
            self.side
        } else {
            Side::Both
        }
    }

    /// パス `path` がこの版にあるか。
    fn exists(&self, path: &str) -> bool {
        if let Some(&known) = self.exists.borrow().get(path) {
            return known;
        }
        let found = self
            .parsed
            .exists(self.side_of(path), path)
            .unwrap_or_else(|| (self.read)(path).is_some());
        self.exists.borrow_mut().insert(path.to_owned(), found);
        found
    }

    /// パス `path` のファイルを、module の経路 `module` のファイルとして開く。
    fn open(&self, path: &str, module: Vec<String>, mod_rs: bool) -> Opened {
        let side = self.side_of(path);
        let shared = side == Side::Both;
        let key = (path.to_owned(), module, mod_rs);
        let cached = if shared {
            self.shared.borrow().get(&key).cloned()
        } else {
            self.own.borrow().get(&key).cloned()
        };
        let cached = if let Some(cached) = cached {
            cached
        } else {
            // 解析済みのファイルは読み直さない。大きさの上限は、読んだときと同じに数える。
            let known = self.parsed.file(side, path);
            let source = match &known {
                Some(_) => None,
                None => (self.read)(path),
            };
            let length = known
                .as_ref()
                .map(|file| file.source.len())
                .or(source.as_ref().map(Vec::len));
            // 上限を超えるファイルは解析せず、覚えない (上限を外した後の比較で開けるように)。
            if let (Some(length), Some((per_file, total))) = (length, self.limit.get())
                && (length > per_file || self.bytes.get() + length > total)
            {
                self.limited.set(true);
                return Opened::Unknown;
            }
            self.bytes.set(self.bytes.get() + length.unwrap_or(0));
            let file = known.or_else(|| Some(self.parsed.parse(side, path, source?)));
            let opened = match file {
                None => Cached::Missing,
                Some(file) => match self.parsed.index(side, &key, &file) {
                    Some(index) => Cached::File(index),
                    None => Cached::Unparsed,
                },
            };
            if shared {
                self.shared.borrow_mut().insert(key, opened.clone());
            } else {
                self.own.borrow_mut().insert(key, opened.clone());
            }
            opened
        };
        match cached {
            Cached::File(file) => Opened::File(file),
            // 差分に無いファイルの構文エラーは旧新で同じ。
            Cached::Unparsed if shared => Opened::Unparsed(path.to_owned()),
            _ => Opened::Unknown,
        }
    }

    /// module の経路 `module` を crate root から `mod` 宣言でたどる。
    pub(crate) fn locate_scope(&self, module: &[String]) -> Located {
        let Opened::File(mut file) = self.root() else {
            return Located::Unknown;
        };
        let mut scope: Vec<String> = Vec::new();
        for segment in module {
            let declarations = file.module_declarations(&scope, segment);
            if declarations.is_empty() {
                return Located::Absent;
            }
            if file.has_inline_module(&scope, segment) {
                // 条件で分けた別のファイルの宣言もあれば、どちらの中身か決められない。
                if declarations.iter().any(|declaration| !declaration.inline) {
                    return Located::Unknown;
                }
                scope.push(segment.clone());
                continue;
            }
            let mut found: Option<File> = None;
            for declaration in declarations {
                if declaration.inline {
                    return Located::Unknown;
                }
                match self.child(&file, &scope, segment, declaration) {
                    Opened::File(child) => {
                        if found
                            .as_ref()
                            .is_some_and(|known| known.path() != child.path())
                        {
                            return Located::Unknown;
                        }
                        found = Some(child);
                    }
                    _ => return Located::Unknown,
                }
            }
            let Some(child) = found else {
                return Located::Unknown;
            };
            file = child;
            scope.clear();
        }
        Located::Found(file, scope)
    }

    /// ファイル `path` を、この版の module のファイルとして開く。パスの規約の経路を crate root から
    /// たどってそのファイルに着けば、たどって開いた索引 (`#[path]` で開いたファイルの、中の `mod` の
    /// 探し方を保つ)。着かなければ crate root から全ての `mod` 宣言をたどった木で引く (`#[path]`)。1 つの
    /// module に決まらなければ Unknown。
    pub(crate) fn open_file(&self, path: &str) -> Opened {
        if let Some((_, module)) = source_module_path(path)
            && let Located::Found(file, scope) = self.locate_scope(&module)
            && scope.is_empty()
            && file.path() == path
        {
            return Opened::File(file);
        }
        match self.tree_entries(path).as_deref() {
            Some([(module, mod_rs)]) => self.open(path, module.clone(), *mod_rs),
            _ => Opened::Unknown,
        }
    }

    /// 木で引いた、ファイル `path` の module の経路と `mod.rs` と同じ扱いか (どの module にも使われて
    /// いなければ空)。木をたどれなければ None。
    fn tree_entries(&self, path: &str) -> Option<Vec<(Vec<String>, bool)>> {
        let tree = self.tree.get_or_init(|| self.walk_tree());
        Some(tree.as_ref()?.get(path).cloned().unwrap_or_default())
    }

    /// 木で引いた、ファイル `path` の module の経路 (どの module にも使われていなければ空)。木を
    /// たどれなければ None。
    pub(crate) fn tree_modules(&self, path: &str) -> Option<Vec<Vec<String>>> {
        Some(
            self.tree_entries(path)?
                .into_iter()
                .map(|(module, _)| module)
                .collect(),
        )
    }

    /// crate root から全ての `mod` 宣言をたどった、ファイル → module の経路。構文エラーのファイルも
    /// 入れる (中の宣言はたどれない)。場所を決められない宣言があるか、上限を超えれば None。
    fn walk_tree(&self) -> Option<ModuleTree> {
        let mut tree: ModuleTree = HashMap::new();
        let Opened::File(root) = self.root() else {
            return None;
        };
        self.open_ahead(&root);
        let mut pending = vec![root];
        let mut seen: HashSet<(String, Vec<String>)> = HashSet::new();
        while let Some(file) = pending.pop() {
            let module = file.file_module()?.to_vec();
            if !seen.insert((file.path().to_owned(), module.clone())) {
                continue;
            }
            if seen.len() > MAX_TREE_FILES {
                return None;
            }
            tree.entry(file.path().to_owned())
                .or_default()
                .push((module.clone(), file.mod_rs));
            let scopes: Vec<Vec<String>> = file.scope_paths().cloned().collect();
            for scope in scopes {
                for name in file.scope_names(&scope) {
                    for declaration in file.module_declarations(&scope, &name) {
                        if declaration.inline {
                            continue;
                        }
                        let mut child_module = module.clone();
                        child_module.extend(scope.iter().cloned());
                        child_module.push(name.clone());
                        match self.child(&file, &scope, &name, declaration) {
                            Opened::File(child) => pending.push(child),
                            Opened::Unparsed(path) => {
                                let mod_rs = matches!(declaration.path, ModuleSource::Path(_))
                                    || path.ends_with("/mod.rs");
                                tree.entry(path).or_default().push((child_module, mod_rs));
                            }
                            Opened::Unknown => return None,
                        }
                    }
                }
            }
        }
        Some(tree)
    }

    /// crate root `root` から `mod` の宣言をたどって開くファイルを、入れ子の段ごとに並列に読んで解析しておく。
    /// どのファイルを開くかと、開けないときの扱いは [`Self::walk_tree`] が 1 つずつ決め直す。
    fn open_ahead(&self, root: &File) {
        let mut seen: HashSet<FileKey> = HashSet::new();
        let mut level = vec![root.clone()];
        while !level.is_empty() && seen.len() <= MAX_TREE_FILES {
            let mut declarations = Vec::new();
            for parent in &level {
                for scope in parent.scope_paths() {
                    for name in parent.scope_names(scope) {
                        for declaration in parent.module_declarations(scope, &name) {
                            let places = (!declaration.inline)
                                .then(|| child_places(parent, scope, &name, declaration))
                                .flatten()
                                .unwrap_or_default();
                            if places.iter().any(|place| seen.insert(place.clone())) {
                                declarations.push(
                                    places
                                        .into_iter()
                                        .map(|place| (self.side_of(&place.0), place))
                                        .collect(),
                                );
                            }
                        }
                    }
                }
            }
            level = self.parsed.open_all(declarations, |path| (self.read)(path));
        }
    }
}

/// ファイル `parent` のスコープ `scope` の、中身が別のファイルの `mod name;` の宣言 `declaration` の、中身の置き場の候補
/// (`#[path]` の 1 つか、`name.rs` と `name/mod.rs`)。場所を決められなければ None。
fn child_places(
    parent: &DependencyIndex,
    scope: &[String],
    name: &str,
    declaration: &ModuleDeclaration,
) -> Option<Vec<FileKey>> {
    let parent_module = parent.file_module()?;
    // `#[path]` の付いた inline module の中の `mod x;` は、場所の規則を確かめていない。
    if parent.scope_has_path_attribute(scope) {
        return None;
    }
    let mut module = parent_module.to_vec();
    module.extend(scope.iter().cloned());
    module.push(name.to_owned());
    let dir = parent_dir(parent.path());
    // 中の `mod x;` を探すディレクトリ: crate root・`mod.rs`・`#[path]` で開いたファイルはその
    // ディレクトリ、ほかはファイルの名前のディレクトリ。inline module の名前を続ける。
    let mut base = if parent.mod_rs {
        dir.to_owned()
    } else {
        let stem = parent
            .path()
            .rsplit('/')
            .next()
            .and_then(|file| file.strip_suffix(".rs"))
            .unwrap_or_default();
        if dir.is_empty() {
            stem.to_owned()
        } else {
            format!("{dir}/{stem}")
        }
    };
    for segment in scope {
        if !base.is_empty() {
            base.push('/');
        }
        base.push_str(segment);
    }
    match &declaration.path {
        ModuleSource::Unknown => None,
        ModuleSource::Path(value) => {
            // ファイル直下の `#[path]` はファイルのディレクトリから、inline module の中は上の
            // ディレクトリから。
            let from = if scope.is_empty() { dir } else { base.as_str() };
            Some(vec![(join_path(from, value)?, module, true)])
        }
        ModuleSource::Default => Some(vec![
            (
                join_path(&base, &format!("{name}.rs"))?,
                module.clone(),
                false,
            ),
            (join_path(&base, &format!("{name}/mod.rs"))?, module, true),
        ]),
    }
}

/// `dir` 相対のパス `path` の親のディレクトリ (無ければ空)。
pub(crate) fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// ディレクトリ `dir` と相対のパス `relative` をつなぎ、`.`・`..` を畳む。`dir` の外 (リポジトリの外)
/// へ出るか、絶対パス・`\` を含むパスなら None。
pub(crate) fn join_path(dir: &str, relative: &str) -> Option<String> {
    if relative.is_empty()
        || relative.starts_with('/')
        || relative.contains('\\')
        || relative.contains(':')
    {
        return None;
    }
    let mut parts: Vec<&str> = dir.split('/').filter(|part| !part.is_empty()).collect();
    for part in relative.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    let path = parts.join("/");
    crate::engine::impact::is_safe_diff_path(&path).then_some(path)
}

impl CrateFiles for CrateVersion<'_> {
    fn root(&self) -> Opened {
        self.open(&self.root.clone(), Vec::new(), true)
    }

    fn child(
        &self,
        parent: &DependencyIndex,
        scope: &[String],
        name: &str,
        declaration: &ModuleDeclaration,
    ) -> Opened {
        let Some(mut places) = child_places(parent, scope, name, declaration) else {
            return Opened::Unknown;
        };
        // 2 つの候補 (`name.rs` と `name/mod.rs`) は、片方だけがあるときに決まる。
        if places.len() > 1 {
            places.retain(|(path, ..)| self.exists(path));
        }
        match <[FileKey; 1]>::try_from(places) {
            Ok([(path, module, mod_rs)]) => self.open(&path, module, mod_rs),
            Err(_) => Opened::Unknown,
        }
    }
}

/// 旧新の lib crate と、束縛の変化 (Issue #300)。
pub(crate) struct CratePair<'a> {
    pub(crate) old: CrateVersion<'a>,
    pub(crate) new: CrateVersion<'a>,
    /// 束縛の変わり得る名前と module。
    pub(crate) changes: ChangeSet,
    /// 移した定義。
    pub(crate) moves: MoveMap,
    /// 変わった束縛を名指し得る、比べ直すファイル (旧いパス, 新しいパス)。差分に無いファイルと、
    /// 内容が同じ rename。
    pub(crate) dependents: Vec<(String, String)>,
    /// 比べ直すファイルを探し切れなかった理由。
    pub(crate) incomplete: Option<String>,
    /// 2 つ以上の module に使うファイル (どの module として比べるか決められない)。
    multi_placed: HashSet<String>,
    /// 束縛が旧新で変わり、上の束縛の変化と比べ直すファイルを求めた (Issue #300)。
    dependencies: bool,
    /// module の置き場の条件に効く入力 ([`DependencyIndex::module_condition_fingerprint`]) が旧新で
    /// 変わった (Issue #305)。
    pub(crate) module_conditions: bool,
    /// 再公開に効く `use` ([`super::exports::reexport_fingerprint`]) が旧新で変わった (Issue #306・#318)。
    pub(crate) reexports: bool,
    /// package (いちばん近い `Cargo.toml` のあるディレクトリ)。
    pub(crate) package: String,
}

impl CratePair<'_> {
    /// 比べるファイル (旧いパス `old_path`、新しいパス `new_path`) の旧新の索引。どちらかの版で module を
    /// 決められなければ None。
    pub(crate) fn current_files(&self, old_path: &str, new_path: &str) -> Option<(File, File)> {
        if self.multi_placed.contains(old_path) || self.multi_placed.contains(new_path) {
            return None;
        }
        let Opened::File(old) = self.old.open_file(old_path) else {
            return None;
        };
        let Opened::File(new) = self.new.open_file(new_path) else {
            return None;
        };
        Some((old, new))
    }

    /// 比べるファイルが、旧新のどちらかの版で lib crate の module になり得るか (木で引けて、どの module
    /// にも使われていなければなり得ない)。
    pub(crate) fn may_contain(&self, old_path: &str, new_path: &str) -> bool {
        self.multi_placed.contains(old_path)
            || self.multi_placed.contains(new_path)
            || self
                .old
                .tree_modules(old_path)
                .is_none_or(|modules| !modules.is_empty())
            || self
                .new
                .tree_modules(new_path)
                .is_none_or(|modules| !modules.is_empty())
    }
}

/// 差分の中の package の lib crate のうち、束縛か module の置き場の条件に効く入力が旧新で変わったもの
/// (検出 1 回の間に作る)。
pub(crate) struct RustCrates<'a> {
    pairs: HashMap<String, CratePair<'a>>,
    /// module の置き場の条件に効く入力が変わったが、lib crate を開けなかった package の crate root と
    /// 理由 (Issue #305)。
    module_gaps: Vec<(String, String)>,
    /// 再公開に効く `use` が変わったが、lib crate を開けなかった package の crate root と理由 (Issue #306)。
    reexport_gaps: Vec<(String, String)>,
    dir: &'a str,
    /// package → 入力の変化を問わない旧新の lib crate (Issue #315。lib の root が旧新で同じ package。
    /// ファイルは必要になったときに読む)。
    libraries: HashMap<String, LibraryVersions<'a>>,
    /// 読んで解析したファイル (版と用途の間で使い回す)。
    parsed: Rc<ParsedFiles<'a>>,
}

/// 旧新の lib crate (束縛や置き場の入力の変化を問わない。Issue #315)。
pub(crate) struct LibraryVersions<'a> {
    pub(crate) old: CrateVersion<'a>,
    pub(crate) new: CrateVersion<'a>,
}

/// パスが package の lib crate のソースになり得るなら、その package (いちばん近い `Cargo.toml` の
/// あるディレクトリ。途中の `src` という名前のディレクトリでは決めない)。別の target (`src/main.rs`・
/// `src/bin/`・`tests/`・`examples/`・`benches/`・`build.rs`) のソースでなければ、`src/` の外のファイル
/// (`#[path]` で読む) も含める。
pub(crate) fn crate_package(dir: &str, path: &str) -> Option<String> {
    library_source(package_of(dir, path)?, path)
}

/// 多くのパスを続けて調べる [`crate_package`]。package はディレクトリごとに 1 度だけ探す。
pub(crate) struct CratePackages<'a> {
    dir: &'a str,
    directories: HashMap<String, Option<String>>,
}

impl<'a> CratePackages<'a> {
    pub(crate) fn new(dir: &'a str) -> Self {
        Self {
            dir,
            directories: HashMap::new(),
        }
    }

    pub(crate) fn of(&mut self, path: &str) -> Option<String> {
        if !path.ends_with(".rs") {
            return None;
        }
        let directory = parent_dir(path);
        let package = match self.directories.get(directory) {
            Some(known) => known.clone(),
            None => {
                let found = package_of(self.dir, path);
                self.directories.insert(directory.to_owned(), found.clone());
                found
            }
        };
        library_source(package?, path)
    }
}

/// package `package` のパス `path` が lib crate のソースになり得るなら、その package ([`crate_package`])。
fn library_source(package: String, path: &str) -> Option<String> {
    let relative = if package.is_empty() {
        path
    } else {
        path.strip_prefix(&format!("{package}/"))?
    };
    let other_target = relative == "build.rs"
        || relative == "src/main.rs"
        || ["src/bin/", "tests/", "examples/", "benches/"]
            .iter()
            .any(|prefix| relative.starts_with(prefix));
    (!other_target).then_some(package)
}

/// パスの package (いちばん近い `Cargo.toml` のあるディレクトリ)。別の target のソースも含める
/// (`#[path]` で lib が読み得る。lib の module かは置き場の索引で決める。Issue #305)。
/// 手前の manifest が snapshot で省かれた可能性があれば、外側の package へ帰属させない。
pub(crate) fn package_of(dir: &str, path: &str) -> Option<String> {
    if path == "/dev/null" || !path.ends_with(".rs") {
        return None;
    }
    let root = std::path::Path::new(dir);
    let view = crate::git_support::tree_view(root);
    let mut ancestor = parent_dir(path);
    loop {
        let manifest = manifest_path(ancestor);
        if view.hides(std::path::Path::new(&manifest)) {
            return None;
        }
        if root.join(&manifest).is_file() {
            return Some(ancestor.to_owned());
        }
        if ancestor.is_empty() {
            return None;
        }
        ancestor = parent_dir(ancestor);
    }
}

/// package の crate root のパス (`dir` 相対)。
fn library_root(package: &str) -> String {
    if package.is_empty() {
        "src/lib.rs".to_owned()
    } else {
        format!("{package}/src/lib.rs")
    }
}

impl<'a> RustCrates<'a> {
    /// 差分 `diff_files` の Rust のソースのある package ごとに、resolver が読む束縛が旧新で変わって
    /// いれば、旧新の lib crate を作り、束縛の変化と比べ直すファイルを求める。`renames` は hunk の無い
    /// 変更 (内容が同じ rename など)。旧新の版のファイルの有無と module の構成の変化に入れ、契約が
    /// 変わり得れば比べ直す。
    pub(crate) fn new(
        dir: &'a str,
        diff_files: &[crate::models::impact::DiffFile],
        renames: &[crate::models::impact::DiffFile],
        base_blobs: &'a crate::commands::git_input::GitBlobBatch,
    ) -> Self {
        let all: Vec<crate::models::impact::DiffFile> =
            diff_files.iter().chain(renames).cloned().collect();
        let rename_pairs: Vec<(String, String)> = renames
            .iter()
            .filter(|df| {
                df.old_path != df.new_path
                    && df.old_path != "/dev/null"
                    && df.new_path != "/dev/null"
            })
            .map(|df| (df.old_path.clone(), df.new_path.clone()))
            .collect();
        // manifest だけを変えた package も (edition は経路の読み方を変える。Issue #306・#318)。workspace の
        // manifest なら、edition を継承し得る member の package も。
        let mut packages: Vec<String> = all
            .iter()
            .flat_map(|df| [df.old_path.as_str(), df.new_path.as_str()])
            .filter_map(|path| package_of(dir, path).or_else(|| manifest_package(dir, path)))
            .collect();
        let mut member_gaps: Vec<(String, String)> = Vec::new();
        for df in &all {
            for path in [df.old_path.as_str(), df.new_path.as_str()] {
                if path == "Cargo.toml" || path.ends_with("/Cargo.toml") {
                    let (members, truncated) = workspace_members(dir, path);
                    packages.extend(members);
                    if truncated {
                        member_gaps.push((
                            path.to_owned(),
                            "the members of the workspace could not all be listed".to_owned(),
                        ));
                    }
                }
            }
        }
        packages.sort();
        packages.dedup();
        // 差分のパスの集合は package の間で共有する (package ごとに複製しない。Issue #315)。
        let paths = DiffPaths::new(&all);
        let parsed = Rc::new(ParsedFiles::new(dir, paths.old.clone(), paths.new.clone()));
        let mut pairs = HashMap::new();
        let mut module_gaps = Vec::new();
        let mut reexport_gaps = member_gaps;
        for package in packages.iter().cloned() {
            match build_pair(
                dir,
                &all,
                &paths,
                &parsed,
                &rename_pairs,
                base_blobs,
                &package,
            ) {
                Built::Pair(pair) => {
                    pairs.insert(package, *pair);
                }
                Built::Gap {
                    modules,
                    reexports,
                    reason,
                } => {
                    if modules {
                        module_gaps.push((library_root(&package), reason.clone()));
                    }
                    if reexports {
                        reexport_gaps.push((library_root(&package), reason));
                    }
                }
                Built::Nothing => {}
            }
        }
        // 入力の変化を問わない旧新の lib crate (Issue #315)。lib の root が旧新で同じ package だけ作る (ファイルは
        // 必要になったときに読む)。
        let mut libraries = HashMap::new();
        for package in &packages {
            let manifest = manifest_path(package);
            let old_root = library_root_in(package, base_blobs.read(&manifest).as_deref());
            let new_root = library_root_in(
                package,
                super::super::source_pair::load_new_source(dir, &manifest)
                    .map(|text| text.to_vec())
                    .as_deref(),
            );
            if let (Some(old_root), Some(new_root)) = (old_root, new_root)
                && old_root == new_root
            {
                let (old, new) = library_pair(dir, &paths, &parsed, base_blobs, old_root);
                libraries.insert(package.clone(), LibraryVersions { old, new });
            }
        }
        Self {
            parsed,
            pairs,
            module_gaps,
            reexport_gaps,
            dir,
            libraries,
        }
    }

    /// 差分の中の package の、module の置き場をたどる版の lib crate の全て (`old` なら旧い版。crate root の
    /// パスの順。Issue #316)。#305 の比べ直しの組があればそれを、無ければ入力の変化を問わない旧新の lib crate を使う。
    pub(crate) fn placement_versions(&self, old: bool) -> Vec<&CrateVersion<'a>> {
        let mut versions: Vec<&CrateVersion<'a>> = self
            .pairs
            .values()
            .map(|pair| if old { &pair.old } else { &pair.new })
            .chain(
                self.libraries
                    .iter()
                    .filter(|(package, _)| !self.pairs.contains_key(*package))
                    .map(|(_, libraries)| if old { &libraries.old } else { &libraries.new }),
            )
            .collect();
        versions.sort_by(|left, right| left.root_path().cmp(right.root_path()));
        versions
    }

    /// パス `path` の package の旧新の lib crate (束縛や置き場の入力の変化を問わない。Issue #315)。lib の root
    /// が旧新で違う・差分にソースの無い package は None。
    pub(crate) fn library_versions(&self, path: &str) -> Option<&LibraryVersions<'a>> {
        self.library_of(&crate_package(self.dir, path)?)
    }

    /// package `package` の [`Self::library_versions`]。
    pub(crate) fn library_of(&self, package: &str) -> Option<&LibraryVersions<'a>> {
        self.libraries.get(package)
    }

    /// 検出の間に読んで解析したファイル。
    pub(crate) fn parsed_files(&self) -> &ParsedFiles<'a> {
        &self.parsed
    }

    /// パス `path` の package の旧新の lib crate。束縛の入力が旧新で変わらない (ファイルの外へ出る
    /// パスの束縛は旧新で同じ)・lib が無いなら None。
    pub(crate) fn pair(&self, dir: &str, path: &str) -> Option<&CratePair<'a>> {
        self.pairs
            .get(&crate_package(dir, path)?)
            .filter(|pair| pair.dependencies)
    }

    /// 差分の中の package の旧新の lib crate の全て (どの入力が変わったかを問わない。Issue #314)。
    pub(crate) fn library_pairs(&self) -> impl Iterator<Item = &CratePair<'a>> {
        self.pairs.values()
    }

    /// 束縛が変わった package の、crate root のパスと旧新の lib crate。
    pub(crate) fn pairs(&self) -> impl Iterator<Item = (String, &CratePair<'a>)> {
        let mut pairs: Vec<(String, &CratePair<'a>)> = self
            .pairs
            .iter()
            .filter(|(_, pair)| pair.dependencies)
            .map(|(package, pair)| (library_root(package), pair))
            .collect();
        pairs.sort_by(|left, right| left.0.cmp(&right.0));
        pairs.into_iter()
    }

    /// module の置き場の条件に効く入力が変わった package の、crate root のパスと旧新の lib crate
    /// (Issue #305)。
    pub(crate) fn module_pairs(&self) -> impl Iterator<Item = (String, &CratePair<'a>)> {
        let mut pairs: Vec<(String, &CratePair<'a>)> = self
            .pairs
            .values()
            .filter(|pair| pair.module_conditions)
            .map(|pair| (pair.old.root_path().to_owned(), pair))
            .collect();
        pairs.sort_by(|left, right| left.0.cmp(&right.0));
        pairs.into_iter()
    }

    /// module の置き場の条件に効く入力が変わったが、lib crate を開けなかった package の crate root と
    /// 理由 (Issue #305)。
    pub(crate) fn module_gaps(&self) -> &[(String, String)] {
        &self.module_gaps
    }

    /// 再公開に効く `use` が変わった package の、crate root のパスと旧新の lib crate (Issue #306・#318)。
    pub(crate) fn reexport_pairs(&self) -> impl Iterator<Item = (String, &CratePair<'a>)> {
        let mut pairs: Vec<(String, &CratePair<'a>)> = self
            .pairs
            .values()
            .filter(|pair| pair.reexports)
            .map(|pair| (pair.old.root_path().to_owned(), pair))
            .collect();
        pairs.sort_by(|left, right| left.0.cmp(&right.0));
        pairs.into_iter()
    }

    /// 再公開に効く `use` が変わったが、lib crate を開けなかった package の crate root と理由。
    pub(crate) fn reexport_gaps(&self) -> &[(String, String)] {
        &self.reexport_gaps
    }
}

/// package の旧新の lib crate を作った結果。
enum Built<'a> {
    Pair(Box<CratePair<'a>>),
    /// module の置き場の条件に効く入力 (`modules`) か再公開に効く `use` (`reexports`) が変わったが、lib
    /// crate を開けない (理由)。
    Gap {
        modules: bool,
        reexports: bool,
        reason: String,
    },
    Nothing,
}

/// 差分の旧新のパスの集合 (package の間で共有する。Issue #315)。
struct DiffPaths {
    /// 差分の旧い版のパス。
    old: Rc<HashSet<String>>,
    /// 差分の新しい版のパス。
    new: Rc<HashSet<String>>,
    /// 旧新のどちらかのパス。
    changed: Rc<HashSet<String>>,
}

impl DiffPaths {
    fn new(diff_files: &[crate::models::impact::DiffFile]) -> Self {
        let old: HashSet<String> = diff_files
            .iter()
            .filter(|df| df.old_path != "/dev/null")
            .map(|df| df.old_path.clone())
            .collect();
        let new: HashSet<String> = diff_files
            .iter()
            .filter(|df| df.new_path != "/dev/null")
            .map(|df| df.new_path.clone())
            .collect();
        let changed = old.union(&new).cloned().collect();
        Self {
            old: Rc::new(old),
            new: Rc::new(new),
            changed: Rc::new(changed),
        }
    }
}

/// crate root `root` の旧新の lib crate の版。差分のファイル (`paths`) の旧い版は base の blob から、
/// ほかのファイルは作業ツリーから読み、差分で足したファイルは旧い版に、消した・移したファイルは新しい版に
/// 無いものとする。差分に無いファイルの索引は旧新で共有する。
fn library_pair<'a>(
    dir: &'a str,
    paths: &DiffPaths,
    parsed: &Rc<ParsedFiles<'a>>,
    base_blobs: &'a crate::commands::git_input::GitBlobBatch,
    root: String,
) -> (CrateVersion<'a>, CrateVersion<'a>) {
    // #[path] の先には任意の拡張子を使える。部分展開に無ければ固定した tree の通常 blob を読む。
    let projected = std::cell::OnceCell::new();
    let worktree = Rc::new(move |path: &str| {
        if let Some(source) = super::super::source_pair::load_new_source(dir, path) {
            return Some(source.to_vec());
        }
        if crate::commands::git_snapshot::api_context_file(std::path::Path::new(path)) {
            return None;
        }
        let blobs = projected
            .get_or_init(|| {
                crate::git_support::snapshot_tree(dir, crate::git_support::API_SNAPSHOT_MARKER)
                    .map(|tree| crate::commands::git_input::GitBlobBatch::new(dir, &tree))
            })
            .as_ref()?;
        if !crate::engine::impact::is_safe_diff_path(path) || !blobs.is_regular_file(path) {
            return None;
        }
        blobs.read_limited(path, crate::commands::common::MAX_INPUT_SIZE)
    });
    let read_old: SourceReader<'a> = {
        let worktree = Rc::clone(&worktree);
        let old_paths = paths.old.clone();
        let new_paths = paths.new.clone();
        Box::new(move |path: &str| {
            if old_paths.contains(path) {
                base_blobs.read(path)
            } else if new_paths.contains(path) {
                // 差分で足したファイルは旧い版に無い。
                None
            } else {
                worktree(path)
            }
        })
    };
    let read_new: SourceReader<'a> = {
        let old_paths = paths.old.clone();
        let new_paths = paths.new.clone();
        Box::new(move |path: &str| {
            if !new_paths.contains(path) && old_paths.contains(path) {
                // 差分で消した・移したファイルは新しい版に無い。
                None
            } else {
                worktree(path)
            }
        })
    };
    let shared = Rc::new(RefCell::new(HashMap::new()));
    let old = CrateVersion::new(
        root.clone(),
        read_old,
        Side::Old,
        parsed.clone(),
        paths.changed.clone(),
        shared.clone(),
    );
    let new = CrateVersion::new(
        root,
        read_new,
        Side::New,
        parsed.clone(),
        paths.changed.clone(),
        shared,
    );
    (old, new)
}

/// package `package` の旧新の lib crate を作る。束縛が変われば束縛の変化と比べ直すファイルを求め
/// (Issue #300)、module の置き場の条件に効く入力が変われば印を付ける (Issue #305)。どちらも変わらない・
/// lib が旧新のどちらかに無い package は作らない。`[lib] path` で crate root を変えた package は扱わず、
/// module の置き場の条件に効く入力が変わっていれば開けなかったことを返す。
fn build_pair<'a>(
    dir: &'a str,
    diff_files: &[crate::models::impact::DiffFile],
    paths: &DiffPaths,
    parsed: &Rc<ParsedFiles<'a>>,
    rename_pairs: &[(String, String)],
    base_blobs: &'a crate::commands::git_input::GitBlobBatch,
    package: &str,
) -> Built<'a> {
    let in_package = |path: &str| crate_package(dir, path).as_deref() == Some(package);
    let files: Vec<&crate::models::impact::DiffFile> = diff_files
        .iter()
        .filter(|df| in_package(&df.old_path) || in_package(&df.new_path))
        .collect();
    let module_files: Vec<&crate::models::impact::DiffFile> = diff_files
        .iter()
        .filter(|df| {
            package_of(dir, &df.old_path).as_deref() == Some(package)
                || package_of(dir, &df.new_path).as_deref() == Some(package)
        })
        .collect();
    let InputChanges {
        bindings: dependencies,
        modules: module_conditions,
        reexports,
        imports,
        declarations,
    } = inputs_changed(dir, base_blobs, &module_files, |df| {
        in_package(&df.old_path) || in_package(&df.new_path)
    });
    // crate root は旧新の manifest の `[lib] path` (無ければ `src/lib.rs`)。束縛の比べ直し (#300) は
    // `src` 相対の規約の経路を使うので、規約の root だけを扱う。module の置き場 (#305) は root から
    // たどるので、旧新で同じ root なら扱う。
    let manifest = manifest_path(package);
    let old_root = library_root_in(package, base_blobs.read(&manifest).as_deref());
    let new_root = library_root_in(
        package,
        super::super::source_pair::load_new_source(dir, &manifest)
            .map(|text| text.to_vec())
            .as_deref(),
    );
    let conventional = library_root(package);
    let dependencies = dependencies
        && old_root.as_deref() == Some(conventional.as_str())
        && new_root.as_deref() == Some(conventional.as_str());
    // module の置き場が変われば、その module の名前を取り込む名前も変わり得る。edition が変われば、名前で
    // 始まる経路の読み方が変わる (Issue #306・#318)。
    let edition = |read: &dyn Fn(&str) -> Option<Vec<u8>>| {
        crate::engine::rust_edition::library_edition(std::path::Path::new(package), |manifest| {
            let path = manifest
                .to_str()
                .ok_or(crate::engine::rust_edition::ManifestUnreadable)?;
            Ok(read(&crate::git_support::normalize_workspace_separators(
                path,
            )))
        })
    };
    // edition は workspace の manifest から継承され得るので、どの manifest の変更でも比べる。
    let manifest_changed = diff_files.iter().any(|df| {
        [df.old_path.as_str(), df.new_path.as_str()]
            .iter()
            .any(|path| *path == "Cargo.toml" || path.ends_with("/Cargo.toml"))
    });
    let edition_changed = manifest_changed
        && edition(&|path: &str| base_blobs.read(path))
            != edition(&|path: &str| {
                super::super::source_pair::load_new_source(dir, path).map(|text| text.to_vec())
            });
    // extern prelude の crate の名前が変われば、一要素の取り込みと、名前で始まる経路の先頭の読み方が変わる。
    let prelude_changed = manifest_changed
        && lib_extern_prelude(base_blobs.read(&manifest))
            != lib_extern_prelude(
                super::super::source_pair::load_new_source(dir, &manifest)
                    .map(|text| text.to_vec()),
            );
    // 宣言と非公開の取り込みだけが変わったなら、宣言が extern prelude の crate の名前を隠し得るか、非公開の
    // 取り込みの名前を経路に使う `use` か字面に持つ module の位置のマクロが package にあるときだけ開く (crate
    // 全体を旧新で読むのは重い)。glob のあるスコープの宣言は、門の前の確認で開いている。
    let shadows = !declarations.is_empty()
        && extern_prelude_names(dir, package, base_blobs)
            .zip(root_extern_crate_names(dir, package, base_blobs))
            .is_none_or(|(names, roots)| {
                declarations
                    .iter()
                    .any(|name| names.contains(name) || roots.contains(name))
            });
    let reexports = reexports
        || module_conditions
        || edition_changed
        || prelude_changed
        || shadows
        || (!imports.is_empty() && {
            // 旧版にだけある `use` も数える (1 つずつ読み、合計の上限を超えたら残りを読まない)。
            let old_sources = module_files
                .iter()
                .filter(|df| df.old_path != "/dev/null" && df.old_path.ends_with(".rs"))
                .filter_map(|df| base_blobs.read(&df.old_path));
            super::use_scan::mentions(dir, package, &imports, old_sources)
        });
    if !dependencies && !module_conditions && !reexports {
        return Built::Nothing;
    }
    let root = match (old_root, new_root) {
        (Some(old_root), Some(new_root)) if old_root == new_root => old_root,
        _ if module_conditions || reexports => {
            return Built::Gap {
                modules: module_conditions,
                reexports,
                reason: "the library root could not be read or differs between the versions"
                    .to_owned(),
            };
        }
        _ => return Built::Nothing,
    };
    let (old, new) = library_pair(dir, paths, parsed, base_blobs, root);
    // lib が旧新の両方に無ければ扱わない (公開面ごと現れる・消える)。読めない・構文エラーなら、
    // module の置き場の条件を比べられない。
    let (old_root, new_root) = (old.root(), new.root());
    let lib_exists = |version: &CrateVersion<'_>| version.read(&version.root).is_some();
    if !matches!(old_root, Opened::File(_)) || !matches!(new_root, Opened::File(_)) {
        return if (module_conditions || reexports) && lib_exists(&old) && lib_exists(&new) {
            Built::Gap {
                modules: module_conditions,
                reexports,
                reason: "the crate root does not parse".to_owned(),
            }
        } else {
            Built::Nothing
        };
    }
    let analysis = if dependencies {
        let renames: Vec<(String, String)> = rename_pairs
            .iter()
            .filter(|(old_path, new_path)| in_package(old_path) || in_package(new_path))
            .cloned()
            .collect();
        super::dependents::analyze(dir, package, &files, &renames, &old, &new)
    } else {
        super::dependents::Analysis {
            changes: ChangeSet::default(),
            moves: MoveMap::new(),
            dependents: Vec::new(),
            incomplete: None,
            multi_placed: HashSet::new(),
        }
    };
    Built::Pair(Box::new(CratePair {
        old,
        new,
        changes: analysis.changes,
        moves: analysis.moves,
        dependents: analysis.dependents,
        incomplete: analysis.incomplete,
        multi_placed: analysis.multi_placed,
        dependencies,
        module_conditions,
        reexports,
        package: package.to_owned(),
    }))
}

/// 差分のファイル `files` で、resolver が読む束縛 ([`DependencyIndex::fingerprint`]。`dependency` が真の
/// ファイルだけ、Issue #300)、module の置き場の条件に効く入力
/// ([`DependencyIndex::module_condition_fingerprint`]、Issue #305)、再公開した名前に効く変化
/// ([`super::exports::reexport_change`]、Issue #306・#318) が旧新で変わったか。ファイルの追加・
/// 削除・rename と、旧新のどちらかが読めない・構文エラーなら変わったとする。旧新は 1 度ずつ解析する。
fn inputs_changed(
    dir: &str,
    base_blobs: &crate::commands::git_input::GitBlobBatch,
    files: &[&crate::models::impact::DiffFile],
    dependency: impl Fn(&crate::models::impact::DiffFile) -> bool,
) -> InputChanges {
    let (mut bindings, mut modules, mut reexports) = (false, false, false);
    let mut imports: Vec<(Vec<String>, String)> = Vec::new();
    let mut declarations: Vec<String> = Vec::new();
    for df in files {
        let follows = dependency(df);
        if (bindings || !follows) && modules && reexports {
            continue;
        }
        // 版のファイルの索引 (無ければ Some(None)、読めない・構文エラーなら None)。
        let index = |source: Option<Vec<u8>>, path: &str| match source {
            None => Some(None),
            Some(source) => DependencyIndex::new(&source, path).map(Some),
        };
        let old = if df.old_path == "/dev/null" {
            Some(None)
        } else {
            index(base_blobs.read(&df.old_path), &df.old_path)
        };
        let new = if df.new_path == "/dev/null" {
            Some(None)
        } else {
            index(
                super::super::source_pair::load_new_source(dir, &df.new_path)
                    .map(|source| source.to_vec()),
                &df.new_path,
            )
        };
        // 束縛は、同じパスの旧新の索引があるときだけ比べる (rename・追加・削除は変わったとする)。
        bindings |= follows
            && match (&old, &new) {
                (Some(Some(old)), Some(Some(new))) if df.old_path == df.new_path => {
                    old.fingerprint() != new.fingerprint()
                }
                _ => true,
            };
        // module の置き場の条件に効く入力は、無いファイルを `mod` の宣言の無いファイルとして比べる
        // (宣言の無いファイルの追加・削除・rename では変わらない)。読めないファイルは変わったとする。
        let module_fingerprint = |index: &Option<Option<DependencyIndex>>| {
            index.as_ref().map(|index| {
                index
                    .as_ref()
                    .map(DependencyIndex::module_condition_fingerprint)
                    .unwrap_or_default()
            })
        };
        modules |=
            old.is_none() || new.is_none() || module_fingerprint(&old) != module_fingerprint(&new);
        // 再公開した名前に効く変化は、無いファイルを名前を作るものの無いファイルとして比べる。読めない
        // ファイルは変わったとする。宣言と非公開の取り込みだけの変化は、それを経路に使う取り込みがあるかを
        // 後で確かめる。
        match (&old, &new) {
            (Some(old), Some(new)) => {
                match super::exports::reexport_change(old.as_ref(), new.as_ref()) {
                    super::exports::ReexportChange::None => {}
                    super::exports::ReexportChange::Relevant => reexports = true,
                    super::exports::ReexportChange::Mentioned {
                        imports: changed_imports,
                        declarations: changed_declarations,
                    } => {
                        imports.extend(changed_imports);
                        declarations.extend(changed_declarations);
                    }
                }
            }
            _ => reexports = true,
        }
    }
    InputChanges {
        bindings,
        modules,
        reexports,
        imports,
        declarations,
    }
}

/// 差分のファイルの入力の変化 ([`inputs_changed`])。
struct InputChanges {
    /// resolver が読む束縛 (#300)。
    bindings: bool,
    /// module の置き場の条件に効く入力 (#305)。
    modules: bool,
    /// 再公開した名前に効く変化 (#306・#318)。
    reexports: bool,
    /// 非公開の取り込みだけが変わった (module, 名前)。
    imports: Vec<(Vec<String>, String)>,
    /// 見える範囲のほかが変わった宣言の名前 (glob のないスコープ)。
    declarations: Vec<String>,
}

/// package の extern prelude に入り得る crate の名前 (sysroot の crate と、旧新の manifest の依存 (dev・build・
/// target ごとのものも) の名前。`-` は `_`)。manifest を読めなければ None。
pub(crate) fn extern_prelude_names(
    dir: &str,
    package: &str,
    base_blobs: &crate::commands::git_input::GitBlobBatch,
) -> Option<HashSet<String>> {
    manifest_dependency_names(dir, package, base_blobs).map(|names| possible_extern_prelude(&names))
}

/// manifest の依存の名前 `dependencies` ([`manifest_dependency_names`]) に sysroot の crate の名前を足した、
/// extern prelude に入り得る crate の名前 ([`extern_prelude_names`])。
pub(crate) fn possible_extern_prelude(dependencies: &HashSet<String>) -> HashSet<String> {
    ["std", "core", "alloc", "proc_macro", "test"]
        .into_iter()
        .map(str::to_owned)
        .chain(dependencies.iter().cloned())
        .collect()
}

/// package の旧新の manifest の依存 (dev・build・target ごとのものも) の名前 (`-` は `_`。sysroot の crate は
/// 入れない。Issue #697)。manifest を読めなければ None。
pub(crate) fn manifest_dependency_names(
    dir: &str,
    package: &str,
    base_blobs: &crate::commands::git_input::GitBlobBatch,
) -> Option<HashSet<String>> {
    let mut names = HashSet::new();
    let manifest = manifest_path(package);
    let versions = [
        base_blobs.read(&manifest),
        super::super::source_pair::load_new_source(dir, &manifest).map(|text| text.to_vec()),
    ];
    for text in versions.into_iter().flatten() {
        let value = String::from_utf8(text).ok()?.parse::<toml::Table>().ok()?;
        for table in dependency_tables(&value) {
            names.extend(table.keys().map(|key| key.replace('-', "_")));
        }
    }
    Some(names)
}

/// package `package` の旧新の crate root (`src/lib.rs`) の `extern crate` が extern prelude に入れる名前
/// (`extern crate self as my;` の `my` など。条件を問わない)。無い版は名前を持たず、読めない・構文エラーの
/// 版があれば None。
fn root_extern_crate_names(
    dir: &str,
    package: &str,
    base_blobs: &crate::commands::git_input::GitBlobBatch,
) -> Option<HashSet<String>> {
    let root = library_root(package);
    let versions = [
        base_blobs.read(&root),
        super::super::source_pair::load_new_source(dir, &root).map(|text| text.to_vec()),
    ];
    let mut names = HashSet::new();
    for source in versions.into_iter().flatten() {
        let index = DependencyIndex::new(&source, &root)?;
        let scopes = super::exports::exports(&index, &[]);
        names.extend(
            scopes
                .get(&Vec::new())
                .into_iter()
                .flat_map(|scope| &scope.providers)
                .filter(|provider| {
                    matches!(provider.kind, super::exports::ProviderKind::ExternCrate(_))
                })
                .map(|provider| provider.name.clone()),
        );
    }
    Some(names)
}

/// manifest の依存の表 (dev・build も。`target.<条件>` の下にも同じ表がある)。
const DEPENDENCY_TABLES: [&str; 5] = [
    "dependencies",
    "dev-dependencies",
    "dev_dependencies",
    "build-dependencies",
    "build_dependencies",
];

/// manifest `manifest` の依存の表 (target ごとのものも)。
fn dependency_tables(manifest: &toml::Table) -> Vec<&toml::Table> {
    named_dependency_tables(manifest, &DEPENDENCY_TABLES)
}

/// manifest `manifest` の、名前 `keys` の依存の表 (`target.<条件>` の下の同じ表も)。
fn named_dependency_tables<'m>(manifest: &'m toml::Table, keys: &[&str]) -> Vec<&'m toml::Table> {
    let mut tables: Vec<&toml::Value> = keys.iter().filter_map(|key| manifest.get(*key)).collect();
    for target in manifest
        .get("target")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flat_map(|targets| targets.values())
    {
        tables.extend(keys.iter().filter_map(|key| target.get(*key)));
    }
    tables
        .into_iter()
        .filter_map(toml::Value::as_table)
        .collect()
}

/// manifest の本文 `text` の、lib target の extern prelude に入る crate の名前: sysroot の `std`・`core`
/// (proc-macro の lib なら `proc_macro` も) と、通常の依存 (target ごとのもの、optional のものも。依存の表の
/// 名前で、`-` は `_`)。dev・build の依存は lib の extern prelude に入らない。crate root の `extern crate` が
/// 入れる名前と `#![no_std]` は、ここでは読まない。読めなければ None。
fn lib_extern_prelude(text: Option<Vec<u8>>) -> Option<HashSet<String>> {
    let manifest = String::from_utf8(text?).ok()?.parse::<toml::Table>().ok()?;
    let mut names: HashSet<String> = ["std", "core"].into_iter().map(str::to_owned).collect();
    let proc_macro = manifest.get("lib").is_some_and(|lib| {
        ["proc-macro", "proc_macro"]
            .iter()
            .any(|key| lib.get(*key).and_then(toml::Value::as_bool) == Some(true))
    });
    if proc_macro {
        names.insert("proc_macro".to_owned());
    }
    for table in named_dependency_tables(&manifest, &["dependencies"]) {
        names.extend(table.keys().map(|key| key.replace('-', "_")));
    }
    Some(names)
}

/// workspace の manifest `path` の member の package と、列挙し切れなかったか。`members` の glob (`*`・`?`・
/// `[...]`・`**`) を展開し、member の path 依存のうち workspace のディレクトリの中の package (Cargo は暗黙の
/// member にする) も足し、`exclude` のパスとその下を除く。読めなければ空。
fn workspace_members(dir: &str, path: &str) -> (Vec<String>, bool) {
    let base = path.strip_suffix("Cargo.toml").unwrap_or_default();
    let read = |manifest: &str| -> Option<toml::Table> {
        std::fs::read_to_string(std::path::Path::new(dir).join(manifest))
            .ok()?
            .parse::<toml::Table>()
            .ok()
    };
    let Some(manifest) = read(path) else {
        return (Vec::new(), false);
    };
    let Some(workspace) = manifest.get("workspace") else {
        return (Vec::new(), false);
    };
    let list = |key: &str| -> Vec<String> {
        workspace
            .get(key)
            .and_then(|values| values.as_array())
            .map(|values| {
                values
                    .iter()
                    .filter_map(|value| value.as_str())
                    .map(|value| format!("{base}{value}").trim_end_matches('/').to_owned())
                    .collect()
            })
            .unwrap_or_default()
    };
    let excluded = list("exclude");
    let root = base.trim_end_matches('/');
    // `dep.workspace = true` の依存は、workspace の `[workspace.dependencies]` の `path` (workspace 相対)。
    let inherited = workspace
        .get("dependencies")
        .and_then(toml::Value::as_table);
    let admitted = |candidate: &str| {
        let inside =
            root.is_empty() || candidate == root || candidate.starts_with(&format!("{root}/"));
        inside
            && !excluded.iter().any(|excluded| {
                candidate == excluded || candidate.starts_with(&format!("{excluded}/"))
            })
            && std::path::Path::new(dir)
                .join(manifest_path(candidate))
                .is_file()
    };
    let mut truncated = false;
    let mut found: BTreeSet<String> = BTreeSet::new();
    let mut queue: Vec<String> = Vec::new();
    for pattern in list("members") {
        let (candidates, cut) = expand_member_glob(dir, &pattern);
        truncated |= cut;
        for candidate in candidates {
            if admitted(&candidate) && found.insert(candidate.clone()) {
                queue.push(candidate);
            }
        }
    }
    // workspace の root の package の path 依存も。
    if manifest.contains_key("package") {
        queue.push(root.to_owned());
    }
    while let Some(member) = queue.pop() {
        let Some(member_manifest) = read(&manifest_path(&member)) else {
            continue;
        };
        for table in dependency_tables(&member_manifest) {
            for (name, dependency) in table {
                let candidate =
                    if dependency.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
                        inherited
                            .and_then(|dependencies| dependencies.get(name))
                            .and_then(|dependency| dependency.get("path"))
                            .and_then(toml::Value::as_str)
                            .and_then(|relative| join_path(root, relative))
                    } else {
                        dependency
                            .get("path")
                            .and_then(toml::Value::as_str)
                            .and_then(|relative| join_path(&member, relative))
                    };
                let Some(candidate) = candidate else {
                    continue;
                };
                if admitted(&candidate) && found.insert(candidate.clone()) {
                    queue.push(candidate);
                }
            }
        }
    }
    (found.into_iter().collect(), truncated)
}

/// 展開する glob の `**` がたどるディレクトリの上限 (超えれば列挙し切れなかったとする)。
const MAX_MEMBER_DIRECTORIES: usize = 10_000;

/// workspace の member の glob `pattern` (`dir` 相対、`/` 区切り) に合うディレクトリ (`dir` 相対) と、`**` の
/// 上限で列挙し切れなかったか。
fn expand_member_glob(dir: &str, pattern: &str) -> (Vec<String>, bool) {
    let join = |base: &str, name: &str| {
        if base.is_empty() {
            name.to_owned()
        } else {
            format!("{base}/{name}")
        }
    };
    // ディレクトリ `base` の子のディレクトリの名前。
    let children = |base: &str| -> Vec<String> {
        std::fs::read_dir(std::path::Path::new(dir).join(base))
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| entry.path().is_dir())
                    .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut truncated = false;
    let mut current: Vec<String> = vec![String::new()];
    for component in pattern.split('/').filter(|component| !component.is_empty()) {
        let mut next = Vec::new();
        for base in &current {
            if component == "." {
                next.push(base.clone());
            } else if component == "**" {
                // 0 個以上のディレクトリ。
                let mut stack = vec![base.clone()];
                let mut visited = 0usize;
                while let Some(found) = stack.pop() {
                    visited += 1;
                    if visited > MAX_MEMBER_DIRECTORIES {
                        truncated = true;
                        break;
                    }
                    stack.extend(children(&found).iter().map(|name| join(&found, name)));
                    next.push(found);
                }
            } else if component.contains(['*', '?', '[']) {
                let wanted: Vec<char> = component.chars().collect();
                for name in children(base) {
                    if glob_component_matches(&wanted, &name.chars().collect::<Vec<_>>()) {
                        next.push(join(base, &name));
                    }
                }
            } else {
                next.push(join(base, component));
            }
        }
        next.sort();
        next.dedup();
        current = next;
    }
    (current, truncated)
}

/// glob の 1 要素の字句。
enum GlobToken {
    /// `*`
    Star,
    /// `?`
    Any,
    /// `[...]` (文字の範囲, `!` で否定するか)
    Class(Vec<(char, char)>, bool),
    Literal(char),
}

/// glob の 1 要素 `pattern` (`*`・`?`・`[...]`・`[!...]`) に名前 `name` が合うか。最後の `*` へ戻る貪欲な
/// 照合で、名前とパターンの長さの積で終わる。
fn glob_component_matches(pattern: &[char], name: &[char]) -> bool {
    let mut tokens: Vec<GlobToken> = Vec::new();
    let mut index = 0;
    while index < pattern.len() {
        match pattern[index] {
            '*' => {
                tokens.push(GlobToken::Star);
                index += 1;
            }
            '?' => {
                tokens.push(GlobToken::Any);
                index += 1;
            }
            '[' => {
                // 閉じの `]` (1 文字目の `]` は文字そのもの)。無ければ `[` を文字そのものとする。
                let negated = pattern.get(index + 1) == Some(&'!');
                let body = if negated { index + 2 } else { index + 1 };
                let close = pattern
                    .get(body..)
                    .unwrap_or_default()
                    .iter()
                    .skip(1)
                    .position(|c| *c == ']')
                    .map(|at| body + 1 + at);
                let Some(close) = close else {
                    tokens.push(GlobToken::Literal('['));
                    index += 1;
                    continue;
                };
                let class = &pattern[body..close];
                let mut ranges = Vec::new();
                let mut at = 0;
                while at < class.len() {
                    if at + 2 < class.len() && class[at + 1] == '-' {
                        ranges.push((class[at], class[at + 2]));
                        at += 3;
                    } else {
                        ranges.push((class[at], class[at]));
                        at += 1;
                    }
                }
                tokens.push(GlobToken::Class(ranges, negated));
                index = close + 1;
            }
            c => {
                tokens.push(GlobToken::Literal(c));
                index += 1;
            }
        }
    }
    let one = |token: &GlobToken, c: char| match token {
        GlobToken::Star => false,
        GlobToken::Any => true,
        GlobToken::Class(ranges, negated) => {
            ranges.iter().any(|(low, high)| *low <= c && c <= *high) != *negated
        }
        GlobToken::Literal(literal) => *literal == c,
    };
    let (mut at_pattern, mut at_name) = (0, 0);
    // 最後の `*` の位置と、それが飲んだ名前の終わり。
    let mut star: Option<(usize, usize)> = None;
    while at_name < name.len() {
        match tokens.get(at_pattern) {
            Some(GlobToken::Star) => {
                star = Some((at_pattern, at_name));
                at_pattern += 1;
            }
            Some(token) if one(token, name[at_name]) => {
                at_pattern += 1;
                at_name += 1;
            }
            _ => {
                let Some((star_pattern, star_name)) = star else {
                    return false;
                };
                at_pattern = star_pattern + 1;
                at_name = star_name + 1;
                star = Some((star_pattern, star_name + 1));
            }
        }
    }
    tokens[at_pattern..]
        .iter()
        .all(|token| matches!(token, GlobToken::Star))
}

/// パス `path` が package の `Cargo.toml` なら、その package (ディレクトリ。lib crate の有無は問わない)。
fn manifest_package(dir: &str, path: &str) -> Option<String> {
    let package = if path == "Cargo.toml" {
        String::new()
    } else {
        path.strip_suffix("/Cargo.toml")?.to_owned()
    };
    std::path::Path::new(dir)
        .join(manifest_path(&package))
        .is_file()
        .then_some(package)
}

/// package の `Cargo.toml` のパス。
fn manifest_path(package: &str) -> String {
    if package.is_empty() {
        "Cargo.toml".to_owned()
    } else {
        format!("{package}/Cargo.toml")
    }
}

/// package の lib crate の root のパス (`dir` 相対): `Cargo.toml` の中身 `manifest` の `[lib] path` (無い・
/// 指定が無ければ `src/lib.rs`)。読めない・解けない・package の外へ出るパスなら None。
fn library_root_in(package: &str, manifest: Option<&[u8]>) -> Option<String> {
    let relative = match manifest {
        None => "src/lib.rs".to_owned(),
        Some(text) => {
            let text = std::str::from_utf8(text).ok()?;
            let value = toml::from_str::<toml::Value>(text).ok()?;
            match value.get("lib").and_then(|lib| lib.get("path")) {
                None => "src/lib.rs".to_owned(),
                Some(path) => path.as_str()?.to_owned(),
            }
        }
    };
    join_path(package, &relative)
}

#[cfg(test)]
mod member_glob_tests {
    use super::glob_component_matches;

    #[test]
    fn member_globs_follow_cargo_patterns() {
        let matches = |pattern: &str, name: &str| {
            glob_component_matches(
                &pattern.chars().collect::<Vec<_>>(),
                &name.chars().collect::<Vec<_>>(),
            )
        };
        assert!(matches("member*", "member"));
        assert!(matches("member*", "member-two"));
        assert!(!matches("member*", "other"));
        assert!(matches("m?mber", "member"));
        assert!(matches("crate-[ab]", "crate-a"));
        assert!(!matches("crate-[ab]", "crate-c"));
        assert!(matches("crate-[!ab]", "crate-c"));
        assert!(matches("crate-[a-c]", "crate-b"));
        assert!(matches("*", "anything"));
        assert!(matches("[", "["));
        assert!(matches("[]a]", "]"));
        assert!(matches("[!]a]", "b"));
        assert!(!matches("[!]a]", "]"));
        // 長い `*` の並びも、名前とパターンの長さの積で終わる
        let pattern = format!("{}z", "*a".repeat(20));
        assert!(!matches(&pattern, &"a".repeat(40)));
        assert!(matches(&pattern, &format!("{}z", "a".repeat(20))));
    }
}
