//! 参照検索・dead-code 判定の走査対象ファイル収集。
//!
//! `.gitignore` 尊重 + ディレクトリ名 / ネガティブ glob による除外 + 生成物
//! (minified / `@generated` マーカー / IDE ヘルパー) の除外を担う。

use anyhow::Result;
use std::path::{Path, PathBuf};

use crate::engine::angular_template_refs::AngularBatchContext;
use crate::engine::gitattributes::AttributeLookupError;
use crate::language::LangId;
use crate::models::skip::SkippedFiles;

const SKIPPED_PATHS_CAP: usize = 50;

/// 解析できないソースの申告で、1 拡張子あたりに載せる代表パスの上限。
const UNANALYZABLE_EXAMPLES_PER_EXT: usize = 3;

/// astro-sight が解析できない「ソースコードの拡張子」。
///
/// `CandidateDecision::Ignore` に落ちるファイルには画像・アーカイブ・データも含まれるため、
/// 全件を申告するとノイズになる。**プログラム/テンプレート言語だと確実に言える拡張子だけ**を
/// 列挙し、それ以外は従来どおり黙って無視する (取りこぼしても現状維持なので退行しない)。
///
/// 申告の目的は dead-code の偽陽性を可視化すること — 例えば `.vue` の `<script>` から
/// 使われている TS の関数は、`.vue` を読めない限り「参照ゼロ」に見えて dead と報告される。
/// 「参照が無い」と「観測できなかった」を利用者が区別できるようにする。
#[rustfmt::skip]
const UNANALYZABLE_SOURCE_EXTENSIONS: &[&str] = &[
    // JS/TS を埋め込むコンポーネント形式 (MDX は Markdown に ESM の import と JSX を埋め込む)
    "astro", "mdx", "svelte", "vue",
    // サーバサイドテンプレート (ホスト言語の識別子を参照する)
    "cshtml", "ejs", "erb", "haml", "hbs", "jsp", "jspx", "liquid", "mustache", "pug",
    "razor", "slim", "twig", "vbhtml",
    // 未対応のプログラミング言語
    "applescript", "clj", "cljc", "cljs", "cr", "dart", "erl", "ex", "exs", "fs", "fsi", "fsx",
    "gradle", "groovy", "hrl", "hs", "jl", "lhs", "lua", "m", "ml", "mli", "mm", "nim", "pas", "pl", "pm",
    "pp", "ps1", "psm1", "scala", "sol", "tcl", "vb", "vbs",
];

/// 拡張子が「解析できないソース」に該当するか (ASCII 小文字化して比較)。
pub(crate) fn is_unanalyzable_source_ext(ext: &str) -> bool {
    let lower = ext.to_ascii_lowercase();
    UNANALYZABLE_SOURCE_EXTENSIONS.contains(&lower.as_str())
}

/// Generated-file handling for a directory scan.
#[derive(Debug, Clone, Copy, Default)]
pub struct FileScanOptions {
    /// Include files that would otherwise be identified as generated.
    pub include_generated: bool,
}

impl FileScanOptions {
    /// dead-code の参照集計 (件数・member liveness・解析できないソースの申告) の走査条件。
    ///
    /// 生成物は dead 候補からは外すが、参照の集計には `--include-generated` と無関係に必ず
    /// 含める。生成コードは実行時に手書きコードを呼ぶ本物のソースで (gRPC の生成ハンドラ →
    /// サーバ実装、DI の生成コード → コンストラクタなど)、その参照を捨てると生きている
    /// シンボルを dead と報告する (最悪方向の誤り)。
    pub const DEAD_CODE_REFERENCES: Self = Self {
        include_generated: true,
    };

    /// impact (context / impact / review) の呼び出し元の検索の走査条件。
    ///
    /// dead-code の参照集計と同じく、生成物も `--include-generated` と無関係に必ず含める。
    /// 生成コードは手書きコードの宣言や関数を実行時に使い (tree-sitter の `parser.c` →
    /// 外部スキャナの関数)、その型を変えると生成コードが壊れる。生成物という理由だけで
    /// 呼び出し元から外すと、この影響を黙って見落とす。
    pub const IMPACT_CALLERS: Self = Self {
        include_generated: true,
    };
}

