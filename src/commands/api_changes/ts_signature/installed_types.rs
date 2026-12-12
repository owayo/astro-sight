//! インストールした型定義 (`node_modules`) の走査 (Issue #731)。
//!
//! 型に任意プロパティを足す変更を、値を object リテラルだけで作る利用から互換と証明するには、
//! object リテラルの見かけのプロパティ (大域の `Object` のメンバー) が足したキーと重ならないことと、
//! `node_modules` の宣言がリポジトリの型に届かない (augmentation や継承で使わない) ことを確かめる。
//! どのパッケージがプログラムに入るかは決めず、配下と祖先の `node_modules` を全部読む。読む前の
//! 絞り込みはファイル全体をコードとみなして印を探し (コメントや文字列を字句で除けて中身を隠さない)、
//! 印のあるファイルは tree-sitter で解析する。指定子と reference は TypeScript の候補の順 (同じ名前の
//! ファイルをディレクトリより先) と link の位置まで含めて解き、範囲の外やリポジトリの中を読ませ得るもの、
//! 決められないものがあれば None (証明しない) にする。字句を読んで値を決める所 (reference の指示・
//! 指定子の文字列・package.json) は、TypeScript の版や処理系 (Rust・tree-sitter・ECMAScript) で読み方の
//! 分かれない、完全に読める形だけを許し、ほかの形は証明しない。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tree_sitter::Node;

use super::removed_params::escaped_identifier;
use super::repository_audit::{
    exists, has_module_marker, node_modules_absent, pattern_stays_inside, source_language,
    specifier_head,
};
use crate::commands::api_changes::jsonc::has_duplicate_keys;
use crate::commands::api_changes::ts_const_arg::collect_bindings_named;
use crate::commands::api_changes::ts_module_paths::package_name;
use crate::engine::parse_budget::{ParseBudget, map_with_budget};
use crate::engine::tree_walk::{Children, any_node};
use crate::language::LangId;

/// [`installed_type_facts`] が `node_modules` を読む量の上限。
#[derive(Clone, Copy)]
struct ModuleScanLimits {
    /// 読むディレクトリのエントリ (ファイル・ディレクトリ・symlink) の数。
    entries: u64,
    /// 読むファイル (TS・JS 系のファイルと package.json) の大きさの合計。
    read_bytes: u64,
    /// 解析する候補のファイルの大きさの合計。
    parse_bytes: u64,
}

const MODULE_SCAN_LIMITS: ModuleScanLimits = ModuleScanLimits {
    entries: 1_000_000,
    read_bytes: 1024 * 1024 * 1024,
    parse_bytes: 64 * 1024 * 1024,
};
/// 解析する候補のファイル 1 つの大きさの上限。
const MAX_MODULE_PARSE_BYTES: u64 = 8 * 1024 * 1024;
/// 1 つのファイル・ディレクトリの、link を通る位置の数の上限 (pnpm では依存するパッケージの数だけ
/// link がある)。超えたら決められない。
const MAX_LOGICAL_DIRECTORIES: usize = 4096;
/// link を実体に置き換える回数の上限 (循環を止める)。
const MAX_LINK_HOPS: usize = 32;
/// `Object` という名前の宣言を作り得る語。候補の絞り込みで、この語の後に `Object` が続くかを見る。
const OBJECT_DECLARATION_KEYWORDS: [&str; 12] = [
    "interface",
    "class",
    "namespace",
    "module",
    "type",
    "enum",
    "function",
    "var",
    "let",
    "const",
    "import",
    "declare",
];
/// モジュールの指定子が続き得る語 (`from "…"`・`import "…"`・`import("…")`・`require("…")`・
/// `declare module "…"`)。
const SPECIFIER_KEYWORDS: [&str; 4] = ["from", "import", "require", "module"];
/// package.json の、型とモジュールの入口になる項目 (`imports` は [`subpath_imports`] で読む)。
const MANIFEST_ENTRY_FIELDS: [&str; 6] = [
    "types",
    "typings",
    "main",
    "module",
    "exports",
    "typesVersions",
];
/// reference の指示で許す属性 ([`allowed_reference`])。
const REFERENCE_ATTRIBUTES: [&str; 5] =
    ["path", "types", "lib", "no-default-lib", "resolution-mode"];
/// 処理系で空白・識別子の扱いが分かれる文字: NEL (U+0085。TypeScript の字句と Rust は空白、ECMAScript
/// では空白でも行の終わりでもなく、tree-sitter は識別子の一部にする)、U+180E (古い Unicode の空白。
/// tree-sitter は識別子の一部)、U+200B (TypeScript と tree-sitter は空白、ECMAScript は空白でない)、
/// U+2060 (tree-sitter は空白)、U+FEFF (ECMAScript は空白、Rust は空白でない)。
const AMBIGUOUS_CHARACTERS: [char; 5] = ['\u{85}', '\u{180e}', '\u{200b}', '\u{2060}', '\u{feff}'];
/// Yarn・pnpm の Plug'n'Play の目印。依存を node_modules でなく zip などから読ませる (Yarn が当てた
/// TypeScript)。
const PLUG_AND_PLAY_NAMES: [&str; 4] = [".pnp.cjs", ".pnp.js", ".pnp.loader.mjs", ".pnp.data.json"];

/// JS 系のファイル (`.js`・`.jsx`・`.mjs`・`.cjs`) を読む範囲。TypeScript は `allowJs` で JS 系のファイル
/// をプログラムに入れ、node_modules の中のものは `maxNodeModuleJsDepth` (既定 0、jsconfig では 2) の深さ
/// まで読む。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum JavaScriptScan {
    /// `allowJs` が無い。JS 系のファイルはプログラムに入らない。
    Off,
    /// `maxNodeModuleJsDepth` が 0。実体のパスに `node_modules` を含まない場所 (外を指す link の先) の
    /// JS 系のファイルだけを読む。
    OutsideNodeModules,
    /// どこの JS 系のファイルも読む。
    Everywhere,
}

/// インストールした型定義 (`node_modules`) から分かる、足した任意プロパティの互換に関わる事実。
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct InstalledTypeFacts {
    /// 大域の `interface Object` が足すメンバーの名前 (object リテラルの見かけのプロパティになる)。
    pub(super) object_members: BTreeSet<String>,
    /// bare の指定子 (import・export・`require`・`import()`・`declare module` の名前・reference の
    /// `types`。`imports` に当たらなければ bare の名前として探される `#` の指定子を含む)。`paths`・
    /// `baseUrl`・ワークスペースでリポジトリのモジュールに解決されるものがあれば、依存がリポジトリの型を
    /// 拡張・継承して、足したキーで壊れ得る。
    pub(super) bare_specifiers: BTreeSet<String>,
}

/// `dirs` (解析するディレクトリと、`--staged` のときの元の checkout) の配下と祖先 (実体の祖先を含む) の
/// `node_modules` の TS 系のファイル (宣言ファイルと、パッケージの入口になり得る `.ts`・`.tsx` など)、
/// `javascript` に応じた JS 系のファイル、package.json を読み、[`InstalledTypeFacts`] を返す。どの
/// パッケージがプログラムに入るかは決めず、全部を読む (TypeScript 同梱の lib も同じ規則で読む)。ignore の
/// 指定に関係なく実体を読み、symlink と junction の先 (`.git` という名前のディレクトリを含む) も辿る。
/// 範囲の外を指す link の先は、そこから bare の指定子で探される祖先の `node_modules` も辿る。リポジトリの
/// 中を指す link (ワークスペースのパッケージ) の先はリポジトリの監査が読むので辿らない。次のどれかが
/// あれば None (決められない):
/// - reference・相対と絶対の指定子 (`declare module` の名前を含む)・package.json の入口が、実体の位置か
///   link の位置から解いて、走査の範囲の外 (同じ名前のファイルを探すディレクトリを読んでいない所)・
///   リポジトリの中・読めない package.json の下を指す
/// - TypeScript が reference と読み得る、許す形 ([`allowed_reference`]) でない指示
/// - 許す形 ([`literal_value`]) でない指定子の文字列 (escape・行の終わり・[`AMBIGUOUS_CHARACTERS`] を
///   含むもの)、`.`・`..` を含む bare の指定子、リポジトリの中を指す link や読めない package.json の
///   ディレクトリを指す bare の指定子
/// - `#` の指定子を解く package.json の範囲が走査の外か、その `imports` が同じパッケージの中の相対の
///   パスだけでない ([`ReadContext::subpath_scope`])
/// - link の package.json、ファイルを指す link で読んだファイルの指定子と reference (実体と link の位置で
///   解決先が変わり得る)
/// - UTF-8 として読めない TS・JS 系のファイル (UTF-16 の BOM のファイルを含む。UTF-8 の BOM は許す)
/// - 厳密な JSON として読めない (同じキーが 2 度あるものを含む) package.json が、パッケージの入口か、
///   読んだファイルの上にある
/// - 名前を決められない `Object` の宣言 ([`global_object_members`])、解析できない候補、
///   [`AMBIGUOUS_CHARACTERS`] を含む候補
/// - `dirs` か祖先 (実体の祖先を含む) に Plug'n'Play の目印 ([`PLUG_AND_PLAY_NAMES`]) がある
/// - 読めないエントリ、上限の超過
pub(super) fn installed_type_facts(
    dirs: &[&Path],
    javascript: JavaScriptScan,
) -> Option<InstalledTypeFacts> {
    let budget = ParseBudget::from_env().ok()?;
    type_facts_within(dirs, javascript, MODULE_SCAN_LIMITS, budget)
}

