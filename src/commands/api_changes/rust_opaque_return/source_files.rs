//! 比べるファイルを並列に読んで解析し、漏れる先の候補の無い package を先に外す (Issue #863)。
//!
//! 不透明な戻り値の比較が出すのは、公開の関数 (不透明な戻り値か async) の変化と、比べ切れなかったファイルの申告だけで
//! ある。旧新のどちらの版にも候補の関数が無く、ファイルを全て読めた package は、宣言と依存を集めても何も出ないので、
//! 構文解析だけで終える。候補かは [`Survey`] が、比較 ([`Snapshot::add_tree`]) が公開の関数にする条件より広く見る。

use super::*;
use crate::commands::api_changes::prepare::GeneratedUndetermined;
use crate::commands::api_changes::rust_dependencies::ParsedFile;
use crate::commands::api_changes::rust_dependencies::crates::CratePackages;
use crate::engine::parse_budget::{ParseBudget, map_with_budget};
use std::path::Path;
use std::sync::Arc;
use tree_sitter::Node;

/// 1 度に並列に読むファイルの数 (全体の上限を超えた後のファイルを読み過ぎない)。
const READ_AT_ONCE: usize = 512;
/// ファイルがこの数より多ければ、base の中身を 1 つずつ読む前に、blob の id で作業ツリーと同じかを確かめる
/// (`cat-file` の往復は Windows で 1 つ約 1 ms かかる)。
const LIST_BASE_ABOVE: usize = 64;

/// 差分の中の package の Rust のファイル。
pub(super) struct SourceFile {
    pub(super) path: String,
    pub(super) package: String,
    /// 旧新の中身。比べないファイル (テストのパス・生成物・上限を超えたファイル) は None。
    pub(super) versions: Option<Versions>,
}

/// 比べるファイルの旧新の中身。
#[derive(Default)]
pub(super) struct Versions {
    pub(super) old: Option<Version>,
    pub(super) new: Option<Version>,
    /// 作業ツリーにあるのに読めなかった。
    pub(super) unread: bool,
}

/// 版のファイルの中身。旧新で同じ中身なら同じ [`Version`] を持つ。
#[derive(Clone)]
pub(super) struct Version(Arc<Surveyed>);

struct Surveyed {
    source: Arc<Vec<u8>>,
    /// 解析の結果。1 つの大きさの上限を超えて解析しなかったなら None。
    parsed: Option<Parsed>,
}

struct Parsed {
    /// 解析した木 (構文エラーなら木を持たない)。候補が無さそうな package では残さない。
    file: Option<ParsedFile>,
    broken: bool,
    survey: Survey,
}

impl Version {
    fn new(source: ParsedOrRead, keep: bool) -> Self {
        let bytes = source.source().clone();
        let parsed = (bytes.len() <= MAX_FILE_BYTES).then(|| {
            let file = match source {
                ParsedOrRead::Parsed(file) => file,
                ParsedOrRead::Read(source) => ParsedFile::parse(source),
            };
            Parsed {
                broken: file.tree.is_none(),
                survey: file
                    .tree
                    .as_ref()
                    .map(|tree| Survey::of(tree.root_node(), &file.source))
                    .unwrap_or_default(),
                file: keep.then_some(file),
            }
        });
        Self(Arc::new(Surveyed {
            source: bytes,
            parsed,
        }))
    }

    /// `other` と同じ中身として読んだか。
    pub(super) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// 1 つの大きさの上限を超えたか。
    pub(super) fn oversized(&self) -> bool {
        self.0.parsed.is_none()
    }

    /// 解析した中身のうち、残したもの。
    pub(super) fn kept(&self) -> Option<&ParsedFile> {
        self.0.parsed.as_ref()?.file.as_ref()
    }

    /// 解析した中身 (残していなければ解析し直す)。
    pub(super) fn file(&self) -> ParsedFile {
        self.kept()
            .cloned()
            .unwrap_or_else(|| ParsedFile::parse(self.0.source.clone()))
    }

    /// 構文木で見たもの。
    pub(super) fn survey(&self) -> Option<&Survey> {
        Some(&self.0.parsed.as_ref()?.survey)
    }