/// Files selected for parsing plus generated files intentionally omitted.
#[derive(Debug, Default)]
pub struct FileCollection {
    pub files: Vec<std::path::PathBuf>,
    skipped_generated: Vec<std::path::PathBuf>,
    /// ソースコードだが解析バックエンドが無く走査対象から外れたファイル。
    unanalyzable_sources: Vec<std::path::PathBuf>,
    /// 対応言語でもソースの拡張子でもなく、黙って外したファイル (画像・文書・データ等)。
    ignored: IgnoredFiles,
    /// 拡張子が無く、先頭を読めずに言語を判定できなかったファイルの数。
    /// 対応言語のスクリプトかもしれないので「対応言語のファイルが無い」根拠にしない。
    pub(crate) unreadable_candidates: usize,
    /// `.gitattributes` の属性を解決できず、生成物として外さずに残したファイルと原因。
    generated_undetermined: Vec<(std::path::PathBuf, AttributeLookupError)>,
}

/// 黙って外したファイルの集計。全パスは持たず、件数・拡張子別の件数・辞書順で先頭の
/// 代表パスだけを持つ (出力量とメモリを入力件数から独立させる)。
#[derive(Debug, Default)]
struct IgnoredFiles {
    count: usize,
    by_ext: std::collections::BTreeMap<String, usize>,
    /// 昇順ソート済み、最大 [`UNSUPPORTED_SCOPE_EXAMPLES`] 件。
    examples: Vec<std::path::PathBuf>,
}

impl IgnoredFiles {
    fn record(&mut self, path: std::path::PathBuf) {
        self.count += 1;
        *self.by_ext.entry(extension_key(&path)).or_default() += 1;
        let at = self.examples.partition_point(|p| p < &path);
        if at < UNSUPPORTED_SCOPE_EXAMPLES {
            self.examples.insert(at, path);
            self.examples.truncate(UNSUPPORTED_SCOPE_EXAMPLES);
        }
    }
}

/// 「対応言語のファイルが 1 件も無い」ときのエラーに載せる代表パスの上限。
const UNSUPPORTED_SCOPE_EXAMPLES: usize = 3;
/// 同じく、件数を載せる拡張子の種類数の上限 (件数降順 → 拡張子昇順)。
const UNSUPPORTED_SCOPE_EXT_CAP: usize = 10;

/// 集計用の拡張子キー (ASCII 小文字化。拡張子が無ければ空文字)。
fn extension_key(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// 検索範囲にファイルはあるが、どれも参照を検索できる言語でなかったときの内訳。
///
/// 「参照が無い」と「検索できなかった」を利用者が区別できるよう、利用者向けの `refs` は
/// これをエラー (`UNSUPPORTED_LANGUAGE`) にする。内容は決定論的 (拡張子は件数降順 →
/// 拡張子昇順、代表パスは辞書順)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsupportedScope {
    /// 検索範囲に入ったファイルの総数。
    pub matched: usize,
    /// `(拡張子, 件数)`。拡張子の無いファイルは空文字。最大 [`UNSUPPORTED_SCOPE_EXT_CAP`] 種。
    pub extensions: Vec<(String, usize)>,
    /// 上限で載せなかった拡張子の種類数。
    pub omitted_extensions: usize,
    /// `dir` 相対の代表パス (`/` 区切り、辞書順、最大 [`UNSUPPORTED_SCOPE_EXAMPLES`] 件)。
    pub examples: Vec<String>,
}

impl UnsupportedScope {
    /// エラーメッセージ。言語が未対応のソースだと断定しない (画像や文書も含むため)。
    pub fn message(&self) -> String {
        let mut exts: Vec<String> = self
            .extensions
            .iter()
            .map(|(ext, count)| {
                if ext.is_empty() {
                    format!("no extension: {count}")
                } else {
                    format!(".{ext}: {count}")
                }
            })
            .collect();
        if self.omitted_extensions > 0 {
            exts.push(format!("{} more extension(s)", self.omitted_extensions));
        }
        format!(
            "No file in a language astro-sight can parse is in the search scope: \
             {} file(s) matched ({}; e.g. {}), so references cannot be searched",
            self.matched,
            exts.join(", "),
            self.examples.join(", ")
        )
    }
}