fn type_facts_within(
    dirs: &[&Path],
    javascript: JavaScriptScan,
    limits: ModuleScanLimits,
    budget: ParseBudget,
) -> Option<InstalledTypeFacts> {
    for dir in dirs {
        let logical = std::path::absolute(dir).ok()?;
        let root = logical.canonicalize().ok()?;
        for ancestor in logical.ancestors().chain(root.ancestors()) {
            if PLUG_AND_PLAY_NAMES
                .iter()
                .any(|name| exists(&ancestor.join(name)) != Some(false))
            {
                return None;
            }
        }
    }
    let scan = ModuleScan {
        entries: AtomicU64::new(limits.entries),
        read_bytes: AtomicU64::new(limits.read_bytes),
        parse_bytes: AtomicU64::new(limits.parse_bytes),
        unknown: AtomicBool::new(false),
        roots: dirs
            .iter()
            .map(|dir| dir.canonicalize().ok())
            .collect::<Option<_>>()?,
        javascript,
        visited: Mutex::new(HashSet::new()),
        bases: Mutex::new(Vec::new()),
        files: Mutex::new(Vec::new()),
        links: Mutex::new(Vec::new()),
        hole_packages: Mutex::new(HashSet::new()),
    };
    for dir in dirs {
        // ファイルは辿り終えてから読むので、どの `node_modules` も「入っていない」として辿り切る。
        node_modules_absent(dir, |modules| scan.walk_root(modules).map(|()| false))?;
    }
    scan.facts(budget)
}

/// `node_modules` を辿る走査。ディレクトリと link ごとの rayon の task で辿って読むファイルを集め、
/// 辿り終えてから読む。名前は集合に集め、決められないものが 1 つでもあれば全体を決められないと
/// するので、結果は読む順に依らない。
struct ModuleScan {
    /// 残りの上限 ([`ModuleScanLimits`])。
    entries: AtomicU64,
    read_bytes: AtomicU64,
    parse_bytes: AtomicU64,
    /// 決められないもの (読めないエントリ・上限の超過など) があった。
    unknown: AtomicBool,
    /// 正規化した `dirs`。先頭は解析するディレクトリ (リポジトリの監査が読む)。
    roots: Vec<PathBuf>,
    javascript: JavaScriptScan,
    /// 辿ったディレクトリ (正規化したパス)。祖先と配下の両方から着く `node_modules`、`dirs` が共有する
    /// 祖先の `node_modules`、link の先 (pnpm の配置など) を 2 度読まず、循環も止まる。
    visited: Mutex<HashSet<PathBuf>>,
    /// 中を全部辿る範囲 (node_modules の起点と、範囲の外を指す link の先。正規化したパス)。
    bases: Mutex<Vec<PathBuf>>,
    files: Mutex<Vec<ModuleFile>>,
    /// 辿った link のパスと、先の実体 (リポジトリの中を指して辿らないものを含む)。
    links: Mutex<Vec<(PathBuf, PathBuf)>>,
    /// リポジトリの中を指す link の置かれた、`node_modules` の下のパッケージ名 ([`folded`]。scope だけの
    /// ものを含む)。
    hole_packages: Mutex<HashSet<String>>,
}

/// 辿って見つけた、読むファイル。
struct ModuleFile {
    /// 実体のパス。
    path: PathBuf,
    size: u64,
    kind: FileKind,
}

#[derive(Clone, Copy)]
enum FileKind {
    Manifest,
    Source(LangId),
}