    /// 宣言を集めて比べるまでもないか: 全て読めて、候補が無い。
    fn settled(&self) -> bool {
        self.0
            .parsed
            .as_ref()
            .is_some_and(|parsed| !parsed.broken && !parsed.survey.candidate)
    }
}

/// 差分の中の package のファイルと、読むのを止めた理由。
#[derive(Default)]
pub(super) struct Listing {
    pub(super) files: Vec<SourceFile>,
    /// 全体の上限を超えたファイルの package と理由。後のファイルは読まない。
    pub(super) stopped: Option<(String, &'static str)>,
    /// 属性を解決できず、生成物として外さなかったファイル。
    pub(super) undetermined: Vec<GeneratedUndetermined>,
}

impl Listing {
    /// 宣言と依存を集めて比べる package のファイルだけを残す。候補が無く、比べるファイルを全て読めた package は、比べても
    /// 何も出さない。
    pub(super) fn retain_compared(&mut self) {
        use rayon::prelude::*;

        #[cfg(test)]
        if tests::COMPARE_ALL.get() {
            return;
        }
        let compared: BTreeSet<String> = self
            .files
            .iter()
            .filter(|file| {
                file.versions.as_ref().is_some_and(|versions| {
                    versions.unread
                        || [&versions.old, &versions.new]
                            .into_iter()
                            .flatten()
                            .any(|version| !version.settled())
                })
            })
            .map(|file| file.package.clone())
            .collect();
        let (kept, dropped): (Vec<_>, Vec<_>) = std::mem::take(&mut self.files)
            .into_iter()
            .partition(|file| compared.contains(&file.package));
        self.files = kept;
        // 大きい crate の構文木は、解放にも解析の数分の 1 の時間がかかる。
        dropped.into_par_iter().for_each(drop);
    }
}

/// 宣言を集める前に、構文木だけで見るもの。
#[derive(Default)]
pub(super) struct Survey {
    /// 不透明な型の漏れる関数の候補になり得る書き方がある: 可視性の修飾 (種類を問わない) の付いた関数と、trait と
    /// trait の impl の関数のうち、戻り値に `impl Trait` か型のマクロを書いたものか async のもの、`impl Trait` の
    /// 型別名・関連型、項目の位置のマクロのトークンの中のこれらの書き方。修飾の無い関数と固有のメソッドは、公開の
    /// 関数にならない (`symbols::is_symbol_exported`)。
    candidate: bool,
    /// 比較が公開の関数にし得る関数 ([`opaque_function`]) の宣言の開始位置。
    pub(super) opaque_functions: Vec<(usize, usize)>,
    /// 直前の属性に `test` の名前のある inline module の経路 (ファイルの中)。
    pub(super) test_modules: Vec<Vec<String>>,
}

impl Survey {
    /// 構文木 `root` を見る。[`Snapshot::add_tree`] と同じく、関数の本体や型の中へは降りない。
    pub(super) fn of(root: Node<'_>, source: &[u8]) -> Self {
        let mut survey = Self::default();
        // 囲む module の深さと名前と、囲む trait・trait の impl の深さ。
        let mut modules: Vec<(usize, String)> = Vec::new();
        let mut traits: Vec<usize> = Vec::new();
        let mut attributes = AttributeRun::default();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
            while modules.last().is_some_and(|(level, _)| *level >= depth) {
                modules.pop();
            }
            while traits.last().is_some_and(|level| *level >= depth) {
                traits.pop();
            }
            let (preceding, _) = attributes.visit(node, depth);
            let walk = match node.kind() {
                "mod_item" => {
                    if let Some(name) = node
                        .child_by_field_name("name")
                        .and_then(|name| name.utf8_text(source).ok())
                    {
                        let name = crate::language::normalize_identifier(
                            crate::language::LangId::Rust,
                            name,
                        );
                        modules.push((depth, name.into_owned()));
                    }
                    if mentions_test(&preceding, source) {
                        survey
                            .test_modules
                            .push(modules.iter().map(|(_, name)| name.clone()).collect());
                    }
                    Walk::Descend
                }
                "trait_item" => {
                    traits.push(depth);
                    Walk::Descend
                }
                "impl_item" => {
                    if node.child_by_field_name("trait").is_some() {
                        traits.push(depth);
                    }
                    Walk::Descend
                }
                "function_item" | "function_signature_item" => {
                    if opaque_function(node) {
                        let start = node.start_position();
                        survey.opaque_functions.push((start.row, start.column));
                    }
                    survey.candidate |= candidate_function(node, !traits.is_empty());
                    Walk::Skip
                }
                "type_item" | "associated_type" => {
                    survey.candidate |=
                        any_node(node, Children::Named, |node| node.kind() == "abstract_type");
                    Walk::Skip
                }
                "macro_invocation" | "macro_definition" => {
                    survey.candidate |= candidate_tokens(node);
                    Walk::Skip
                }
                "attribute_item"
                | "inner_attribute_item"
                | "line_comment"
                | "block_comment"
                | "struct_item"
                | "enum_item"
                | "union_item"
                | "const_item"
                | "static_item"
                | "use_declaration" => Walk::Skip,
                _ => Walk::Descend,
            };
            ControlFlow::Continue(walk)
        });
        survey
    }
}