impl FileCollection {
    /// Build bounded, deterministic metadata for machine-readable command output.
    pub fn skipped(&self, dir: &Path) -> Option<SkippedFiles> {
        skipped_files_from_relative(self.skipped_generated_relative(dir))
    }

    /// 生成物として走査から外したファイルの `dir` 相対パス (`/` 区切り、未ソート)。
    pub fn skipped_generated_relative(&self, dir: &Path) -> Vec<String> {
        self.skipped_generated
            .iter()
            .map(|path| {
                crate::git_support::normalize_workspace_separators(
                    &path.strip_prefix(dir).unwrap_or(path).to_string_lossy(),
                )
            })
            .collect()
    }

    /// 解析できないソースとして走査から外したファイル (全件)。
    pub fn unanalyzable_source_paths(&self) -> &[std::path::PathBuf] {
        &self.unanalyzable_sources
    }

    /// `.gitattributes` の属性を解決できず、生成物として外さずに走査したファイルの申告。
    pub fn generated_undetermined_truncations(
        &self,
        dir: &Path,
    ) -> Vec<crate::models::truncation::TruncationInfo> {
        generated_undetermined_truncations(dir, &self.generated_undetermined)
    }

    /// 解析できなかったソースを拡張子単位に畳んで打ち切り申告にする。
    ///
    /// 出力は決定論的: 件数降順 → 拡張子昇順で全順序を付けてから上限を掛け、
    /// 代表パスも昇順ソート後に切り詰める (同値キーだけで比較して実行ごとに
    /// 違う部分集合が落ちるのを避ける)。
    pub fn unanalyzable_truncations(
        &self,
        dir: &Path,
    ) -> Vec<crate::models::truncation::TruncationInfo> {
        self.filtered_unanalyzable_truncations(dir, |_| true)
    }