impl ModuleScan {
    /// 残りの上限 `limit` から `amount` を使う。足りなければ false。
    fn take(limit: &AtomicU64, amount: u64) -> bool {
        limit
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |rest| {
                rest.checked_sub(amount)
            })
            .is_ok()
    }

    /// 決められないものに当たっていなければ `walk` を動かし、None なら決められないことにする。
    fn run(&self, walk: impl FnOnce() -> Option<()>) {
        if !self.unknown.load(Ordering::Relaxed) && walk().is_none() {
            self.unknown.store(true, Ordering::Relaxed);
        }
    }

    /// 正規化した `path` を、中を全部辿る範囲に加える。
    fn add_base(&self, path: &Path) -> Option<()> {
        let mut bases = self.bases.lock().ok()?;
        if !bases.iter().any(|base| base == path) {
            bases.push(path.to_path_buf());
        }
        Some(())
    }

    /// 正規化した `path` が、中を全部辿る範囲の中か。
    fn inside_base(&self, path: &Path) -> Option<bool> {
        let bases = self.bases.lock().ok()?;
        Some(bases.iter().any(|base| path.starts_with(base)))
    }

    /// `modules` (`node_modules` のパス) の下を辿る。決められないものがあれば None。
    fn walk_root(&self, modules: &Path) -> Option<()> {
        match std::fs::metadata(modules) {
            Ok(metadata) if metadata.is_dir() => {}
            // ディレクトリでなければ、TypeScript も中を探さない。
            Ok(_) => return Some(()),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Some(());
            }
            Err(_) => return None,
        }
        let root = modules.canonicalize().ok()?;
        self.add_base(&root)?;
        rayon::scope(|scope| self.walk_directory(scope, root));
        (!self.unknown.load(Ordering::Relaxed)).then_some(())
    }

    /// 正規化したディレクトリ `directory` を、まだ辿っていなければ辿る。
    fn walk_directory<'scope>(&'scope self, scope: &rayon::Scope<'scope>, directory: PathBuf) {
        if self.unknown.load(Ordering::Relaxed) {
            return;
        }
        let first = match self.visited.lock() {
            Ok(mut visited) => visited.insert(directory.clone()),
            Err(_) => {
                self.unknown.store(true, Ordering::Relaxed);
                return;
            }
        };
        if first {
            self.run(|| self.walk_entries(scope, &directory));
        }
    }

    /// 実体のディレクトリ `directory` の JS 系のファイルを読むか。
    fn reads_javascript(&self, directory: &Path) -> bool {
        match self.javascript {
            JavaScriptScan::Off => false,
            JavaScriptScan::Everywhere => true,
            JavaScriptScan::OutsideNodeModules => !directory
                .components()
                .any(|component| component.as_os_str().eq_ignore_ascii_case("node_modules")),
        }
    }

    /// `directory` のエントリを見て、読むファイルを記録し、下のディレクトリと link をそれぞれ別の task に
    /// 回す (pnpm の `.pnpm/node_modules` のように link の多いディレクトリでも、先を開く待ちを重ねる)。
    fn walk_entries<'scope>(
        &'scope self,
        scope: &rayon::Scope<'scope>,
        directory: &Path,
    ) -> Option<()> {
        let javascript = self.reads_javascript(directory);
        for entry in std::fs::read_dir(directory).ok()? {
            if !Self::take(&self.entries, 1) {
                return None;
            }
            let entry = entry.ok()?;
            let name = entry.file_name();
            let path = entry.path();
            let kind = entry.file_type().ok()?;
            if kind.is_symlink() {
                scope.spawn(move |scope| self.run(|| self.walk_link(scope, &path, &name)));
            } else if kind.is_dir() {
                scope.spawn(move |scope| self.walk_directory(scope, path));
            } else if let Some(kind) = module_file_kind(&name, javascript) {
                self.record(path, &entry.metadata().ok()?, kind)?;
            }
        }
        Some(())
    }

    /// 読むファイルを記録する。FIFO などは、読むはずの名前なら中身を確かめられない。
    fn record(&self, path: PathBuf, metadata: &std::fs::Metadata, kind: FileKind) -> Option<()> {
        if !metadata.is_file() {
            return None;
        }
        self.files.lock().ok()?.push(ModuleFile {
            path,
            size: metadata.len(),
            kind,
        });
        Some(())
    }

    /// symlink・junction `link` (名前 `name`) の先を辿る。壊れたものの先は TypeScript も読めない。link は
    /// 全て記録し (中のファイルの指定子を link の位置からも解く)、辿った (辿っている) ディレクトリを指す
    /// もの (pnpm の配置の大半) は開き直さない。範囲の外の先は、リポジトリの中 ([`Self::repository_content`])
    /// なら辿らず、ほかはその先を新しい範囲にして、bare の指定子を探す先の祖先の `node_modules` も辿る。
    /// package.json の link は決められない (TypeScript は link の位置のディレクトリのものとして読み、中の
    /// 相対のパスもそこから解くので、実体の位置から読むと食い違う)。
    fn walk_link<'scope>(
        &'scope self,
        scope: &rayon::Scope<'scope>,
        link: &Path,
        name: &std::ffi::OsStr,
    ) -> Option<()> {
        let target = match link.canonicalize() {
            Ok(target) => target,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(()),
            Err(_) => return None,
        };
        if name.eq_ignore_ascii_case("package.json") {
            return None;
        }
        self.links
            .lock()
            .ok()?
            .push((link.to_path_buf(), target.clone()));
        if self.visited.lock().ok()?.contains(&target) {
            return Some(());
        }
        let metadata = std::fs::metadata(&target).ok()?;
        if !self.inside_base(&target)? {
            if self.repository_content(&target) {
                self.hole_packages.lock().ok()?.extend(package_of(link));
                return Some(());
            }
            self.add_base(&target)?;
            self.walk_ancestor_modules(scope, &target)?;
        }
        if metadata.is_dir() {
            self.walk_directory(scope, target);
            return Some(());
        }
        let javascript = target
            .parent()
            .is_some_and(|directory| self.reads_javascript(directory));
        match module_file_kind(name, javascript) {
            Some(kind) => self.record(target, &metadata, kind),
            None => Some(()),
        }
    }

    /// 正規化した `target` が、リポジトリの監査が読むリポジトリの中身か: 解析するディレクトリの中か、元の
    /// checkout の中で解析するディレクトリにも同じパスがあるもの (`node_modules` と `.git` の下を除く)。
    fn repository_content(&self, target: &Path) -> bool {
        let Some(dir) = self.roots.first() else {
            return false;
        };
        self.roots.iter().any(|root| {
            target.strip_prefix(root).is_ok_and(|inner| {
                !inner.components().any(|component| {
                    let name = component.as_os_str();
                    name.eq_ignore_ascii_case("node_modules") || name.eq_ignore_ascii_case(".git")
                }) && dir.join(inner).exists()
            })
        })
    }

    /// `target` の祖先の `node_modules` (`target` の中のファイルが bare の指定子を探す先) を辿る。
    fn walk_ancestor_modules<'scope>(
        &'scope self,
        scope: &rayon::Scope<'scope>,
        target: &Path,
    ) -> Option<()> {
        for ancestor in target.ancestors().skip(1) {
            let modules = ancestor.join("node_modules");
            match std::fs::metadata(&modules) {
                Ok(metadata) if metadata.is_dir() => {
                    let root = modules.canonicalize().ok()?;
                    self.add_base(&root)?;
                    scope.spawn(move |scope| self.walk_directory(scope, root));
                }
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) => {}
                Err(_) => return None,
            }
        }
        Some(())
    }

    /// 辿ったファイルを読んで確かめ、事実を集める。package.json を先に読み (読めないものの場所を
    /// 決めてから)、TS・JS 系のファイルを読む。どちらも [`map_with_budget`] で、大きいファイルを同時に
    /// 読む・字句を調べる・解析する量を予算に収める。
    fn facts(self, budget: ParseBudget) -> Option<InstalledTypeFacts> {
        let Self {
            read_bytes,
            parse_bytes,
            unknown,
            roots,
            visited: _,
            bases,
            files,
            links,
            hole_packages,
            ..
        } = self;
        if unknown.into_inner() {
            return None;
        }
        let links = links.into_inner().ok()?;
        let mut context = ReadContext {
            roots,
            bases: bases.into_inner().ok()?,
            link_targets: links
                .iter()
                .map(|(link, target)| (lowered(link), target.clone()))
                .collect(),
            aliases: HashMap::new(),
            manifests: HashMap::new(),
            malformed: Vec::new(),
            malformed_specifiers: Vec::new(),
            hole_packages: hole_packages.into_inner().ok()?,
            read_bytes,
            parse_bytes,
        };
        for (link, target) in links {
            context.aliases.entry(target).or_default().push(link);
        }
        let (manifests, sources): (Vec<ModuleFile>, Vec<ModuleFile>) = files
            .into_inner()
            .ok()?
            .into_iter()
            .partition(|file| matches!(file.kind, FileKind::Manifest));
        let mut malformed = Vec::new();
        for result in map_with_budget(
            &manifests,
            budget,
            |file| file.size,
            |file| context.read_manifest(file),
        )
        .ok()?
        {
            let manifest = result?;
            if manifest.imports.is_none() {
                malformed.push(manifest.directory.clone());
            }
            context
                .manifests
                .entry(lowered(&manifest.directory))
                .or_default()
                .push(manifest);
        }
        context.note_malformed(malformed)?;
        let mut bare = BTreeSet::new();
        let mut names = BTreeSet::new();
        for result in map_with_budget(
            &sources,
            budget,
            |file| file.size,
            |file| context.read_source(file),
        )
        .ok()?
        {
            let source = result?;
            names.extend(source.names);
            bare.extend(source.bare);
        }
        if bare
            .iter()
            .any(|specifier| context.bare_reaches_hidden(specifier))
        {
            return None;
        }
        Some(InstalledTypeFacts {
            object_members: names,
            bare_specifiers: bare,
        })
    }
}

/// link の置かれた `node_modules` の下のパッケージ名 ([`folded`]。scope だけの link は scope)。
fn package_of(link: &Path) -> Option<String> {
    let names: Vec<String> = link
        .components()
        .map(|component| folded(&component.as_os_str().to_string_lossy()))
        .collect();
    let index = names.iter().rposition(|name| name == "node_modules")?;
    match &names[index + 1..] {
        [scope, name, ..] if scope.starts_with('@') => Some(format!("{scope}/{name}")),
        [name, ..] => Some(name.clone()),
        [] => None,
    }
}

/// 比べるための、NFC に正規化して小文字にした名前 (大文字小文字や Unicode の正規化を区別しない
/// ファイルシステムでも漏らさない。区別するものでは、同じ名前とみなすものが増えるだけ)。
fn folded(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    text.nfc().collect::<String>().to_lowercase()
}

/// 比べるための、[`folded`] にしたパス。
fn lowered(path: &Path) -> String {
    folded(&path.to_string_lossy())
}

/// [`lowered`] にした `path` が、同じく `prefix` (区切りの境界で) の下か `prefix` そのものか。
fn lowered_under(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '\\']))
}

/// 辿り終えた後に、ファイルを読んで確かめる材料。
struct ReadContext {
    roots: Vec<PathBuf>,
    bases: Vec<PathBuf>,
    /// link のパス ([`lowered`]) → 先の実体。
    link_targets: HashMap<String, PathBuf>,
    /// 先の実体 → それを指す link のパス。
    aliases: HashMap<PathBuf, Vec<PathBuf>>,
    /// 読んだ package.json (ディレクトリの [`lowered`] ごと)。
    manifests: HashMap<String, Vec<ManifestRead>>,
    /// 厳密な JSON として読めない package.json のディレクトリ ([`lowered`])。
    malformed: Vec<String>,
    /// そのディレクトリを `node_modules` から指す bare の指定子 ([`folded`])。
    malformed_specifiers: Vec<String>,
    hole_packages: HashSet<String>,
    read_bytes: AtomicU64,
    parse_bytes: AtomicU64,
}