/// `mod` の宣言の直前の属性 `attributes` の有る条件に、`test` の名前があるか。
pub(super) fn mentions_test(attributes: &[Node<'_>], source: &[u8]) -> bool {
    super::super::rust_declarations::conditions_after(attributes, source)
        .iter()
        .any(|token| matches!(token.as_str(), "identifier:test" | "identifier:r#test"))
}

/// 関数 `node` が候補になり得るか。`visible` は、修飾が無くても公開になり得る trait・trait の impl の中か。
fn candidate_function(node: Node<'_>, visible: bool) -> bool {
    let mut cursor = node.walk();
    let (mut visible, mut asynchronous) = (visible, false);
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "visibility_modifier" => visible = true,
            "function_modifiers" => {
                asynchronous = any_node(child, Children::All, |node| node.kind() == "async");
            }
            _ => {}
        }
    }
    visible
        && (asynchronous
            || node.child_by_field_name("return_type").is_some_and(|ty| {
                any_node(ty, Children::Named, |node| {
                    matches!(node.kind(), "abstract_type" | "macro_invocation")
                })
            }))
}

/// マクロの呼び出しか定義 `node` のトークンに、候補の関数を作り得る書き方 (`async` と、`->` の後の `impl`) があるか。
fn candidate_tokens(node: Node<'_>) -> bool {
    let mut returns = false;
    walk_preorder(node, Children::All, |token, _| {
        match token.kind() {
            "async" => return ControlFlow::Break(()),
            "impl" if returns => return ControlFlow::Break(()),
            "->" => returns = true,
            "{" | ";" => returns = false,
            _ => {}
        }
        ControlFlow::Continue(Walk::Descend)
    })
    .is_break()
}

/// ソースの字面に候補の書き方がありそうか。構文木を残すかを決めるだけで、候補かは [`Survey`] が決める。
fn suggests_candidate(source: &[u8]) -> bool {
    memchr::memmem::find(source, b"async").is_some()
        || memchr::memmem::find_iter(source, b"impl").any(|at| {
            // 行の先頭の `impl` と `unsafe impl` は、ほとんどが impl ブロック。
            let line = memchr::memrchr(b'\n', &source[..at]).map_or(0, |newline| newline + 1);
            !matches!(source[line..at].trim_ascii(), b"" | b"unsafe")
        })
}

/// 作業ツリーのファイルを読んだ結果。
#[derive(Default)]
struct ReadFile {
    /// 比べないファイル。
    skipped: bool,
    exists: bool,
    source: Option<ParsedOrRead>,
    /// base の中身も同じと確かめた。
    unchanged: bool,
    undetermined: Vec<GeneratedUndetermined>,
}

/// 読んだ中身 (ほかの比較で解析済みなら、その木も)。
#[derive(Clone)]
enum ParsedOrRead {
    Parsed(ParsedFile),
    Read(Arc<Vec<u8>>),
}

impl ParsedOrRead {
    fn source(&self) -> &Arc<Vec<u8>> {
        match self {
            Self::Parsed(file) => &file.source,
            Self::Read(source) => source,
        }
    }
}