    /// 検索名を含み得るファイルに絞った申告。読み取り不能なファイルは呼び出し側で残す。
    pub(crate) fn filtered_unanalyzable_truncations(
        &self,
        dir: &Path,
        include: impl Fn(&Path) -> bool,
    ) -> Vec<crate::models::truncation::TruncationInfo> {
        use crate::models::truncation::TruncationInfo;
        use std::collections::BTreeMap;

        if self.unanalyzable_sources.is_empty() {
            return Vec::new();
        }
        let mut by_ext: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for path in &self.unanalyzable_sources {
            if !include(path) {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let rel = crate::git_support::normalize_workspace_separators(
                &path.strip_prefix(dir).unwrap_or(path).to_string_lossy(),
            );
            by_ext.entry(ext).or_default().push(rel);
        }
        let mut entries: Vec<(String, Vec<String>)> = by_ext.into_iter().collect();
        // 件数降順 → 拡張子昇順。BTreeMap 由来なので同数のときの順序も決定論的。
        entries.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        // 種類数は既知の拡張子表で有限なので切り捨てない。代表パスだけを上限付きにする。
        entries
            .into_iter()
            .map(|(ext, mut paths)| {
                let count = paths.len();
                paths.sort();
                paths.truncate(UNANALYZABLE_EXAMPLES_PER_EXT);
                TruncationInfo::unanalyzable_source(&ext, count, &paths)
            })
            .collect()
    }

    /// 検索範囲にファイルはあるのに、参照を検索できる入力が 1 件も無いか。
    ///
    /// 対応言語のファイル・生成物として外したファイル・先頭を読めず言語を判定できなかった
    /// ファイルのどれかがあれば `None` (生成物は `skipped` で申告済み、読めなかったファイルは
    /// 未対応と言えない)。ファイルが 1 件も無い (glob が何にも当たらない) 場合も `None`。
    /// Angular テンプレートのような別経路の入力は呼び出し側が確かめる。
    pub fn unsupported_only(&self, dir: &Path) -> Option<UnsupportedScope> {
        if !self.files.is_empty()
            || !self.skipped_generated.is_empty()
            || self.unreadable_candidates > 0
        {
            return None;
        }
        let matched = self.unanalyzable_sources.len() + self.ignored.count;
        if matched == 0 {
            return None;
        }

        let mut by_ext = self.ignored.by_ext.clone();
        for path in &self.unanalyzable_sources {
            *by_ext.entry(extension_key(path)).or_default() += 1;
        }
        let mut extensions: Vec<(String, usize)> = by_ext.into_iter().collect();
        extensions.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let omitted_extensions = extensions.len().saturating_sub(UNSUPPORTED_SCOPE_EXT_CAP);
        extensions.truncate(UNSUPPORTED_SCOPE_EXT_CAP);

        // 両方の集合の先頭 N 件の和集合から先頭 N 件を取れば、全体の先頭 N 件になる。
        let mut examples: Vec<&std::path::PathBuf> = self
            .unanalyzable_sources
            .iter()
            .chain(&self.ignored.examples)
            .collect();
        examples.sort();
        examples.truncate(UNSUPPORTED_SCOPE_EXAMPLES);
        let examples = examples
            .into_iter()
            .map(|path| {
                crate::git_support::normalize_workspace_separators(
                    &path.strip_prefix(dir).unwrap_or(path).to_string_lossy(),
                )
            })
            .collect();

        Some(UnsupportedScope {
            matched,
            extensions,
            omitted_extensions,
            examples,
        })
    }
}

/// 生成物として外したファイルの `dir` 相対パスから、出力用の申告を組み立てる (空なら `None`)。
///
/// 件数は重複を除いた全件、`paths` は昇順ソート後の先頭 [`SKIPPED_PATHS_CAP`] 件
/// (出力量をリポジトリの生成物の数に比例させず、出力を決定論に保つ)。
pub fn skipped_files_from_relative(mut paths: Vec<String>) -> Option<SkippedFiles> {
    if paths.is_empty() {
        return None;
    }
    paths.sort();
    paths.dedup();
    let generated = paths.len();
    paths.truncate(SKIPPED_PATHS_CAP);
    Some(SkippedFiles {
        generated,
        truncated: generated > paths.len(),
        paths,
        paths_limited_by: None,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CandidateDecision {
    Keep,
    /// 生成物か判定できず (属性を解決できない) 残した。
    KeepUndetermined(AttributeLookupError),
    SkipGenerated,
    /// ソースコードだが解析できない (申告対象)。
    UnanalyzableSource,
    /// 拡張子が無く、先頭を読めなかったため言語を判定できない。
    Unreadable,
    Ignore,
}

/// ignore クレートでファイルを収集する（.gitignore 対応）。
pub fn collect_files(dir: &Path, glob_pattern: Option<&str>) -> Result<Vec<std::path::PathBuf>> {
    Ok(collect_files_scan(dir, glob_pattern, FileScanOptions::default())?.files)
}

/// Collect parseable files and report generated files omitted from the scan.
pub fn collect_files_scan(
    dir: &Path,
    glob_pattern: Option<&str>,
    options: FileScanOptions,
) -> Result<FileCollection> {
    collect_files_scan_with_excludes(dir, glob_pattern, &[], &[], options)
}

/// 通常の refs とテンプレート所有者の両方に使える可視ファイルを集める。
/// glob の明示マッチは ignore や hidden より強い。候補を絞るときは、ルート相対の
/// 単一パスが override なしでも実際に見つかった場合に限り、その結果を共有する。
pub(super) fn collect_reference_inputs(
    dir: &Path,
    glob: Option<&str>,
    options: FileScanOptions,
) -> Result<(FileCollection, Option<AngularBatchContext>)> {
    if glob.is_none_or(is_literal_relative_path)
        && let Some(root) = shared_walk_root(dir)
    {
        let target = glob.map(|pattern| dir.join(pattern));
        let mut candidates = Vec::new();
        let mut sources = Vec::new();
        walk_candidates(dir, None, &[], &[], |path| {
            if path.extension().is_some_and(|ext| ext == "ts")
                && let Ok(relative) = path.strip_prefix(dir)
            {
                sources.push(root.join(relative));
            }
            if target.as_ref().is_none_or(|file| file == &path) {
                candidates.push(path);
            }
        })?;
        if target.is_none() || !candidates.is_empty() {
            let angular = AngularBatchContext::prepare_visible(&root, glob, sources);
            return Ok((classify_candidates(dir, glob, options, candidates), angular));
        }
    }
    let files = collect_files_scan(dir, glob, options)?;
    Ok((files, AngularBatchContext::prepare(dir, glob)))
}

fn is_literal_relative_path(pattern: &str) -> bool {
    // 区切りなしの "a.ts" は任意の深さに一致する。
    pattern.contains('/')
        && pattern.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        })
}

/// リンクを経由すると親の ignore 規則が異なり得る。実パスと同じ木のときだけ共有する。
fn shared_walk_root(dir: &Path) -> Option<PathBuf> {
    let root = dir.canonicalize().ok()?;
    let absolute = std::path::absolute(dir).ok()?;
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let mut actual = root.components();
        let mut requested = absolute.components();
        if let (Some(Component::Prefix(a)), Some(Component::Prefix(b))) =
            (actual.next(), requested.next())
            && let (Prefix::VerbatimDisk(x), Prefix::Disk(y)) = (a.kind(), b.kind())
            && x == y
            && actual.eq(requested)
        {
            return Some(root);
        }
    }
    (root == absolute).then_some(root)
}

/// ignore クレートでファイルを収集し、ディレクトリ名またはネガティブ glob で除外する。
///
/// - `excluded_dir_names`: 完全一致するパスセグメント (例: `vendor`, `node_modules`) を
///   含むファイルを除外。軽量な判定用。
/// - `excluded_globs`: `database/migrations/**` のような glob パターン (ワークスペース相対)。
///   内部で `!<pattern>` として `ignore::overrides` に追加し、パッケージパス内の特定サブ
///   ディレクトリだけをピンポイント除外する。
///
/// 両方が空であれば `collect_files_scan(dir, glob, options)` と同じ挙動。`.gitignore` は常に尊重する。
pub fn collect_files_scan_with_excludes(
    dir: &Path,
    glob_pattern: Option<&str>,
    excluded_dir_names: &[&str],
    excluded_globs: &[&str],
    options: FileScanOptions,
) -> Result<FileCollection> {
    let mut candidates = Vec::new();
    walk_candidates(
        dir,
        glob_pattern,
        excluded_dir_names,
        excluded_globs,
        |path| candidates.push(path),
    )?;
    Ok(classify_candidates(dir, glob_pattern, options, candidates))
}

fn walk_candidates(
    dir: &Path,
    glob_pattern: Option<&str>,
    excluded_dir_names: &[&str],
    excluded_globs: &[&str],
    mut visit: impl FnMut(PathBuf),
) -> Result<()> {
    use ignore::WalkBuilder;

    let mut builder = WalkBuilder::new(dir);
    builder.hidden(true).git_ignore(true).git_global(true);

    if let Some(overrides) = scan_overrides(dir, glob_pattern, excluded_globs)? {
        builder.overrides(overrides);
    }

    // walk 自体は逐次で候補パスだけを集め、ファイル内容を読む判定 (generated マーカー /
    // shebang) は per-file 並列ステージへ後送する。旧実装は walk ループ内で全候補を
    // 逐次 open + 先頭 4KB read しており、大規模リポでは open の直列待ちが
    // ボトルネックだった (profiler で __open が上位)。
    for entry in builder.build() {
        let entry = entry?;
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let path = entry.into_path();
        if !excluded_dir_names.is_empty() {
            // root (`dir`) からの相対パスでセグメント判定する。`dir` が
            // `/private/tmp/test/myrepo` のように親パスに除外セグメント名
            // (例: `test`) を含むと、リポ内全ファイルが誤除外される false negative を防ぐ。
            let rel = path.strip_prefix(dir).unwrap_or(&path);
            if path_has_excluded_segment(rel, excluded_dir_names) {
                continue;
            }
        }
        visit(path);
    }
    Ok(())
}

fn classify_candidates(
    dir: &Path,
    glob_pattern: Option<&str>,
    options: FileScanOptions,
    candidates: Vec<PathBuf>,
) -> FileCollection {
    // 生成物の判定 (属性 → 名前 → ヘッダー) と言語の判定をファイルごとに並列に行う。属性の
    // 照会は `map_init` で作り、その状態は解決器のプールで使い回す (作り直しても属性ファイルを
    // 読み直さない)。生成物の除外を解除した走査では属性を解決しない。par_iter + collect は
    // 入力順を保つため、出力順は逐次実装と一致する。
    use rayon::prelude::*;
    let exclude_generated = !options.include_generated
        && !is_generated_exclusion_disabled()
        && !glob_names_explicit_file(glob_pattern);
    let resolver =
        exclude_generated.then(|| crate::engine::gitattributes::AttributeResolver::open(dir));
    let decisions: Vec<(std::path::PathBuf, CandidateDecision)> = candidates
        .into_par_iter()
        .map_init(
            || resolver.as_ref().map(|resolver| resolver.lookup()),
            |lookup, path| {
                let decision = classify_candidate(&path, lookup.as_mut());
                (path, decision)
            },
        )
        .collect();

    let mut files = Vec::new();
    let mut skipped_generated = Vec::new();
    let mut unanalyzable_sources = Vec::new();
    let mut ignored = IgnoredFiles::default();
    let mut unreadable_candidates = 0;
    let mut generated_undetermined = Vec::new();
    for (path, decision) in decisions {
        match decision {
            CandidateDecision::Keep => files.push(path),
            CandidateDecision::KeepUndetermined(error) => {
                generated_undetermined.push((path.clone(), error));
                files.push(path);
            }
            CandidateDecision::SkipGenerated => skipped_generated.push(path),
            CandidateDecision::UnanalyzableSource => unanalyzable_sources.push(path),
            CandidateDecision::Unreadable => unreadable_candidates += 1,
            CandidateDecision::Ignore => ignored.record(path),
        }
    }

    FileCollection {
        files,
        skipped_generated,
        unanalyzable_sources,
        ignored,
        unreadable_candidates,
        generated_undetermined,
    }
}

/// 生成物か判定できずに残したファイルを、原因ごとに 1 件の申告にまとめる (原因の範囲と
/// 説明の順。代表パスは辞書順で [`UNANALYZABLE_EXAMPLES_PER_EXT`] 件まで)。
pub(crate) fn generated_undetermined_truncations(
    dir: &Path,
    undetermined: &[(std::path::PathBuf, AttributeLookupError)],
) -> Vec<crate::models::truncation::TruncationInfo> {
    use std::collections::BTreeMap;

    let mut by_cause: BTreeMap<&AttributeLookupError, Vec<String>> = BTreeMap::new();
    for (path, error) in undetermined {
        by_cause.entry(error).or_default().push(
            crate::git_support::normalize_workspace_separators(
                &path.strip_prefix(dir).unwrap_or(path).to_string_lossy(),
            ),
        );
    }
    by_cause
        .into_iter()
        .map(|(error, mut paths)| {
            let count = paths.len();
            paths.sort();
            paths.truncate(UNANALYZABLE_EXAMPLES_PER_EXT);
            crate::models::truncation::TruncationInfo::generated_detection_unavailable(
                error, count, &paths,
            )
        })
        .collect()
}

/// 収集候補 1 ファイルを最終集合に残すかの判定。
///
/// - 生成物 (`.gitattributes` の `linguist-generated` → IDE 補助・minified の名前 → 先頭の
///   ヘッダーの宣言の順。[`crate::engine::generated::judge`]) はノイズ源になるため除外する。
///   `generated` が `None` (除外を解除した走査) なら判定しない。属性を解決できなければ
///   除外せずに残し、申告する
/// - パース可能なファイルのみ対象。拡張子なしの実行スクリプト (例: `bin/install`) は
///   shebang から言語推定する (CLI ツール / ビルドスクリプトで shebang 命名は一般的)。
/// - 拡張子なしファイルは先頭 4KB を 1 回だけ読み、generated マーカー判定と shebang
///   判定を同じバッファで行う (旧実装は 2 回 open していた)。
/// - 解析できないソース (`.vue` など) はヘッダーを読まず、属性と名前だけで判定する。走査
///   しないファイル (画像・minified の CSS など) は、名前か先頭の宣言で生成物と分かるときだけ
///   属性を確かめて生成物として申告する (それ以外は属性を引かずに黙って外す)
fn classify_candidate(
    path: &Path,
    generated: Option<&mut crate::engine::gitattributes::AttributeLookup<'_>>,
) -> CandidateDecision {
    use crate::engine::generated::{GeneratedVerdict, is_generated_by_name, judge};

    enum Kind {
        Parseable,
        Unanalyzable,
        Extensionless { head: Vec<u8>, shebang: bool },
        Other,
    }
    let kind = if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if LangId::from_extension(ext).is_ok() {
            Kind::Parseable
        } else if is_unanalyzable_source_ext(ext) {
            Kind::Unanalyzable
        } else {
            Kind::Other
        }
    } else {
        let Some(head) = read_head_4k(path) else {
            return CandidateDecision::Unreadable;
        };
        let shebang = detect_lang_from_shebang_head(&head).is_some();
        Kind::Extensionless { head, shebang }
    };
    let kept = match &kind {
        Kind::Parseable | Kind::Extensionless { shebang: true, .. } => CandidateDecision::Keep,
        Kind::Unanalyzable => CandidateDecision::UnanalyzableSource,
        Kind::Extensionless { shebang: false, .. } | Kind::Other => CandidateDecision::Ignore,
    };
    let Some(lookup) = generated else {
        return kept;
    };
    let header = || match &kind {
        Kind::Parseable => has_generated_marker(path),
        Kind::Extensionless { head, .. } => head_has_generated_marker(head),
        Kind::Unanalyzable | Kind::Other => false,
    };
    if matches!(kept, CandidateDecision::Ignore) && !is_generated_by_name(path) && !header() {
        return kept;
    }
    match judge(lookup.linguist_generated(path), path, header) {
        GeneratedVerdict::Generated(_) => CandidateDecision::SkipGenerated,
        GeneratedVerdict::NotGenerated => kept,
        GeneratedVerdict::Undetermined(error) => match kept {
            CandidateDecision::Keep => CandidateDecision::KeepUndetermined(error),
            // 走査しないファイルは、残しても参照を数えないので申告しない。
            other => other,
        },
    }
}