/// ファイルを見る位置 (実体のディレクトリか、link を通る位置)。
struct LogicalDirectory {
    directory: PathBuf,
    /// ディレクトリを指す link を通る位置なら、link より下の深さ。そこから上がる段数がこれ以下の相対の
    /// パスは、link の中 (実体では link の先の中) に留まり、ほかの位置から解いたものと同じファイルを指す。
    below_link: Option<usize>,
}

impl LogicalDirectory {
    /// `climb` 段まで上がる相対のパスが、ほかの位置から解いたものと同じ先になるか (確かめなくてよいか)。
    fn same_within(&self, climb: usize) -> bool {
        self.below_link.is_some_and(|depth| climb <= depth)
    }
}

/// 相対のパス `value` が、起点から最も上がる段数 (`a/../../x` は 1)。
fn climb_of(value: &str) -> usize {
    let mut depth = 0isize;
    let mut lowest = 0isize;
    for segment in value.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                depth -= 1;
                lowest = lowest.min(depth);
            }
            _ => depth += 1,
        }
    }
    lowest.unsigned_abs()
}

/// package.json を読んだ結果。
struct ManifestRead {
    /// package.json のある実体のディレクトリ。
    directory: PathBuf,
    /// 名前が `package.json` そのものか (大文字小文字の違う名前は、ファイルシステムによって TypeScript が
    /// 読まない)。
    exact_name: bool,
    /// `imports` の形。厳密な JSON として読めないものは None。
    imports: Option<SubpathImports>,
}

/// package.json の `imports` (`#` の指定子の解決先) の形。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubpathImports {
    Absent,
    /// キーが `*` を含まない `#` の名前で、条件ごとの値と配列の中まで全ての先が、同じパッケージの中の
    /// 相対のパス ([`relative_import_target`]) か null で、走査の範囲の中を指す。
    Relative,
    /// ほかの形 (別のパッケージ名・パターン・`../`・読めない値)。
    Unreadable,
}

/// TS・JS 系のファイルを読んだ結果。
struct SourceRead {
    names: BTreeSet<String>,
    bare: Vec<String>,
}

impl ReadContext {
    /// ファイルを読む。読む量の上限を超えるもの、読めないものは None。
    fn read(&self, file: &ModuleFile) -> Option<Vec<u8>> {
        if file.size > crate::commands::MAX_INPUT_SIZE as u64
            || !ModuleScan::take(&self.read_bytes, file.size)
        {
            return None;
        }
        crate::engine::bounded_read::read_file_limited(&file.path, file.size)
    }