/// base の版 `rev` の、`dir` の下の package `packages` の Rust のファイルの blob の id。読めなければ空 (中身を 1 つずつ
/// 読んで比べる)。
fn base_blob_ids(
    dir: &str,
    rev: &str,
    packages: &BTreeSet<String>,
) -> HashMap<String, gix::ObjectId> {
    // 大きいリポジトリの全体を並べないよう、package のディレクトリに絞る (`dir` 自身の package なら全体)。
    let directories: Vec<String> = if packages.contains("") {
        Vec::new()
    } else {
        packages
            .iter()
            .map(|package| format!("{package}/"))
            .collect()
    };
    let listing = crate::commands::git_input::validate_git_revision(rev, "git revision")
        .ok()
        .and_then(|()| {
            crate::git_support::git_command_for_dir(dir)
                .args(["ls-tree", "-r", "-z", rev, "--"])
                .args(directories)
                .current_dir(dir)
                .env("GIT_OPTIONAL_LOCKS", "0")
                .stderr(std::process::Stdio::null())
                .output()
                .ok()
        })
        .filter(|output| output.status.success());
    let Some(listing) = listing else {
        return HashMap::new();
    };
    listing
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|entry| {
            // `<mode> <種類> <id>` とパスをタブで区切る。
            let (header, path) = std::str::from_utf8(entry).ok()?.split_once('\t')?;
            let id = header.split_once(" blob ")?.1;
            path.ends_with(".rs")
                .then(|| gix::ObjectId::from_hex(id.as_bytes()).ok())
                .flatten()
                .map(|id| (path.to_owned(), id))
        })
        .collect()
}

/// `dir` のパス `path` を、比べるファイルなら読む。`known` は解析済みの中身、`base` は base の blob の id。
fn read_file(
    dir: &str,
    path: &str,
    known: Option<&ParsedFile>,
    base: Option<&gix::ObjectId>,
    lookup: Option<&mut crate::engine::gitattributes::AttributeLookup<'_>>,
    canonical: Option<&Path>,
) -> ReadFile {
    if is_test_path(Path::new(path)) {
        return ReadFile {
            skipped: true,
            ..ReadFile::default()
        };
    }
    let exists = Path::new(dir).join(path).is_file();
    let df = crate::models::impact::DiffFile {
        old_path: path.to_owned(),
        new_path: if exists {
            path.to_owned()
        } else {
            "/dev/null".to_owned()
        },
        hunks: Vec::new(),
        deleted_old_source: None,
    };
    let mut undetermined = Vec::new();
    let skipped = should_skip_diff_file(&df, lookup, canonical, &mut undetermined);
    let source = (exists && !skipped)
        .then(|| match known {
            Some(file) => Some(ParsedOrRead::Parsed(file.clone())),
            None => load_new_source(dir, path)
                .map(|source| ParsedOrRead::Read(Arc::new(source.to_vec()))),
        })
        .flatten();
    let unchanged = source.as_ref().zip(base).is_some_and(|(source, id)| {
        gix::objs::compute_hash(id.kind(), gix::objs::Kind::Blob, source.source())
            .is_ok_and(|hash| hash == *id)
    });
    ReadFile {
        skipped,
        exists,
        source,
        unchanged,
        undetermined,
    }
}

/// 解析する中身 1 つ。旧新で同じ中身は 1 つにまとめる。
struct Unparsed {
    /// ファイルの番号と、旧新のどちらの版のものか。
    file: usize,
    old: bool,
    new: bool,
    source: ParsedOrRead,
}