/// `ASTRO_SIGHT_NO_GENERATED_EXCLUSION=1` のときだけ generated ファイル除外を抑止する。
fn is_generated_exclusion_disabled() -> bool {
    std::env::var("ASTRO_SIGHT_NO_GENERATED_EXCLUSION")
        .ok()
        .filter(|v| !v.is_empty() && v != "0")
        .is_some()
}

/// A glob explicitly names files when its final path segment has no glob meta.
/// `**/parser.c` is explicit; `**/*.c` remains a directory-wide filtered scan.
fn glob_names_explicit_file(glob_pattern: Option<&str>) -> bool {
    let Some(pattern) = glob_pattern else {
        return false;
    };
    let basename = pattern.rsplit('/').next().unwrap_or(pattern);
    !basename.is_empty()
        && !basename
            .chars()
            .any(|ch| matches!(ch, '*' | '?' | '[' | ']' | '{' | '}'))
}

/// IDE 補助 / minified / `@generated` マーカー付きのファイル単位 generated 判定。
///
/// **vendor/node_modules 等のディレクトリ単位の除外はこの関数では行わない**。
/// それらは dead-code の `--include-vendor` のような opt-in がある呼び出し側で
/// `excluded_dir_names` 経由で個別に制御される。
///
/// 以下のいずれかに該当する場合 true を返す:
/// - ファイル名が Laravel IDE Helper 系 (`_ide_helper.php`, `_ide_helper_*.php`, `_lighthouse_ide_helper.php`)
/// - ファイル名が minified / bundled (`*.min.js`, `*.min.css`, `*.bundle.js`)
/// - ファイル先頭 4KB に `@generated`, `DO NOT EDIT`, `Code generated by`,
///   `This file is auto-generated`, `automatically generated` のいずれかを含む
///
/// 本体経路は `keep_candidate` が名前判定と内容判定を分けて呼ぶため、この合成形は
/// 判定仕様を固定するテスト専用ヘルパーとして残す。
#[cfg(test)]
pub(crate) fn is_generated_file(path: &Path) -> bool {
    crate::engine::generated::is_generated_by_name(path) || has_generated_marker(path)
}