    /// package.json を読む。厳密な JSON として読めないもの (UTF-8 でないもの・同じキーが 2 度あるものを
    /// 含む。TypeScript は寛容に読み、重なったキーの選び方は処理系で分かれ得る) は `imports` を None にし、
    /// その場所が解決に関わるかは後で決める。読めるものは、型とモジュールの入口
    /// ([`MANIFEST_ENTRY_FIELDS`]) が走査の範囲の中を指すこと ([`Self::check_target`]) を確かめ、`imports`
    /// の形 ([`subpath_imports`]) を返す。
    fn read_manifest(&self, file: &ModuleFile) -> Option<ManifestRead> {
        let bytes = self.read(file)?;
        let directory = file.path.parent()?;
        let mut manifest = ManifestRead {
            directory: directory.to_path_buf(),
            exact_name: file
                .path
                .file_name()
                .is_some_and(|name| name == "package.json"),
            imports: None,
        };
        let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
        let value = std::str::from_utf8(text)
            .ok()
            .filter(|_| has_duplicate_keys(text) == Some(false))
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok());
        let Some(value) = value else {
            return Some(manifest);
        };
        let Some(object) = value.as_object() else {
            manifest.imports = Some(SubpathImports::Absent);
            return Some(manifest);
        };
        let logical = self.logical_directories(directory, None)?;
        let reachable = |target: &str| {
            let climb = climb_of(target);
            logical.iter().all(|location| {
                location.same_within(climb)
                    || resolve_relative(&location.directory, target)
                        .is_some_and(|path| self.check_target(&path).is_some())
            })
        };
        for field in MANIFEST_ENTRY_FIELDS {
            let mut pending: Vec<&serde_json::Value> = object.get(field).into_iter().collect();
            while let Some(value) = pending.pop() {
                match value {
                    serde_json::Value::String(target) => {
                        let target = target.replace('\\', "/");
                        if is_absolute_specifier(&target)
                            || !pattern_stays_inside(&target, reachable)
                        {
                            return None;
                        }
                    }
                    serde_json::Value::Array(items) => pending.extend(items),
                    serde_json::Value::Object(entries) => pending.extend(entries.values()),
                    _ => {}
                }
            }
        }
        manifest.imports = Some(subpath_imports(object.get("imports"), reachable));
        Some(manifest)
    }

    /// 読めない package.json の場所を覚える。パッケージの入口 (`node_modules` の直下か scope の下の
    /// ディレクトリ。link の位置を含む) にあるものは、TypeScript がパッケージを解決するときに読むので None。
    /// ほかは、下のファイルを読んだとき・指定子が指すときに None にする。
    fn note_malformed(&mut self, directories: Vec<PathBuf>) -> Option<()> {
        for directory in directories {
            for location in self.logical_directories(&directory, None)? {
                let logical = location.directory;
                if package_root(&logical) {
                    return None;
                }
                let lowered_directory = lowered(&logical);
                // `node_modules` から指す bare の指定子 (`dep/fixtures/broken` など)。
                for ancestor in logical.ancestors().skip(1) {
                    if ancestor
                        .file_name()
                        .is_some_and(|name| name.eq_ignore_ascii_case("node_modules"))
                        && let Ok(inner) = logical.strip_prefix(ancestor)
                    {
                        let specifier = inner
                            .components()
                            .map(|component| component.as_os_str().to_string_lossy())
                            .collect::<Vec<_>>()
                            .join("/");
                        self.malformed_specifiers.push(folded(&specifier));
                    }
                }
                self.malformed.push(lowered_directory);
            }
        }
        Some(())
    }

    /// パスが、読めない package.json のディレクトリかその下か ([`lowered`] で比べる)。
    fn under_malformed(&self, path: &Path) -> bool {
        if self.malformed.is_empty() {
            return false;
        }
        let path = lowered(path);
        self.malformed
            .iter()
            .any(|directory| lowered_under(&path, directory))
    }

    /// bare の指定子が、リポジトリの中を指す link のパッケージか、読めない package.json のディレクトリを
    /// 指し得るか。
    fn bare_reaches_hidden(&self, specifier: &str) -> bool {
        let lowered_specifier = folded(&specifier.replace('\\', "/"));
        if self.malformed_specifiers.iter().any(|directory| {
            lowered_specifier == *directory
                || lowered_specifier.starts_with(&format!("{directory}/"))
        }) {
            return true;
        }
        // パッケージ名として正しくない名前でも、`node_modules` の下の同じ名前の link には着く。
        let name = folded(
            &package_name(specifier)
                .unwrap_or_else(|| specifier_head(specifier))
                .replace('\\', "/"),
        );
        self.hole_packages.contains(&name)
            || name
                .split_once('/')
                .is_some_and(|(scope, _)| self.hole_packages.contains(scope))
    }

    /// TS・JS 系のファイル `file` を読む。UTF-8 として読めないもの (UTF-16 の BOM を含む。TypeScript は
    /// 読む) は None。ファイル全体をコードとみなして reference とモジュールの指定子を拾い、相対・絶対の
    /// ものは実体と link の位置から解いて確かめ ([`Self::check_target`])、`#` のものは package.json の
    /// 範囲を確かめ ([`Self::subpath_scope`])、bare のもの (`#` のものを含む) を返す。ファイルを指す link
    /// で読んだファイルは、実体と link の位置で解決先 (隣のファイル・祖先の node_modules・package.json の
    /// 範囲) が変わり得るので、指定子か reference があれば None。`Object` を宣言し得る並びがあれば解析して、
    /// 大域の `interface Object` のメンバーの名前を集める。
    fn read_source(&self, file: &ModuleFile) -> Option<SourceRead> {
        let FileKind::Source(lang) = file.kind else {
            return None;
        };
        let bytes = self.read(file)?;
        let text =
            std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).ok()?;
        let mut trivia = Trivia::new(text);
        let mut relative = Vec::new();
        let mut subpath = false;
        let mut bare = Vec::new();
        for (name, value) in reference_directives(text, &mut trivia)? {
            match name {
                "path" => relative.push(value.to_owned()),
                "types" if is_path_like(value) => relative.push(value.to_owned()),
                "types" => push_bare(&mut bare, value)?,
                // `lib` は TypeScript 同梱の lib を読み、ほかの属性だけの指示はファイルを読まない。
                _ => {}
            }
        }
        for (module, value) in module_specifiers(text, &mut trivia)? {
            // `*` を含む `declare module` の名前は、解決できないモジュールに当てる宣言で、ほかの
            // モジュールを拡張しない。
            if module && value.contains('*') {
                continue;
            }
            if is_path_like(value) {
                relative.push(value.to_owned());
                continue;
            }
            // `#` の指定子は package.json の `imports` で解き、当たらなければ bare の名前として探される。
            subpath |= value.starts_with('#');
            push_bare(&mut bare, value)?;
        }
        if self.aliases.contains_key(&file.path) && !(relative.is_empty() && bare.is_empty()) {
            return None;
        }
        if !relative.is_empty() || subpath || !self.malformed.is_empty() {
            let logical = self.logical_directories(file.path.parent()?, Some(&file.path))?;
            // 読めない package.json は、下のファイルのモジュールの形式と `imports` を決める。
            if logical
                .iter()
                .any(|location| self.under_malformed(&location.directory))
            {
                return None;
            }
            for value in &relative {
                if is_absolute_specifier(value) {
                    return None;
                }
                let climb = climb_of(value);
                for location in &logical {
                    if !location.same_within(climb) {
                        self.check_target(&resolve_relative(&location.directory, value)?)?;
                    }
                }
            }
            if subpath {
                for location in &logical {
                    self.subpath_scope(&location.directory)?;
                }
            }
        }
        bare.sort_unstable();
        bare.dedup();
        let mut names = BTreeSet::new();
        if may_declare_object(text, &mut trivia)? {
            // tree-sitter と TypeScript で空白・識別子の扱いが分かれる文字があれば、宣言の名前と範囲を
            // 決められない (`interface Object<NEL>{ … }` の名前を、tree-sitter は `Object<NEL>` と読む)。
            if text.contains(AMBIGUOUS_CHARACTERS) {
                return None;
            }
            let size = text.len() as u64;
            if size > MAX_MODULE_PARSE_BYTES || !ModuleScan::take(&self.parse_bytes, size) {
                return None;
            }
            let tree = crate::engine::parser::parse_source(text.as_bytes(), lang).ok()?;
            global_object_members(text.as_bytes(), tree.root_node(), &mut names)?;
        }
        Some(SourceRead { names, bare })
    }

    /// 実体のディレクトリ `directory` (と、ファイル `file` を指す link) から、link を通って着く位置を
    /// 含めた全ての位置。TypeScript は reference で読んだファイルを link の位置のまま扱い、その中の相対の
    /// 指定子も link の位置から解く。多すぎれば None。
    fn logical_directories(
        &self,
        directory: &Path,
        file: Option<&Path>,
    ) -> Option<Vec<LogicalDirectory>> {
        let mut found = vec![LogicalDirectory {
            directory: directory.to_path_buf(),
            below_link: None,
        }];
        if self.aliases.is_empty() {
            return Some(found);
        }
        // ファイルを指す link の位置は、実体と隣のファイルが違う。
        if let Some(links) = file.and_then(|file| self.aliases.get(file)) {
            found.extend(links.iter().filter_map(|link| {
                Some(LogicalDirectory {
                    directory: link.parent()?.to_path_buf(),
                    below_link: None,
                })
            }));
        }
        let mut seen: HashSet<PathBuf> = found
            .iter()
            .map(|location| location.directory.clone())
            .collect();
        let mut next = 0;
        while next < found.len() {
            let current = found[next].directory.clone();
            next += 1;
            for ancestor in current.ancestors() {
                let Some(links) = self.aliases.get(ancestor) else {
                    continue;
                };
                let rest = current.strip_prefix(ancestor).ok()?.to_path_buf();
                for link in links {
                    let alias = link.join(&rest);
                    if seen.insert(alias.clone()) {
                        if found.len() >= MAX_LOGICAL_DIRECTORIES {
                            return None;
                        }
                        found.push(LogicalDirectory {
                            directory: alias,
                            below_link: Some(rest.components().count()),
                        });
                    }
                }
            }
        }
        Some(found)
    }

    /// パス `path` の link (辿ったもの) を、根に近いものから実体に置き換える。循環すれば None。
    fn follow_links(&self, path: &Path) -> Option<PathBuf> {
        let mut current = path.to_path_buf();
        if self.link_targets.is_empty() {
            return Some(current);
        }
        'hops: for _ in 0..MAX_LINK_HOPS {
            let components: Vec<Component<'_>> = current.components().collect();
            let mut prefix = PathBuf::new();
            for (index, component) in components.iter().enumerate() {
                prefix.push(component);
                if let Some(target) = self.link_targets.get(&lowered(&prefix)) {
                    let rest: PathBuf = components[index + 1..].iter().collect();
                    current = target.join(rest);
                    continue 'hops;
                }
            }
            return Some(current);
        }
        None
    }

    /// 相対・絶対の指定子か reference を解いたパス `target` を、TypeScript が読み得るファイルが全て読んだ
    /// ものか確かめる。TypeScript は `target` と同じディレクトリの、拡張子を補ったファイル (`x.ts`・
    /// `x.d.ts` など) をディレクトリ `x` より先に探すので、`target` の親が走査の範囲の中であることを求める
    /// (範囲の中は全て辿って読んでいる)。link は実体に置き換えて決め、リポジトリの中 (監査は大域の宣言を
    /// 見るが、依存がリポジトリの型を拡張・継承し得る) と読めない package.json の下は None。範囲の外は、親の
    /// ディレクトリが有れば読み得るので None (無ければ読めるものは無い)。
    fn check_target(&self, target: &Path) -> Option<()> {
        let physical = self.follow_links(target)?;
        if self.in_repository(&physical) || self.under_malformed(&physical) {
            return None;
        }
        let parent = physical.parent()?;
        if self.bases.iter().any(|base| parent.starts_with(base)) {
            return Some(());
        }
        match std::fs::metadata(parent) {
            Ok(metadata) if metadata.is_dir() => None,
            Ok(_) => Some(()),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                Some(())
            }
            Err(_) => None,
        }
    }

    /// `#` の指定子を、ファイルを見る位置 `directory` から TypeScript が使う package.json の範囲 (祖先で
    /// 最初に package.json のあるディレクトリ。link は実体に置き換えて探す) の `imports` で確かめる。範囲を
    /// 走査で読んだ package.json に決められ、`imports` が無いか、全ての先が同じパッケージの中の相対の
    /// パス ([`SubpathImports::Relative`]) のときだけ Some。範囲が走査の外 (パッケージに package.json が
    /// 無く、リポジトリの package.json に着くものなど)・名前の大文字小文字の違う package.json・別の
    /// パッケージ名やパターンを指す `imports` は None。
    fn subpath_scope(&self, directory: &Path) -> Option<()> {
        for ancestor in directory.ancestors() {
            let physical = self.follow_links(ancestor)?;
            if !self.bases.iter().any(|base| physical.starts_with(base)) {
                return None;
            }
            match self.manifests.get(&lowered(&physical)).map(Vec::as_slice) {
                None => {}
                Some([manifest]) if manifest.exact_name && manifest.directory == physical => {
                    return matches!(
                        manifest.imports,
                        Some(SubpathImports::Absent | SubpathImports::Relative)
                    )
                    .then_some(());
                }
                Some(_) => return None,
            }
        }
        None
    }

    /// `path` が、解析するディレクトリか元の checkout の中身 (`node_modules` と `.git` の下を除く) か。
    fn in_repository(&self, path: &Path) -> bool {
        let lowered_path = lowered(path);
        self.roots.iter().any(|root| {
            let root = lowered(root);
            lowered_under(&lowered_path, &root)
                && !Path::new(&lowered_path[root.len()..])
                    .components()
                    .any(|component| {
                        matches!(
                            component.as_os_str().to_str(),
                            Some("node_modules" | ".git")
                        )
                    })
        })
    }
}