/// `paths` (整列済み) のうち、package `packages` のファイルを読んで解析する。
pub(super) fn read(
    inputs: &DetectionInputs<'_>,
    packages: &BTreeSet<String>,
    paths: Vec<String>,
) -> Listing {
    use rayon::prelude::*;

    let known = inputs.rust_crates.parsed_files();
    let canonical = std::fs::canonicalize(inputs.dir).ok();
    let resolver = canonical
        .as_deref()
        .map(crate::engine::gitattributes::AttributeResolver::open);
    let mut owners = CratePackages::new(inputs.dir);
    let listed: Vec<(String, String)> = paths
        .into_iter()
        .filter(|path| path.ends_with(".rs") && crate::engine::impact::is_safe_diff_path(path))
        .filter_map(|path| {
            let package = owners
                .of(&path)
                .filter(|package| packages.contains(package))?;
            Some((path, package))
        })
        .collect();
    let base = if listed.len() > LIST_BASE_ABOVE {
        base_blob_ids(inputs.dir, inputs.base_blobs.rev(), packages)
    } else {
        HashMap::new()
    };
    let mut listing = Listing::default();
    let mut unparsed: Vec<Unparsed> = Vec::new();
    let (mut files, mut bytes) = (0usize, 0usize);
    'files: for listed in listed.chunks(READ_AT_ONCE) {
        let parsed: Vec<Option<ParsedFile>> = listed
            .iter()
            .map(|(path, _)| known.worktree(path))
            .collect();
        let read: Vec<ReadFile> = listed
            .par_iter()
            .zip(&parsed)
            .map_init(
                || resolver.as_ref().map(|resolver| resolver.lookup()),
                |lookup, ((path, _), parsed)| {
                    read_file(
                        inputs.dir,
                        path,
                        parsed.as_ref(),
                        base.get(path),
                        lookup.as_mut(),
                        canonical.as_deref(),
                    )
                },
            )
            .collect();
        for ((path, package), read) in listed.iter().zip(read) {
            let index = listing.files.len();
            listing.files.push(SourceFile {
                path: path.clone(),
                package: package.clone(),
                versions: None,
            });
            listing.undetermined.extend(read.undetermined);
            if read.skipped {
                continue;
            }
            files += 1;
            if files > MAX_FILES {
                listing.stopped = Some((package.clone(), "more than 10000 source files"));
                break 'files;
            }
            let new = read.source;
            let old = if read.unchanged {
                new.clone()
            } else if let Some(file) = known.base(path) {
                Some(ParsedOrRead::Parsed(file))
            } else {
                let source = inputs.base_blobs.read(path);
                source.map(|source| ParsedOrRead::Read(Arc::new(source)))
            };
            let size = |source: &Option<ParsedOrRead>| {
                source.as_ref().map_or(0, |source| source.source().len())
            };
            bytes += size(&old) + size(&new);
            if bytes > MAX_BYTES {
                listing.stopped = Some((package.clone(), "more than 64 MiB of source text"));
                break 'files;
            }
            listing.files[index].versions = Some(Versions {
                unread: read.exists && new.is_none(),
                ..Versions::default()
            });
            let same = old
                .as_ref()
                .zip(new.as_ref())
                .is_some_and(|(old, new)| old.source() == new.source());
            let versions = if same {
                [(true, true, new), (false, false, None)]
            } else {
                [(true, false, old), (false, true, new)]
            };
            for (old, new, source) in versions {
                if let Some(source) = source {
                    unparsed.push(Unparsed {
                        file: index,
                        old,
                        new,
                        source,
                    });
                }
            }
        }
    }
    let package = |file: &Unparsed| listing.files[file.file].package.as_str();
    let suggested: HashSet<&str> = unparsed
        .par_iter()
        .filter(|file| suggests_candidate(file.source.source()))
        .map(package)
        .collect();
    let parse =
        |file: &Unparsed| Version::new(file.source.clone(), suggested.contains(package(file)));
    let size = |file: &Unparsed| file.source.source().len() as u64;
    // 予算は同時に解析する量だけを決め、結果を変えない。正しくない指定は、dead-code の検出が失敗させる。
    let budget = ParseBudget::from_env().unwrap_or_default();
    let parsed = map_with_budget(&unparsed, budget, size, parse)
        .unwrap_or_else(|_| unparsed.iter().map(parse).collect());
    for (file, version) in unparsed.iter().zip(parsed) {
        let Some(versions) = &mut listing.files[file.file].versions else {
            continue;
        };
        if file.old {
            versions.old = Some(version.clone());
        }
        if file.new {
            versions.new = Some(version);
        }
    }
    listing
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::tests::common::*;

    thread_local! {
        /// 候補の無い package も、宣言と依存を集めて比べる。
        pub(super) static COMPARE_ALL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// 不透明な型が外へ漏れる関数になり得る書き方。`0u8` を変えると、隠れた型か本体が変わる。
    const MAY_LEAK: [&str; 20] = [
        // 可視性の種類を問わない
        "pub fn made() -> impl Sized { 0u8 }",
        "pub(crate) fn made() -> impl Sized { 0u8 }",
        "pub(super) fn made() -> impl Sized { 0u8 }",
        "pub(in crate) fn made() -> impl Sized { 0u8 }",
        // async と、ほかの修飾子
        "pub async fn made() { let _kept = 0u8; }",
        "pub async unsafe fn made() -> u8 { 0u8 }",
        // 入れ子の戻り値と、型のマクロ
        "pub fn made() -> Option<Vec<impl Sized>> { Some(vec![0u8]) }",
        "pub fn made() -> Result<(u8, [impl Copy; 1]), ()> { Ok((1, [0u8])) }",
        "macro_rules! shape { () => { u8 } }\npub fn made() -> shape!() { 0u8 }",
        // メソッド・trait のメソッド・trait の impl のメソッド
        "pub struct Row;\nimpl Row {\n    pub fn made(&self) -> impl Sized + '_ { (self, 0u8) }\n}",
        "pub trait Make {\n    fn made(&self) -> impl Sized { 0u8 }\n}",
        "pub trait Make {\n    async fn made(&self) -> u8 { 0u8 }\n}",
        "pub const LEN: u8 = 0u8;\npub trait Make {\n    fn made(&self) -> impl Sized;\n}",
        "pub struct Row;\npub trait Make {\n    fn made(&self) -> u8;\n}\nimpl Make for Row {\n    fn made(&self) -> impl Into<u8> { 0u8 }\n}",
        // 型別名と関連型
        "type Made = impl Sized;\npub fn made() -> Made { 0u8 }",
        "pub struct Row;\nimpl IntoIterator for Row {\n    type Item = u8;\n    type IntoIter = impl Iterator<Item = u8>;\n    fn into_iter(self) -> Self::IntoIter { [0u8].into_iter() }\n}",
        // 入れ子の module
        "pub mod outer {\n    pub mod inner {\n        pub fn made() -> impl Sized { 0u8 }\n    }\n}",
        // マクロの定義と、マクロに渡す項目
        "macro_rules! make {\n    ($name:ident) => {\n        pub fn $name() -> Box<impl Sized> { Box::new(0u8) }\n    };\n}\nmake!(made);",
        "macro_rules! each { ($($item:item)*) => { $($item)* } }\neach! { pub async fn made() -> u8 { 0u8 } }",
        "macro_rules! each { ($($item:item)*) => { $($item)* } }\npub mod inner {\n    each! { pub fn made() -> impl Sized { 0u8 } }\n}",
    ];

    /// 不透明な型の漏れる関数の無い書き方。
    const SETTLED: [&str; 8] = [
        "pub fn made() -> u8 { 0u8 }",
        "pub fn made(value: impl Into<u8>) -> u8 { value.into() + 0u8 }",
        "pub fn made() -> Box<dyn Fn(u8) -> u8> { Box::new(|value| value + 0u8) }",
        // 可視性の修飾の無い関数と固有のメソッドは、外から呼べない
        "fn made() -> impl Sized { 0u8 }\npub fn size() -> usize { std::mem::size_of_val(&made()) }",
        "pub struct Row;\nimpl Row {\n    async fn made(&self) -> u8 { 0u8 }\n}",
        // 関数の本体の中の項目と式
        "pub fn outer() -> u8 {\n    pub fn made() -> impl Sized { 0u8 }\n    let _made = (made(), async { 1 });\n    0u8\n}",
        // impl ブロックを作るマクロ
        "pub struct Row;\nmacro_rules! named {\n    ($($ty:ident)*) => { $(impl $ty { pub fn name(&self) -> u8 { 0u8 } })* };\n}\nnamed!(Row);",
        // コメントと文字列
        "/// `async fn` も `-> impl Sized` も使わない。\npub fn made() -> (&'static str, u8) { (\"async fn f() -> impl Sized\", 0u8) }",
    ];

    fn version(source: &str) -> Version {
        Version::new(
            ParsedOrRead::Read(Arc::new(source.as_bytes().to_vec())),
            true,
        )
    }

    /// Issue #863: 漏れる関数になり得る書き方は、可視性・置き場・入れ子・マクロによらず候補にし、外から呼べない関数や
    /// 引数の `impl Trait`、字面だけの一致は候補にしない。
    #[test]
    fn survey_keeps_every_form_that_may_leak_an_opaque_type() {
        for (sources, candidate) in [(&MAY_LEAK[..], true), (&SETTLED[..], false)] {
            for source in sources {
                let version = version(source);
                assert!(version.file().tree.is_some(), "{source}");
                assert_eq!(version.survey().unwrap().candidate, candidate, "{source}");
                assert_eq!(version.settled(), !candidate, "{source}");
            }
        }
    }

    /// Issue #863: 候補は package ごとに見る。旧新のどちらかにだけある候補、読めないファイル、上限を超えたファイルのある
    /// package は比べ、ほかの package に候補があっても、候補の無い package は比べない。
    #[test]
    fn listing_keeps_packages_with_a_candidate_or_an_unreadable_file() {
        let (plain, opaque) = (SETTLED[0], MAY_LEAK[0]);
        let large = format!("{plain}\n// {}", "x".repeat(MAX_FILE_BYTES));
        let file = |package: &str, name: &str, old: Option<&str>, new: Option<&str>| SourceFile {
            path: format!("{package}/src/{name}.rs"),
            package: package.to_owned(),
            versions: Some(Versions {
                old: old.map(version),
                new: new.map(version),
                unread: false,
            }),
        };
        let mut listing = Listing {
            files: vec![
                file("plain", "lib", Some(plain), Some(plain)),
                file("plain", "added", None, Some(plain)),
                file("both", "lib", Some(plain), Some(plain)),
                file("both", "opaque", Some(opaque), Some(opaque)),
                file("added", "lib", Some(plain), Some(opaque)),
                file("removed", "lib", Some(opaque), None),
                file("broken", "lib", Some(plain), Some("pub fn (")),
                file("large", "lib", Some(plain), Some(&large)),
                SourceFile {
                    versions: Some(Versions {
                        unread: true,
                        ..Versions::default()
                    }),
                    ..file("unread", "lib", None, None)
                },
                SourceFile {
                    versions: None,
                    ..file("tests-only", "lib", None, None)
                },
            ],
            ..Listing::default()
        };
        listing.retain_compared();
        let kept: Vec<&str> = listing
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert_eq!(
            kept,
            [
                "both/src/lib.rs",
                "both/src/opaque.rs",
                "added/src/lib.rs",
                "removed/src/lib.rs",
                "broken/src/lib.rs",
                "large/src/lib.rs",
                "unread/src/lib.rs",
            ]
        );
    }

    /// Issue #863: base の blob の id は、比べる package のファイルを `dir` 相対のパスで引け、作業ツリーの中身が同じ
    /// ファイルだけが一致する。
    #[test]
    fn base_blob_ids_match_only_unchanged_files() {
        let directory = tempfile::tempdir().unwrap();
        let repo = directory.path();
        init_git_repo_for_test(repo);
        let files = [
            ("work/a/src/lib.rs", "pub mod same;\npub mod changed;\n"),
            ("work/a/src/same.rs", "pub fn size() -> u8 { 1 }\n"),
            ("work/a/src/changed.rs", "pub fn size() -> u8 { 1 }\n"),
            ("work/a/README.md", "a\n"),
            ("work/ab/src/lib.rs", "pub fn size() -> u8 { 1 }\n"),
        ];
        git_commit_files(repo, &files, "base");
        let work = repo.join("work");
        std::fs::write(work.join("a/src/changed.rs"), "pub fn size() -> u8 { 2 }\n").unwrap();
        std::fs::write(work.join("a/src/added.rs"), "pub fn size() -> u8 { 1 }\n").unwrap();
        let work = work.to_str().unwrap();
        let listed = |packages: &[&str]| {
            let packages = packages
                .iter()
                .map(|package| (*package).to_owned())
                .collect();
            base_blob_ids(work, "HEAD", &packages)
        };
        let paths = |ids: &HashMap<String, gix::ObjectId>| -> BTreeSet<String> {
            ids.keys().cloned().collect()
        };
        let ids = listed(&["a"]);
        let expected = ["a/src/changed.rs", "a/src/lib.rs", "a/src/same.rs"];
        assert!(paths(&ids).iter().eq(expected));
        assert!(paths(&listed(&["", "a"])).contains("ab/src/lib.rs"));
        for (path, unchanged) in [
            ("a/src/lib.rs", true),
            ("a/src/same.rs", true),
            ("a/src/changed.rs", false),
            ("a/src/added.rs", false),
        ] {
            let read = read_file(work, path, None, ids.get(path), None, None);
            assert!(read.source.is_some(), "{path}");
            assert_eq!(read.unchanged, unchanged, "{path}");
        }
        assert!(base_blob_ids(work, "no-such-revision", &BTreeSet::new()).is_empty());
    }

    /// Issue #863: 候補の無い package を先に外しても、全ての package の宣言と依存を集めて比べた結果と同じ。構文エラーの
    /// ファイルの申告も変わらない。
    #[test]
    fn settled_packages_report_the_same_as_a_full_comparison() {
        let directory = tempfile::tempdir().unwrap();
        let repo = directory.path();
        init_git_repo_for_test(repo);
        let mut files: Vec<(String, String)> = Vec::new();
        for (index, source) in MAY_LEAK.iter().chain(&SETTLED).enumerate() {
            files.push((format!("c{index}/src/lib.rs"), (*source).to_owned()));
        }
        let broken = "pub mod broken;\npub fn made() -> u8 { 0u8 }";
        files.push(("broken/src/lib.rs".to_owned(), broken.to_owned()));
        files.push(("broken/src/broken.rs".to_owned(), "pub fn (".to_owned()));
        let manifests: Vec<(String, String)> = files
            .iter()
            .filter_map(|(path, _)| {
                let package = path.strip_suffix("/src/lib.rs")?;
                let manifest = format!(
                    "[package]\nname = \"{package}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"
                );
                Some((format!("{package}/Cargo.toml"), manifest))
            })
            .collect();
        let mut committed: Vec<(&str, &str)> = files
            .iter()
            .chain(&manifests)
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect();
        committed.push((
            "Cargo.toml",
            "[workspace]\nmembers = [\"*\"]\nresolver = \"3\"\n",
        ));
        git_commit_files(repo, &committed, "base");
        for (path, source) in &files {
            let changed = source.replace("0u8", "std::rc::Rc::new(0u8)");
            std::fs::write(repo.join(path), changed).unwrap();
        }
        let skipped = detect_api_changes_from_worktree(repo);
        COMPARE_ALL.set(true);
        let full = detect_api_changes_from_worktree(repo);
        COMPARE_ALL.set(false);
        assert_eq!(format!("{skipped:?}"), format!("{full:?}"));
        // 比べた package の変化と申告が出ている (両方とも何も調べていない、ではない)
        let reported: BTreeSet<&str> = full
            .modified
            .iter()
            .filter(|change| change.name.ends_with("made"))
            .filter_map(|change| change.file.split_once('/').map(|(package, _)| package))
            .collect();
        for index in [0, 4, 5, 6, 7, 9, 10, 11, 16] {
            let package = format!("c{index}");
            assert!(reported.contains(package.as_str()), "{}", MAY_LEAK[index]);
        }
        for (index, source) in SETTLED.iter().enumerate() {
            let package = format!("c{}", MAY_LEAK.len() + index);
            assert!(!reported.contains(package.as_str()), "{source}");
        }
        let truncated: Vec<_> = full
            .parse_truncations
            .iter()
            .filter(|truncation| {
                truncation.reason
                    == crate::models::truncation::TruncationReason::RustDependentsIncomplete
            })
            .filter_map(|truncation| truncation.path.as_deref())
            .collect();
        assert_eq!(truncated, ["broken/src/broken.rs"; 2]);
    }
}