/// ファイル先頭最大 4KB を読む。読めない場合は None (パーミッション欠落等)。
fn read_head_4k(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = [0u8; 4096];
    let n = file.read(&mut buf).ok()?;
    Some(buf[..n].to_vec())
}

/// ファイル先頭 4KB に generated マーカーが含まれるかを判定する。
///
/// I/O コスト軽減のため最大 4KB のみ読む。読めない場合は false を返す
/// (パーミッション欠落等で誤って除外しない)。
fn has_generated_marker(path: &Path) -> bool {
    read_head_4k(path).is_some_and(|head| head_has_generated_marker(&head))
}

/// 読み込み済み先頭バッファに対する generated マーカー判定。マーカー文字列は UTF-8
/// 妥当性を問わずバイト列としてマッチさせる (memchr::memmem)。
fn head_has_generated_marker(head: &[u8]) -> bool {
    crate::engine::generated::head_declares_generated(head)
}

/// 収集済みファイルの言語を、parse と同じ規則 (拡張子、拡張子が無ければ shebang) で判定する。
///
/// `collect_files` は拡張子なしの実行スクリプト (`bin/console` の `#!/usr/bin/env php` 等) も
/// shebang で走査対象に残す。走査集合を言語で絞り込む側が拡張子だけで判定すると、参照件数の
/// 経路とは別の集合を見ることになり、スクリプトからしか使われないシンボルを取りこぼす。
/// 内容を parse しないので `.h` の C/C++ 切り替え (`parser::detect_lang`) は行わない。
pub(crate) fn detect_source_lang(path: &Path) -> Option<LangId> {
    if let Ok(lang) = LangId::from_path(camino::Utf8Path::new(path.to_str()?)) {
        return Some(lang);
    }
    if path.extension().is_some() {
        return None;
    }
    detect_lang_from_shebang_head(&read_head_4k(path)?)
}