/// ディレクトリ `directory` が、パッケージの入口 (`node_modules` の直下か、その下の scope の下) か。
fn package_root(directory: &Path) -> bool {
    let modules = |path: &Path| {
        path.file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("node_modules"))
    };
    let Some(parent) = directory.parent() else {
        return false;
    };
    modules(parent)
        || (parent
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with('@'))
            && parent.parent().is_some_and(modules))
}

/// bare の指定子を加える。`.`・`..` の区切りを含むもの (`pkg/../../x` は `node_modules` の外を指す) は
/// 決められないので None。空のものは指定子にならない。
fn push_bare(bare: &mut Vec<String>, specifier: &str) -> Option<()> {
    if specifier.is_empty() {
        return Some(());
    }
    if specifier
        .split(['/', '\\'])
        .any(|segment| matches!(segment, "." | ".."))
    {
        return None;
    }
    bare.push(specifier.to_owned());
    Some(())
}

/// 名前が package.json なら `Manifest`、TS 系のファイル (`.ts`・`.tsx`・`.mts`・`.cts`。宣言ファイルを
/// 含み、拡張子の大文字小文字は区別しない) と、`javascript` なら JS 系のファイルは `Source`。ほかは
/// None (読まない)。
fn module_file_kind(name: &std::ffi::OsStr, javascript: bool) -> Option<FileKind> {
    if name.eq_ignore_ascii_case("package.json") {
        return Some(FileKind::Manifest);
    }
    match source_language(&name.to_string_lossy()) {
        Some(Some(lang @ (LangId::Typescript | LangId::Tsx))) => Some(FileKind::Source(lang)),
        Some(Some(LangId::Javascript)) if javascript => Some(FileKind::Source(LangId::Javascript)),
        _ => None,
    }
}

/// TypeScript が相対・絶対として解く指定子か (`.`・`..`・`./`・`../` で始まるもの、絶対のパス)。
fn is_path_like(value: &str) -> bool {
    matches!(value, "." | "..")
        || ["./", "../", ".\\", "..\\"]
            .iter()
            .any(|prefix| value.starts_with(prefix))
        || is_absolute_specifier(value)
}

/// 絶対のパス (`/`・`\` で始まるもの、ドライブ名で始まるもの) か。
fn is_absolute_specifier(value: &str) -> bool {
    let bytes = value.as_bytes();
    value.starts_with(['/', '\\'])
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// `directory` から、`/`・`\` 区切りの相対の `value` を字句の上で解く (TypeScript も字句の上で畳む)。
/// 根より上の `..` は根に留める。区切りにドライブ名などの `:` を含むものは None。
fn resolve_relative(directory: &Path, value: &str) -> Option<PathBuf> {
    let mut path = directory.to_path_buf();
    for segment in value.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                path.pop();
            }
            segment if segment.contains(':') => return None,
            segment => path.push(segment),
        }
    }
    Some(path)
}

/// package.json の `imports` を厳密に読む。object で、キーが全て `#` で始まるパターンでない名前
/// ([`allowed_value_byte`] の字だけで、`*` も末尾の `/` も含まない) で、条件ごとの値と配列の中まで全ての
/// 先が null か、同じパッケージの中の相対のパス ([`relative_import_target`]) で `reachable` (走査の範囲の
/// 中を指す) なら [`SubpathImports::Relative`]。別のパッケージ名 (TypeScript は bare の指定子として
/// 解く)・パターン・ほかの値があれば [`SubpathImports::Unreadable`]。
fn subpath_imports(
    imports: Option<&serde_json::Value>,
    reachable: impl Fn(&str) -> bool,
) -> SubpathImports {
    let Some(imports) = imports else {
        return SubpathImports::Absent;
    };
    let Some(entries) = imports.as_object() else {
        return SubpathImports::Unreadable;
    };
    let mut pending = Vec::new();
    for (key, target) in entries {
        let Some(name) = key.strip_prefix('#') else {
            return SubpathImports::Unreadable;
        };
        if name.is_empty() || name.ends_with('/') || !name.bytes().all(allowed_value_byte) {
            return SubpathImports::Unreadable;
        }
        pending.push(target);
    }
    while let Some(target) = pending.pop() {
        match target {
            serde_json::Value::Null => {}
            serde_json::Value::String(target) => {
                if !relative_import_target(target) || !reachable(target) {
                    return SubpathImports::Unreadable;
                }
            }
            serde_json::Value::Array(items) => pending.extend(items),
            serde_json::Value::Object(conditions) => pending.extend(conditions.values()),
            _ => return SubpathImports::Unreadable,
        }
    }
    SubpathImports::Relative
}

/// `imports` の先として許す形: `./` で始まり、区切りが全て空でも `.`・`..`・`node_modules` でもなく、
/// [`allowed_value_byte`] の字だけでできた相対のパス。
fn relative_import_target(target: &str) -> bool {
    target.strip_prefix("./").is_some_and(|rest| {
        rest.split('/').all(|segment| {
            !matches!(segment, "" | "." | "..")
                && !segment.eq_ignore_ascii_case("node_modules")
                && segment.bytes().all(allowed_value_byte)
        })
    })
}

/// reference の値と `imports` のキー・先に許す字 (ASCII の英数字と `.`・`_`・`-`・`/`・`@`・`+`)。
/// 空白・引用符・`=`・`<`・`>`・`\`・`:`・`*`・`#` などを含む値は、TypeScript の版で読み方が分かれ得るか、
/// 解決先を決められない。
fn allowed_value_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'/' | b'@' | b'+')
}

/// JavaScript の識別子に使える文字 (ASCII の英数字・`_`・`$` と、Unicode の文字・数字・結合文字・連結の
/// 記号、ZWNJ・ZWJ)。
fn is_identifier_char(character: char) -> bool {
    if character.is_ascii() {
        return character.is_ascii_alphanumeric() || matches!(character, '_' | '$');
    }
    use unicode_general_category::{GeneralCategory, get_general_category};
    matches!(character, '\u{200c}' | '\u{200d}')
        || matches!(
            get_general_category(character),
            GeneralCategory::UppercaseLetter
                | GeneralCategory::LowercaseLetter
                | GeneralCategory::TitlecaseLetter
                | GeneralCategory::ModifierLetter
                | GeneralCategory::OtherLetter
                | GeneralCategory::LetterNumber
                | GeneralCategory::NonspacingMark
                | GeneralCategory::SpacingMark
                | GeneralCategory::DecimalNumber
                | GeneralCategory::ConnectorPunctuation
        )
}

/// 絞り込みで読み飛ばす文字: ASCII の空白と、識別子に使えない ASCII でない文字。どの処理系の空白と行の
/// 終わり (ECMAScript の WhiteSpace と LineTerminator、TypeScript の字句の U+0085・U+200B、Rust の
/// 空白) も、[`AMBIGUOUS_CHARACTERS`] も含む。読み飛ばしすぎは、語の後の文字列や `Object` を候補に足す
/// だけで、読み落とさない。
fn is_trivia_char(character: char) -> bool {
    if character.is_ascii() {
        return matches!(character, ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}');
    }
    !is_identifier_char(character)
}

/// `text[start..end]` の前後が、識別子の文字でも escape (`\`) でもないか (語として現れたか)。
fn word_boundary(text: &str, start: usize, end: usize) -> bool {
    let outside = |character: char| !is_identifier_char(character) && character != '\\';
    text[..start].chars().next_back().is_none_or(outside)
        && text[end..].chars().next().is_none_or(outside)
}

/// 語の後の空白とコメントを読み飛ばす。ファイル全体をコードとみなす (コメントや文字列の中の語の後も
/// 同じに読む)。`*/` と行の終わりは、直前に探した結果を使い回して前から探し、コメントの後から読み
/// 飛ばした結果を少しだけ覚えるので、行やコメントの数に比例する記憶を持たずに、コメントの中で語と
/// コメントの始まりを繰り返す入力でも線形に近い時間で済む。字句を調べる量の合計にも上限を掛ける。
struct Trivia<'a> {
    text: &'a str,
    /// 直前に `*/` を探した位置と、見つけた位置。
    close: Option<(usize, Option<usize>)>,
    /// 直前に行の終わりを探した位置と、見つけた位置。
    line_end: Option<(usize, usize)>,
    /// コメントの後の位置から読み飛ばした結果 (最近のものだけ)。
    skipped: [(usize, Option<usize>); 4],
    next_slot: usize,
    /// 字句を調べた量の残り。
    work: usize,
}