/// 読み込み済み先頭バッファの shebang 行から言語を判定する。
///
/// 最初の 2 byte が `#!` でなければ即時 None。実行ビット等は判定せず、
/// shebang の有無だけで言語推定可能かを決める。
fn detect_lang_from_shebang_head(head: &[u8]) -> Option<LangId> {
    // 解析側 (`parser::detect_lang` / `LangId::detect`) と同じ判定を使う。食い違うと、
    // 走査対象に選んだファイルを解析で読めず、そこからの参照が黙って消える。
    LangId::from_shebang_source(head)
}

/// 指定範囲の glob と明示除外を、探索時と同じ優先順で組み立てる。
pub(crate) fn scan_overrides(
    dir: &Path,
    pattern: Option<&str>,
    excluded: &[&str],
) -> Result<Option<ignore::overrides::Override>> {
    if pattern.is_none() && excluded.is_empty() {
        return Ok(None);
    }
    let mut builder = ignore::overrides::OverrideBuilder::new(dir);
    builder.add(pattern.unwrap_or("**/*"))?;
    for glob in excluded {
        if glob.starts_with('!') {
            builder.add(glob)?;
        } else {
            builder.add(&format!("!{glob}"))?;
        }
    }
    Ok(Some(builder.build()?))
}

/// パスのいずれかの中間ディレクトリ名が除外対象と完全一致するかを判定する。
pub(crate) fn path_has_excluded_segment(path: &Path, excluded: &[&str]) -> bool {
    path.components().any(|c| match c.as_os_str().to_str() {
        Some(name) => excluded.contains(&name),
        None => false,
    })
}

/// workspace walk の結果 `files` に、diff 由来などの明示ファイルを canonical path で
/// 合流させる (workspace 外・解決不能・重複は除外)。hidden ディレクトリ配下でも候補に
/// なったファイル自身の参照を取りこぼさないための共通ヘルパー
/// (count 経路と member liveness 経路で走査集合を一致させる)。
pub fn merge_extra_files(
    files: &mut Vec<std::path::PathBuf>,
    canonical_dir: &Path,
    extra_files: &[std::path::PathBuf],
) {
    if extra_files.is_empty() {
        return;
    }
    let mut seen: std::collections::HashSet<std::path::PathBuf> = files.iter().cloned().collect();
    for extra in extra_files {
        let candidate = if extra.is_absolute() {
            extra.clone()
        } else {
            canonical_dir.join(extra)
        };
        let Ok(canonical) = std::fs::canonicalize(candidate) else {
            continue;
        };
        if canonical.starts_with(canonical_dir) && seen.insert(canonical.clone()) {
            files.push(canonical);
        }
    }
}