impl<'a> Trivia<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            close: None,
            line_end: None,
            skipped: [(usize::MAX, None); 4],
            next_slot: 0,
            work: text.len().saturating_mul(8).saturating_add(1 << 20),
        }
    }

    /// 字句を調べる量 `amount` を使う。上限を超えたら None (決められない)。
    fn spend(&mut self, amount: usize) -> Option<()> {
        self.work = self.work.checked_sub(amount)?;
        Some(())
    }

    /// `at` 以降の最初の `*/` の位置。
    fn close_after(&mut self, at: usize) -> Option<Option<usize>> {
        if let Some((from, found)) = self.close
            && from <= at
            && found.is_none_or(|found| at <= found)
        {
            return Some(found);
        }
        let found =
            memchr::memmem::find(&self.text.as_bytes()[at..], b"*/").map(|offset| at + offset);
        self.spend(found.map_or(self.text.len() - at, |found| found - at))?;
        self.close = Some((at, found));
        Some(found)
    }

    /// `at` 以降の最初の行の終わり (LF・CR・U+2028・U+2029。無ければ末尾)。
    fn line_end(&mut self, at: usize) -> Option<usize> {
        if let Some((from, found)) = self.line_end
            && from <= at
            && at <= found
        {
            return Some(found);
        }
        let bytes = self.text.as_bytes();
        let mut position = at;
        let found = loop {
            match memchr::memchr3(b'\n', b'\r', 0xe2, &bytes[position..]) {
                None => break bytes.len(),
                Some(offset) => {
                    let index = position + offset;
                    if bytes[index] != 0xe2
                        || matches!(bytes.get(index + 1..index + 3), Some([0x80, 0xa8 | 0xa9]))
                    {
                        break index;
                    }
                    position = index + 1;
                }
            }
        };
        self.spend(found - at)?;
        self.line_end = Some((at, found));
        Some(found)
    }

    /// `at` から空白とコメントを読み飛ばした位置。閉じないコメントは `Some(None)`。上限を超えたら None。
    fn skip(&mut self, mut at: usize) -> Option<Option<usize>> {
        let mut first_checkpoint = None;
        let result = loop {
            let rest = &self.text[at..];
            if rest.starts_with("/*") {
                let Some(close) = self.close_after(at + 2)? else {
                    break None;
                };
                at = close + 2;
            } else if rest.starts_with("//") {
                at = self.line_end(at + 2)?;
            } else if let Some(character) = rest.chars().next().filter(|c| is_trivia_char(*c)) {
                self.spend(character.len_utf8())?;
                at += character.len_utf8();
                continue;
            } else {
                break Some(at);
            }
            if let Some((_, known)) = self
                .skipped
                .iter()
                .find(|(checkpoint, _)| *checkpoint == at)
            {
                break *known;
            }
            first_checkpoint.get_or_insert(at);
        };
        if let Some(checkpoint) = first_checkpoint {
            self.skipped[self.next_slot] = (checkpoint, result);
            self.next_slot = (self.next_slot + 1) % self.skipped.len();
        }
        Some(result)
    }
}

/// 語の並びを探す automaton (最も長い一致)。
fn keyword_automaton(words: &[&str]) -> aho_corasick::AhoCorasick {
    aho_corasick::AhoCorasick::builder()
        .match_kind(aho_corasick::MatchKind::LeftmostLongest)
        .build(words)
        .expect("keywords are plain words")
}

/// `text` に、`Object` という名前の宣言になり得る並びがあるか: 宣言の語
/// ([`OBJECT_DECLARATION_KEYWORDS`]) の後に、空白 (識別子に使えない ASCII でない文字を含む) とコメントを
/// 挟んで、語の `Object` か escape を含む語が続く。ファイル全体をコードとみなす (コメントや文字列の中の
/// 並びも数え、字句の扱いの誤りで中身を隠さない)。閉じないコメントが続くものも候補にする。字句を調べる量の
/// 上限を超えたら None。
fn may_declare_object(text: &str, trivia: &mut Trivia<'_>) -> Option<bool> {
    static KEYWORDS: std::sync::OnceLock<aho_corasick::AhoCorasick> = std::sync::OnceLock::new();
    let keywords = KEYWORDS.get_or_init(|| keyword_automaton(&OBJECT_DECLARATION_KEYWORDS));
    for found in keywords.find_iter(text) {
        if !word_boundary(text, found.start(), found.end()) {
            continue;
        }
        let Some(at) = trivia.skip(found.end())? else {
            return Some(true);
        };
        let rest = &text[at..];
        let length = rest
            .char_indices()
            .find(|(_, character)| !is_identifier_char(*character))
            .map_or(rest.len(), |(index, _)| index);
        trivia.spend(length)?;
        if &rest[..length] == "Object" || rest[length..].starts_with('\\') {
            return Some(true);
        }
    }
    Some(false)
}

/// モジュールの指定子になり得る文字列の値と、それが `module` の後 (`declare module "…"` の名前) か。
/// [`SPECIFIER_KEYWORDS`] の語の後に (空白とコメントを挟んで) 続く文字列と、`import(`・`require(` の後に
/// 続く文字列とテンプレートを、許す形 ([`literal_value`]) だけ読む。ファイル全体をコードとみなす。許す形で
/// ない文字列があれば、指定子を決められないので None。
fn module_specifiers<'a>(text: &'a str, trivia: &mut Trivia<'_>) -> Option<Vec<(bool, &'a str)>> {
    static KEYWORDS: std::sync::OnceLock<aho_corasick::AhoCorasick> = std::sync::OnceLock::new();
    let keywords = KEYWORDS.get_or_init(|| keyword_automaton(&SPECIFIER_KEYWORDS));
    let mut found = Vec::new();
    for keyword in keywords.find_iter(text) {
        if !word_boundary(text, keyword.start(), keyword.end()) {
            continue;
        }
        let word = SPECIFIER_KEYWORDS[keyword.pattern().as_usize()];
        let Some(mut at) = trivia.skip(keyword.end())? else {
            continue;
        };
        // テンプレートは呼び出しの引数 (`import(`・`require(`) のときだけ指定子になる。
        let mut call = false;
        if matches!(word, "import" | "require") && text[at..].starts_with('(') {
            let Some(next) = trivia.skip(at + 1)? else {
                continue;
            };
            at = next;
            call = true;
        }
        let rest = &text[at..];
        let quote = match rest.chars().next() {
            Some(quote @ ('"' | '\'')) => quote,
            Some('`') if call => '`',
            _ => continue,
        };
        match literal_value(&rest[1..], quote) {
            Literal::Value(value, scanned) => {
                trivia.spend(scanned)?;
                found.push((word == "module", value));
            }
            Literal::NotSpecifier(scanned) => trivia.spend(scanned)?,
            Literal::Unreadable => return None,
        }
    }
    Some(found)
}

/// 文字列リテラルを読んだ結果。
enum Literal<'a> {
    /// 許す形の値と、読んだ大きさ。
    Value(&'a str, usize),
    /// 指定子にならない (閉じない・LF か CR で切れる文字列・置換のあるテンプレート)。読んだ大きさ。
    NotSpecifier(usize),
    /// 許す形でない。
    Unreadable,
}

/// 引用符 `quote` で始まった文字列リテラルの、`rest` (引用符の後) から閉じる引用符までの値を、許す形
/// だけ読む: escape (`\`)・ECMAScript の行の終わり (LF・CR・U+2028・U+2029)・[`AMBIGUOUS_CHARACTERS`]
/// を含まないもの。escape の解き方 (8 進数・サロゲート・行の続き) と、文字列の中の U+2028・U+2029
/// (ES2019 から文字列に入る) やテンプレートの改行 (CR LF を LF にする) の扱いは、処理系や版で分かれ得る
/// ので、値を決めずに [`Literal::Unreadable`] にする。文字列 (`"`・`'`) が LF か CR で切れるもの
/// (TypeScript は閉じない文字列として扱う) と、置換 (`${`) のあるテンプレートは指定子にならない。
fn literal_value(rest: &str, quote: char) -> Literal<'_> {
    for (index, character) in rest.char_indices() {
        match character {
            character if character == quote => {
                return Literal::Value(&rest[..index], index + 1);
            }
            '\n' | '\r' if quote != '`' => return Literal::NotSpecifier(index),
            '$' if quote == '`' && rest[index + 1..].starts_with('{') => {
                return Literal::NotSpecifier(index);
            }
            '\\' | '\n' | '\r' | '\u{2028}' | '\u{2029}' => return Literal::Unreadable,
            character if AMBIGUOUS_CHARACTERS.contains(&character) => return Literal::Unreadable,
            _ => {}
        }
    }
    Literal::NotSpecifier(rest.len())
}

/// ファイルの reference の指示の、許す形 ([`allowed_reference`]) の属性の名前と値。TypeScript はファイルの
/// 先頭のコメントだけを読むが、ファイルのどこにある `///` (行の途中・コメントや文字列の中を含む) も見る。
/// TypeScript が reference と読み得る行 ([`may_be_reference`]) が許す形でなければ None (属性の読み方は版で
/// 分かれる: 5.9 は空白の後の最初の `path=` を、7.0 は最後のものを読み、U+0085 や `/>` を含む値の扱いも
/// 違う)。字句を調べる量の上限を超えたら None。
fn reference_directives<'a>(
    text: &'a str,
    trivia: &mut Trivia<'_>,
) -> Option<Vec<(&'static str, &'a str)>> {
    let mut found = Vec::new();
    for start in memchr::memmem::find_iter(text.as_bytes(), b"///") {
        let end = trivia.line_end(start)?;
        let line = &text[start + 3..end];
        if let Some(directive) = allowed_reference(line) {
            found.push(directive);
        } else if may_be_reference(line) {
            return None;
        }
    }
    Some(found)
}

/// `///` の後の行 `line` (行の終わりは ECMAScript の LineTerminator) が、許す形の reference の指示なら、
/// 属性の名前と値。許す形: ASCII の空白 (空白とタブ) を挟んで `<reference`、1 つ以上の ASCII の空白、
/// 既知の属性 ([`REFERENCE_ATTRIBUTES`]) を 1 つだけ `name="value"` か `name='value'` (`=` の前後に空白
/// なし。値は空でなく [`allowed_value_byte`] の字だけ)、ASCII の空白を挟んで `/>`、その後は行の終わりまで
/// ASCII の空白だけ。
fn allowed_reference(line: &str) -> Option<(&'static str, &str)> {
    let rest = line
        .trim_start_matches([' ', '\t'])
        .strip_prefix("<reference")?;
    let attribute = rest.trim_start_matches([' ', '\t']);
    if attribute.len() == rest.len() {
        return None;
    }
    let (name, rest) = REFERENCE_ATTRIBUTES.iter().find_map(|name| {
        let rest = attribute.strip_prefix(name)?.strip_prefix('=')?;
        Some((*name, rest))
    })?;
    let quote = rest
        .chars()
        .next()
        .filter(|quote| matches!(quote, '"' | '\''))?;
    let rest = &rest[1..];
    let end = rest.find(quote)?;
    let value = &rest[..end];
    if value.is_empty() || !value.bytes().all(allowed_value_byte) {
        return None;
    }
    let tail = rest[end + 1..]
        .trim_start_matches([' ', '\t'])
        .strip_prefix("/>")?;
    tail.bytes()
        .all(|byte| matches!(byte, b' ' | b'\t'))
        .then_some((name, value))
}

/// `///` の後の行 `line` を、TypeScript (版を問わず) が reference の指示と読み得るか: 空白になり得る文字
/// ([`may_be_space`]) を飛ばして `<`、さらに飛ばして `reference` (大文字小文字を区別しない) が続く。
fn may_be_reference(line: &str) -> bool {
    line.trim_start_matches(may_be_space)
        .strip_prefix('<')
        .and_then(|rest| {
            rest.trim_start_matches(may_be_space)
                .get(.."reference".len())
        })
        .is_some_and(|tag| tag.eq_ignore_ascii_case("reference"))
}

/// どれかの処理系で空白になり得る文字 (Rust の空白・ECMAScript の WhiteSpace と LineTerminator・
/// TypeScript の字句の空白と、[`AMBIGUOUS_CHARACTERS`])。
fn may_be_space(character: char) -> bool {
    character.is_whitespace() || AMBIGUOUS_CHARACTERS.contains(&character)
}

/// 解析した TS・JS 系のファイルの、大域の `interface Object` の宣言のメンバーの名前を `names` に足す。
/// module でないファイルと、`global` を含む module では、どの `interface Object` も大域の宣言と
/// みなす (`declare global` の中だけを選ばない)。値だけを作る `Object` (`declare var Object:
/// ObjectConstructor` の var・let・const) は型のメンバーを変えないので妨げない。次のどれかがあれば None:
/// 解析できない・escape を含む識別子がある、`export as namespace Object` (UMD の大域の名前)、型の `Object`
/// を作る・変えるほかの束縛 (class・namespace・型の別名・enum・関数・import など)、名前を決められない
/// 宣言 ([`interface_member_names`])。
fn global_object_members(
    source: &[u8],
    root: Node<'_>,
    names: &mut BTreeSet<String>,
) -> Option<()> {
    if root.has_error()
        || any_node(root, Children::All, |node| escaped_identifier(node, source))
        || exports_global_namespace(root, source, "Object")
    {
        return None;
    }
    if has_module_marker(root) && memchr::memmem::find(source, b"global").is_none() {
        return Some(());
    }
    for binding in collect_bindings_named(root, source, "Object") {
        match binding.kind() {
            "interface_declaration" => interface_member_names(binding, source, names)?,
            "variable_declarator" => {}
            // `name` field を持つ型の参照 (`Object<T>`・`globalThis.Object`) と、ほかの型・class の
            // メンバーや引数の名前は、大域の `Object` の型を変えない。
            "generic_type"
            | "nested_type_identifier"
            | "property_signature"
            | "method_signature"
            | "abstract_method_signature"
            | "method_definition"
            | "public_field_definition"
            | "required_parameter"
            | "optional_parameter" => {}
            _ => return None,
        }
    }
    Some(())
}

/// トップレベルに `export as namespace <name>` があるか。
fn exports_global_namespace(root: Node<'_>, source: &[u8], name: &str) -> bool {
    let mut cursor = root.walk();
    root.named_children(&mut cursor).any(|statement| {
        if statement.kind() != "export_statement" {
            return false;
        }
        let mut tokens = statement.walk();
        let children: Vec<Node<'_>> = statement.children(&mut tokens).collect();
        children.iter().any(|child| child.kind() == "namespace")
            && children.iter().any(|child| {
                child.kind() == "identifier" && child.utf8_text(source).ok() == Some(name)
            })
    })
}

/// interface の宣言のメンバーの名前を `names` に足す。呼び出し・構築のシグネチャは名前を足さない。
/// 型引数・`extends` (継いだメンバーの名前を決められない)、index signature・計算した名前・数の名前
/// (TypeScript は数として正規化する。`1e999` は `Infinity`)・escape を含む文字列の名前があれば None。
fn interface_member_names(
    declaration: Node<'_>,
    source: &[u8],
    names: &mut BTreeSet<String>,
) -> Option<()> {
    let mut cursor = declaration.walk();
    if declaration.child_by_field_name("type_parameters").is_some()
        || declaration
            .named_children(&mut cursor)
            .any(|child| child.kind() == "extends_type_clause")
    {
        return None;
    }
    let body = declaration.child_by_field_name("body")?;
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        match member.kind() {
            "comment" | "call_signature" | "construct_signature" => {}
            "property_signature" | "method_signature" => {
                let name = member.child_by_field_name("name")?;
                let text = name.utf8_text(source).ok()?;
                let text = match name.kind() {
                    "property_identifier" => text,
                    "string" => text
                        .get(1..text.len().checked_sub(1)?)
                        .filter(|inner| !inner.contains('\\'))?,
                    _ => return None,
                };
                names.insert(text.to_owned());
            }
            _ => return None,
        }
    }
    Some(())
}

#[cfg(test)]
mod tests;
