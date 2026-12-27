//! クロスファイル参照検索。
//!
//! 公開 API (`find_references` / `find_references_batch` /
//! `count_non_definition_refs_split_with_extra_files` 等) と、各ファイルを走査する
//! ドライバをここに置く。外部からの参照パス `crate::engine::refs::X` は、
//! 分割前と同じものが引けるよう本モジュールで再エクスポートする。

mod batch;
mod bucket;
mod definition;
mod files;
mod lexer_path;
mod line_index;
mod occurrence;
mod role;
mod walker;

#[cfg(test)]
mod tests;

use anyhow::Result;
use rayon::prelude::*;
use std::path::Path;

use crate::engine::parse_budget::{BudgetScheduler, JobOutcome, ParseBudget};
use crate::engine::parser;
use crate::language::{LangId, identifier_prefilter_pattern, normalize_identifier};
use crate::models::reference::SymbolReference;
use crate::models::skip::SkippedFiles;
use crate::models::truncation::TruncationInfo;
use batch::BatchBuckets;
pub(crate) use bucket::RefBucket;

pub(crate) use definition::is_identifier_kind;
pub(crate) use definition::rust::{
    is_rust_shadowable_value_identifier, is_rust_shadowable_value_identifier_under,
    is_rust_struct_field_non_callable,
};
pub(crate) use definition::rust_format::{
    decode_escapes as decode_rust_string_escapes, is_capture_format_macro,
};
pub use files::{
    FileCollection, FileScanOptions, UnsupportedScope, collect_files, collect_files_scan,
    collect_files_scan_with_excludes, merge_extra_files, skipped_files_from_relative,
};
pub(crate) use files::{
    detect_source_lang, generated_undetermined_truncations, is_unanalyzable_source_ext,
    path_has_excluded_segment, scan_overrides,
};
pub(crate) use line_index::{LineIndex, TrimmedLine, absolute_position, byte_offset_to_row_col};
pub(crate) use role::RefUsageRole;
pub(crate) use walker::{RefVisitEvent, RefVisitor};

use definition::definition_node_kinds;
use lexer_path::{count_refs_in_file_via_lexer, find_refs_batch_via_lexer, find_refs_via_lexer};
use walker::{
    IndexedMatcher, NamespaceReferenceSink, OccurrenceReferenceSink, PositionSink, SingleMatcher,
    VisitorAdapter, build_name_index, run_ref_walk,
};

/// `find_references` / `find_references_batch` 用の最大並列ワーカー数。
///
/// 既定は available_parallelism (取得不能時 4)。低メモリ環境向けに
/// `ASTRO_SIGHT_BATCH_WORKERS` で上書き可能。大きい入力には別途解析予算を適用する。
fn bounded_worker_count() -> usize {
    std::env::var("ASTRO_SIGHT_BATCH_WORKERS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
        })
}

/// `find_references` / `find_references_batch` 共通の rayon プールを構築する。
/// ワーカー数は物理コア数と `bounded_worker_count()` の小さい方。
/// dead-code の候補抽出も、全ファイルを parse する点が同じなのでこのプールで回す。
pub(crate) fn build_bounded_pool() -> Result<rayon::ThreadPool> {
    let worker_limit = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(bounded_worker_count());
    rayon::ThreadPoolBuilder::new()
        .stack_size(crate::engine::WORKER_STACK_SIZE)
        .num_threads(worker_limit)
        .build()
        .map_err(|e| anyhow::anyhow!("Failed to build rayon pool: {e}"))
}

/// 1 つの AC オートマトンに載せる最大パターン数。既定 100,000。
///
/// aho-corasick 1.1 の AC trie はパターン数にほぼ線形で、実測 5 万パターン ≈ 8MB /
/// 20 万パターン ≈ 30MB (`ascii_case_insensitive` 込み)。通常入力は 1 個の AC に収まり、
/// この上限を超える病的な入力だけ AC を分割してビルドメモリを上限化する。分割しても
/// ファイル走査と parse は 1 回のまま (旧実装のような chunk 毎の全リポ再走査はしない)。
/// `ASTRO_SIGHT_REFS_BATCH_CHUNK` で上書き可能 (旧 chunk 設定との後方互換)。
fn refs_ac_split_size() -> usize {
    std::env::var("ASTRO_SIGHT_REFS_BATCH_CHUNK")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(100_000)
}

/// バッチ検索用の AC 群を構築する。返り値は (グローバル index オフセット, AC) の列で、
/// パターン数が `refs_ac_split_size()` 以下なら常に 1 要素。
fn build_batch_acs(symbol_names: &[String]) -> Result<Vec<(usize, aho_corasick::AhoCorasick)>> {
    build_batch_acs_for::<false>(symbol_names)
}

pub(crate) fn prefilter_pattern<const OCCURRENCES: bool>(name: &str) -> &str {
    let pattern = identifier_prefilter_pattern(name);
    // Ruby のセッターは呼び出し側で「obj.level = value」のように空白を挟める。
    if OCCURRENCES && let Some(base) = pattern.strip_suffix('=').filter(|s| !s.is_empty()) {
        return base;
    }
    pattern
}

fn build_batch_acs_for<const OCCURRENCES: bool>(
    symbol_names: &[String],
) -> Result<Vec<(usize, aho_corasick::AhoCorasick)>> {
    let split = refs_ac_split_size();
    let mut acs = Vec::with_capacity(symbol_names.len().div_ceil(split));
    for (chunk_ix, chunk) in symbol_names.chunks(split).enumerate() {
        // AC は ASCII CI で構築: CI 言語 (Xojo/PHP) で case 違いを事前フィルタで
        // 取りこぼさないため。非 CI 言語では多少の false positive (大文字小文字違い)
        // が発生するが、AST 比較で弾く。
        // パターンは名前の一部でない書き方 (`r#` / 囲みの backtick) を外した形
        // (`identifier_prefilter_pattern`)。外した形は元の部分文字列なので超集合のまま。
        let ac = aho_corasick::AhoCorasick::builder()
            .ascii_case_insensitive(true)
            .build(
                chunk
                    .iter()
                    .map(|name| prefilter_pattern::<OCCURRENCES>(name)),
            )
            .map_err(|e| anyhow::anyhow!("Failed to build pattern matcher: {e}"))?;
        acs.push((chunk_ix * split, ac));
    }
    Ok(acs)
}

/// AC マルチパターン事前フィルタ。`source` を走査して出現した name index の集合を返す。
/// `num_names` 個すべて出現した時点で走査を打ち切る (超集合フィルタ、AC は ASCII CI 構築前提)。
/// 空集合の場合は呼び出し側が各々の早期 return (空結果) を行う。
fn ac_present_indices(
    ac: &aho_corasick::AhoCorasick,
    source: &[u8],
    num_names: usize,
) -> std::collections::HashSet<usize> {
    present_indices_with_escapes(std::iter::once((0, ac)), source, num_names)
}

/// `build_batch_acs` が返す AC 群での事前フィルタ。パターン index は各 AC のオフセットを
/// 加算してグローバル index (symbol_names 上の位置) に揃える。全名出現で早期打ち切り。
///
/// 書式マクロの暗黙キャプチャはエスケープで綴れる (`"{\x54OKEN}"`) ので、生のソースで
/// 見つからない名前は、エスケープを復号した写しでも探す (印が揃うファイルだけ)。
fn ac_present_indices_multi(
    acs: &[(usize, aho_corasick::AhoCorasick)],
    source: &[u8],
    num_names: usize,
) -> std::collections::HashSet<usize> {
    present_indices_with_escapes(
        acs.iter().map(|(offset, ac)| (*offset, ac)),
        source,
        num_names,
    )
}

fn present_indices_with_escapes<'a>(
    acs: impl Iterator<Item = (usize, &'a aho_corasick::AhoCorasick)> + Clone,
    source: &[u8],
    num_names: usize,
) -> std::collections::HashSet<usize> {
    let mut present_indices: std::collections::HashSet<usize> = std::collections::HashSet::new();
    extend_present_indices(acs.clone(), source, num_names, &mut present_indices);
    if present_indices.len() < num_names
        && let Some(decoded) = definition::rust_format::escaped_capture_view(source)
    {
        extend_present_indices(acs, &decoded, num_names, &mut present_indices);
    }
    present_indices
}

/// 名前側の表記揺れは検索ごとに一度だけ調べる。JS / TS / TSX は同じ規則を共有する。
#[derive(Default)]
struct NameSpellings {
    rust: std::sync::OnceLock<Vec<usize>>,
    javascript: std::sync::OnceLock<Vec<usize>>,
    stream_overlap: std::sync::OnceLock<usize>,
}

impl NameSpellings {
    fn candidates(&self, lang: LangId, names: &[String]) -> &[usize] {
        let cache = match lang {
            LangId::Rust => &self.rust,
            LangId::Javascript | LangId::Typescript | LangId::Tsx => &self.javascript,
            _ => return &[],
        };
        cache.get_or_init(|| {
            names
                .iter()
                .enumerate()
                .filter_map(|(i, name)| name_may_change_spelling(lang, name).then_some(i))
                .collect()
        })
    }

    fn extend_normalized_candidates(
        &self,
        path: &camino::Utf8Path,
        source: &[u8],
        names: &[String],
        present: &mut std::collections::HashSet<usize>,
    ) {
        if present.len() == names.len() {
            return;
        }
        let Ok(lang @ (LangId::Rust | LangId::Javascript | LangId::Typescript | LangId::Tsx)) =
            LangId::detect(path, source)
        else {
            return;
        };
        if source_may_change_spelling(lang, source) {
            present.extend(0..names.len());
        } else {
            present.extend(self.candidates(lang, names));
        }
    }
}

fn name_may_change_spelling(lang: LangId, name: &str) -> bool {
    match lang {
        LangId::Rust => !name.is_ascii() && !unicode_normalization::is_nfc(name),
        LangId::Javascript | LangId::Typescript | LangId::Tsx => name.contains(r"\u"),
        _ => false,
    }
}

fn has_js_identifier_escape(lang: Option<LangId>, source: &[u8]) -> bool {
    matches!(
        lang,
        Some(LangId::Javascript | LangId::Typescript | LangId::Tsx)
    ) && memchr::memmem::find(source, br"\u").is_some()
}

fn source_may_change_spelling(lang: LangId, source: &[u8]) -> bool {
    (lang == LangId::Rust && rust_nfc_source_can_change(source))
        || has_js_identifier_escape(Some(lang), source)
}

fn rust_nfc_source_can_change(source: &[u8]) -> bool {
    let changes = |bytes: &[u8]| {
        !bytes.is_ascii()
            && std::str::from_utf8(bytes).is_ok_and(|text| !unicode_normalization::is_nfc(text))
    };
    changes(source)
        || definition::rust_format::escaped_capture_view(source)
            .is_some_and(|decoded| changes(&decoded))
}

fn extend_present_indices<'a>(
    acs: impl Iterator<Item = (usize, &'a aho_corasick::AhoCorasick)>,
    source: &[u8],
    num_names: usize,
    present_indices: &mut std::collections::HashSet<usize>,
) {
    for (offset, ac) in acs {
        for mat in ac.find_overlapping_iter(source) {
            present_indices.insert(offset + mat.pattern().as_usize());
            if present_indices.len() == num_names {
                return;
            }
        }
    }
}

/// `find_references` の per-file 事前フィルタ。検索開始時に 1 回だけ構築して全ファイルで
/// 共有する。`exact` は case-sensitive 言語用の memmem Finder、`ci` は PHP (関数/メソッド/
/// クラス名が case-insensitive) 用の ASCII CI searcher。旧実装は PHP ファイル毎に
/// source 全文の `to_ascii_lowercase` コピーを確保していた。
struct SingleNamePrefilter<'n> {
    exact: memchr::memmem::Finder<'n>,
    ci: aho_corasick::AhoCorasick,
}

impl<'n> SingleNamePrefilter<'n> {
    fn new(symbol_name: &'n str) -> Result<Self> {
        // `r#gen` / `` `default` `` で検索しても、`gen()` / `.default()` とだけ書いた
        // ファイルを読み飛ばさないよう、名前の一部でない書き方を外した形で探す。
        let pattern = prefilter_pattern::<true>(symbol_name);
        Ok(Self {
            exact: memchr::memmem::Finder::new(pattern.as_bytes()),
            ci: aho_corasick::AhoCorasick::builder()
                .ascii_case_insensitive(true)
                .build([pattern])
                .map_err(|e| anyhow::anyhow!("Failed to build pattern matcher: {e}"))?,
        })
    }
}

/// 利用者向け参照検索 1 回分の走査結果。
#[derive(Debug)]
pub struct RefScan<T> {
    pub references: T,
    /// 復旧した AST に ERROR があったファイル数。参照の既存分類には使わない。
    pub(crate) parse_error_files: usize,
    /// 生成物として走査から外したファイル (出力の `skipped`)。
    pub skipped: Option<SkippedFiles>,
    /// 走査対象に選んだが、読み込み・parse に失敗して参照を数えられなかったファイル数。
    /// 0 でなければ参照件数は入力の一部しか数えていない (`complete_input` = false)。
    pub failed_files: usize,
    /// 対応言語でないソースとして走査から外したファイルの申告 (拡張子単位の
    /// `unanalyzable_source`)。その中の参照は数えていない。
    pub unanalyzable: Vec<TruncationInfo>,
    /// `.gitattributes` の属性を解決できず、生成物として外さずに検索したファイルの申告
    /// (`generated_detection_unavailable`)。
    pub generated_undetermined: Vec<TruncationInfo>,
    /// 検索範囲にファイルはあるが、参照を検索できる入力 (対応言語のファイル・Angular
    /// テンプレート) が 1 件も無かったときの内訳。利用者向けの面はエラーにする。
    pub unsupported_only: Option<UnsupportedScope>,
}

impl<T> RefScan<T> {
    fn map<U>(self, f: impl FnOnce(T) -> U) -> RefScan<U> {
        RefScan {
            references: f(self.references),
            parse_error_files: self.parse_error_files,
            skipped: self.skipped,
            failed_files: self.failed_files,
            unanalyzable: self.unanalyzable,
            generated_undetermined: self.generated_undetermined,
            unsupported_only: self.unsupported_only,
        }
    }
}

/// 公開の参照検索は検索名で申告を絞り、API の閉包証明は未知の入力をすべて保持する。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefCoverage {
    MatchingNames,
    AllSources,
}

fn unsupported_source_matches(path: &Path, matches: impl Fn(&[u8]) -> bool) -> bool {
    camino::Utf8Path::from_path(path)
        .and_then(|path| parser::read_file(path).ok())
        .is_none_or(|source| {
            source.contains(&0) || std::str::from_utf8(&source).is_err() || matches(&source)
        })
}

/// 走査結果の入力の申告と、「検索できる入力が無い」判定をまとめて取り出す。
///
/// Angular テンプレートは通常のファイル収集とは別経路の入力なので、対象テンプレートが
/// 1 件でもあれば (検索名やヒット数に関係なく) 検索できる入力があるとみなす。
fn scan_coverage(
    collection: &FileCollection,
    dir: &Path,
    angular_ctx: Option<&crate::engine::angular_template_refs::AngularBatchContext>,
    include: impl Fn(&Path) -> bool,
) -> (Vec<TruncationInfo>, Option<UnsupportedScope>) {
    let template_inputs = angular_ctx.map_or(0, |ctx| ctx.input_count());
    let unsupported_only = if template_inputs == 0 {
        collection.unsupported_only(dir)
    } else {
        None
    };
    (
        collection.filtered_unanalyzable_truncations(dir, include),
        unsupported_only,
    )
}

/// 小さい入力はワーカーごとに集約し、予算対象は予約後に開き直して結果だけを合流する。
/// 全ファイル分の名前別バケットや、待ち行列にあるファイルの mmap は保持しない。
fn scan_reference_files<T: Send>(
    files: &[std::path::PathBuf],
    budget: ParseBudget,
    empty: impl Fn() -> T + Sync,
    scan: impl Fn(&camino::Utf8Path, &[u8]) -> Result<(T, bool)> + Sync,
    append: impl Fn(&mut T, T) + Sync,
) -> Result<(T, usize, usize)> {
    let open = |ix: usize| {
        let path = camino::Utf8Path::from_path(&files[ix])?;
        Some((path, parser::read_file(path).ok()?))
    };
    let init = || (empty(), 0usize, 0usize);
    let record = |(refs, failed, errors): &mut (T, usize, usize), result: Option<(T, bool)>| {
        if let Some((found, has_error)) = result {
            append(refs, found);
            *errors += usize::from(has_error);
        } else {
            *failed += 1;
        }
    };
    let merge = |(mut a, af, ae): (T, usize, usize), (b, bf, be): (T, usize, usize)| {
        append(&mut a, b);
        (a, af + bf, ae + be)
    };

    let large = std::sync::Mutex::new(init());
    let run = |ix: usize, reserved: u64| {
        let result = match open(ix) {
            // 待つ間にファイルが大きくなったら、新しい大きさで予約し直す。
            Some((_, source)) if source.len() as u64 > reserved => {
                return JobOutcome::Resubmit {
                    size: source.len() as u64,
                    job: ix,
                };
            }
            Some((path, source)) => scan(path, &source).ok(),
            None => None,
        };
        record(&mut large.lock().unwrap(), result);
        JobOutcome::Done
    };
    let scheduler = BudgetScheduler::new(budget, &run);
    let small = rayon::scope(|scope| {
        (0..files.len())
            .into_par_iter()
            .fold(init, |mut local, ix| {
                match open(ix) {
                    Some((_, source)) if budget.is_large(source.len() as u64) => {
                        let size = source.len() as u64;
                        drop(source);
                        scheduler.submit(scope, size, ix);
                    }
                    Some((path, source)) => record(&mut local, scan(path, &source).ok()),
                    None => record(&mut local, None),
                }
                local
            })
            .reduce(init, merge)
    });
    scheduler.finish()?;
    Ok(merge(small, large.into_inner().unwrap()))
}

/// 指定シンボルへの参照をディレクトリ内のファイルから検索する。
/// glob パターン（例: "**/*.rs"）によるフィルタも可能。
pub fn find_references(
    symbol_name: &str,
    dir: &Path,
    glob_pattern: Option<&str>,
) -> Result<Vec<SymbolReference>> {
    Ok(
        find_references_with_scan(symbol_name, dir, glob_pattern, FileScanOptions::default())?
            .references,
    )
}

/// Reference search with generated-file omission metadata for user-facing scans.
pub fn find_references_with_scan(
    symbol_name: &str,
    dir: &Path,
    glob_pattern: Option<&str>,
    options: FileScanOptions,
) -> Result<RefScan<Vec<SymbolReference>>> {
    Ok(
        scan_references(symbol_name, dir, glob_pattern, options, None)?
            .map(|bucket| bucket.references),
    )
}

pub(crate) fn scan_references(
    symbol_name: &str,
    dir: &Path,
    glob_pattern: Option<&str>,
    options: FileScanOptions,
    limit: Option<usize>,
) -> Result<RefScan<RefBucket>> {
    let collection = collect_files_scan(dir, glob_pattern, options)?;
    let skipped = collection.skipped(dir);
    // Angular の前処理 (canonicalize / プロジェクト判定 / component の走査) は 1 回で済ます。
    // 非 Angular リポでは `None` となり、template scan を完全に skip する。
    let angular_ctx =
        crate::engine::angular_template_refs::AngularBatchContext::prepare(dir, glob_pattern);
    let prefilter = SingleNamePrefilter::new(symbol_name)?;
    let (unanalyzable, unsupported_only) =
        scan_coverage(&collection, dir, angular_ctx.as_ref(), |path| {
            unsupported_source_matches(path, |source| prefilter.ci.is_match(source))
        });
    let generated_undetermined = collection.generated_undetermined_truncations(dir);
    let files = collection.files;

    let budget = ParseBudget::from_env()?;
    let pool = build_bounded_pool()?;
    let (mut all_refs, failed_files, _) = pool.install(|| {
        scan_reference_files(
            &files,
            budget,
            || RefBucket::new(limit),
            |path, source| {
                find_refs_in_source(symbol_name, path, &prefilter, source, limit)
                    .map(|refs| (refs, false))
            },
            RefBucket::merge,
        )
    })?;

    // Angular template (`*.component.html` / inline `template:`) のバインディング式から
    // の参照を追加する。TS の AST 参照だけでは外部テンプレート経由の呼び出しを取りこぼす
    // ため (GitLab #18)。
    if let Some(ctx) = angular_ctx.as_ref() {
        let names = [symbol_name.to_string()];
        let template_refs =
            crate::engine::angular_template_refs::find_angular_template_references_batch_with_context(
                &names, ctx,
            );
        for mut refs in template_refs {
            all_refs.append(&mut refs);
        }
    }

    all_refs.finish();

    Ok(RefScan {
        references: all_refs,
        parse_error_files: 0,
        skipped,
        failed_files,
        unanalyzable,
        generated_undetermined,
        unsupported_only,
    })
}

/// 位置と行の抜粋は同じ本文から取る。解析用のバイト位置は元ファイルに合わせる。
fn search_source<const OCCURRENCES: bool>(source: &[u8]) -> &[u8] {
    if OCCURRENCES {
        source.strip_prefix(b"\xef\xbb\xbf").unwrap_or(source)
    } else {
        source
    }
}

#[cfg(test)]
fn find_refs_in_file(
    symbol_name: &str,
    path: &camino::Utf8Path,
    prefilter: &SingleNamePrefilter<'_>,
) -> Result<Vec<SymbolReference>> {
    find_refs_in_source(
        symbol_name,
        path,
        prefilter,
        &parser::read_file(path)?,
        None,
    )
    .map(|bucket| bucket.references)
}

/// 単一ファイル内でシンボル参照を検索する。
///
/// lexer-only 言語 (現状 Xojo) は手書き lexer で identifier 列挙する。
/// tree-sitter 系は従来通り Query + AST 走査で確定検証する。
fn find_refs_in_source(
    symbol_name: &str,
    path: &camino::Utf8Path,
    prefilter: &SingleNamePrefilter<'_>,
    buffer: &[u8],
    limit: Option<usize>,
) -> Result<RefBucket> {
    let source = search_source::<true>(buffer);

    // ファイル言語を先読みし、CI 言語ではバイト事前フィルタを skip
    // (memchr は case-sensitive のため Xojo の `MyVar`/`myvar` 一致を取りこぼす)。
    // 拡張子で決まらなければ parse と同じく shebang で判定する。拡張子だけで見ると
    // `bin/console` (`#!/usr/bin/env php`) のような拡張子なし PHP が大小区別の memmem に
    // 落ち、batch 経路 (AC は常に ASCII CI) が返す大小違いの呼び出しを single だけが落とす。
    let detected_lang = LangId::detect(path, source).ok();
    let is_ci = detected_lang.is_some_and(|l| l.is_case_insensitive());
    if !is_ci
        && !detected_lang.is_some_and(|lang| {
            name_may_change_spelling(lang, symbol_name) || source_may_change_spelling(lang, source)
        })
    {
        // PHP は関数/メソッド/クラス名が case-insensitive なため、大小無視で事前フィルタして
        // case 違いの参照を取りこぼさない。他の case-sensitive 言語は従来どおり memmem で弾く。
        let present = if detected_lang == Some(LangId::Php) {
            prefilter.ci.is_match(source)
        } else {
            prefilter.exact.find(source).is_some()
        };
        // Rust の書式マクロの暗黙キャプチャはエスケープで綴れるので、復号した写しでも探す。
        if !present
            && !(detected_lang == Some(LangId::Rust)
                && definition::rust_format::escaped_capture_view(source)
                    .is_some_and(|decoded| prefilter.exact.find(&decoded).is_some()))
        {
            return Ok(RefBucket::new(limit));
        }
    }

    // lexer-only 言語は parse_file を呼ばず lexer 経由で identifier 列挙する。
    if let Some(lang) = detected_lang
        && let crate::language::DetectedLang::LexerOnly(lexer_lang) = lang.detected()
    {
        return Ok(find_refs_via_lexer(
            symbol_name,
            source,
            path,
            lexer_lang,
            limit,
        ));
    }

    let (tree, lang_id) = parser::parse_file(path, source)?;
    let root = tree.root_node();

    let definition_kinds = definition_node_kinds(lang_id);
    let target = normalize_identifier(lang_id, symbol_name);
    let matcher = SingleMatcher {
        lang_id,
        target: target.as_ref(),
    };
    // 単一名検索は長さ 1 のバッファへ集約し、SymbolReferenceSink を batch と共用する。
    let mut buckets = [RefBucket::new(limit)];
    let mut sink = OccurrenceReferenceSink {
        buckets: &mut buckets,
        path: path.as_str(),
    };
    run_ref_walk(root, source, lang_id, definition_kinds, &matcher, &mut sink);

    let [bucket] = buckets;
    Ok(bucket)
}

/// References and declaration ranges from an already loaded source blob.
pub(crate) struct SourceReferenceScan {
    pub(crate) references: Vec<Vec<SymbolReference>>,
    pub(crate) symbols: Vec<crate::models::symbol::Symbol>,
}

/// Reuse one name prefilter across all changed base revision blobs.
pub(crate) struct SourceReferenceBatch {
    symbol_names: Vec<String>,
    acs: Vec<(usize, aho_corasick::AhoCorasick)>,
    spellings: NameSpellings,
}

impl SourceReferenceBatch {
    pub(crate) fn new(symbol_names: &[String]) -> Result<Self> {
        Ok(Self {
            symbol_names: symbol_names.to_vec(),
            acs: build_batch_acs(symbol_names)?,
            spellings: NameSpellings::default(),
        })
    }

    /// Scan all requested names in one parse of an old source blob.
    pub(crate) fn scan(
        &self,
        path: &camino::Utf8Path,
        source: &[u8],
    ) -> Result<SourceReferenceScan> {
        let mut present_indices =
            ac_present_indices_multi(&self.acs, source, self.symbol_names.len());
        self.spellings.extend_normalized_candidates(
            path,
            source,
            &self.symbol_names,
            &mut present_indices,
        );
        if present_indices.is_empty() {
            return Ok(SourceReferenceScan {
                references: vec![Vec::new(); self.symbol_names.len()],
                symbols: Vec::new(),
            });
        }
        let lang_id = LangId::detect(path, source)?;
        if let crate::language::DetectedLang::LexerOnly(lexer_lang) = lang_id.detected() {
            return Ok(SourceReferenceScan {
                references: find_refs_batch_via_lexer(
                    &self.symbol_names,
                    &present_indices,
                    source,
                    path,
                    lexer_lang,
                    None,
                )
                .into_ordered(self.symbol_names.len(), None)
                .into_iter()
                .map(|bucket| bucket.references)
                .collect(),
                symbols: crate::engine::lexer::extract_symbols(source, lexer_lang),
            });
        }
        let tree = parser::parse_source(source, lang_id)?;
        if tree.root_node().has_error() {
            anyhow::bail!("old source contains a parse error");
        }
        let symbols = crate::engine::symbols::extract_symbols(tree.root_node(), source, lang_id)?;
        let references = collect_refs_in_tree::<false>(
            &self.symbol_names,
            &present_indices,
            tree.root_node(),
            source,
            lang_id,
            path,
            None,
        )
        .into_ordered(self.symbol_names.len(), None)
        .into_iter()
        .map(|bucket| bucket.references)
        .collect();
        Ok(SourceReferenceScan {
            references,
            symbols,
        })
    }
}

/// 解析済みの木から、`present` の番号の名前の出現を、名前ごとに集める。
fn collect_refs_in_tree<const OCCURRENCES: bool>(
    symbol_names: &[String],
    present: &std::collections::HashSet<usize>,
    root: tree_sitter::Node<'_>,
    source: &[u8],
    lang_id: LangId,
    path: &camino::Utf8Path,
    limit: Option<usize>,
) -> BatchBuckets {
    let mut buckets = BatchBuckets::new(symbol_names.len(), present.len(), limit);
    let name_index = build_name_index(lang_id, symbol_names, present);
    let matcher = IndexedMatcher {
        name_index: &name_index,
    };
    let mut sink = NamespaceReferenceSink::<OCCURRENCES, _> {
        buckets: &mut buckets,
        path: path.as_str(),
    };
    run_ref_walk(
        root,
        source,
        lang_id,
        definition_node_kinds(lang_id),
        &matcher,
        &mut sink,
    );
    buckets
}

/// 解析済みの木から、`symbol_names` の出現を、名前ごとに集める。
pub(crate) fn find_references_in_tree(
    symbol_names: &[String],
    root: tree_sitter::Node<'_>,
    source: &[u8],
    lang_id: LangId,
    path: &camino::Utf8Path,
) -> Vec<Vec<SymbolReference>> {
    let all = (0..symbol_names.len()).collect();
    collect_refs_in_tree::<false>(symbol_names, &all, root, source, lang_id, path, None)
        .into_ordered(symbol_names.len(), None)
        .into_iter()
        .map(|bucket| bucket.references)
        .collect()
}

// ---------------------------------------------------------------------------
// バッチ参照検索: O(S × N) ではなく O(N + S) で処理する
// ---------------------------------------------------------------------------

/// 全シンボル名の参照を1回のディレクトリウォークで検索する。
/// シンボル名→参照リストのマップを返す。
/// Aho-Corasick オートマトンによる効率的なマルチパターン事前フィルタを使用。
///
/// ディレクトリウォーク・AC 走査・parse はすべて名前数に依らずファイル毎 1 回。
/// 旧実装は名前を chunk (既定 64) に分割して chunk 毎に全ファイルを再読込・再パース
/// しており、名前数に比例して全リポ走査が繰り返されていた (実測: 全ファイルにヒット
/// する名前構成で chunk 2 個 = wall 2 倍)。AC trie は aho-corasick 1.1 でパターン数に
/// ほぼ線形 (実測 5 万パターン ≈ 8MB) のため、単一 AC 化で chunk の根拠は消えている。
/// fold/reduce でワーカー局所バケットに直接統合し、per_file Vec + merged HashMap の
/// 二重保持を回避する。
pub fn find_references_batch(
    symbol_names: &[String],
    dir: &Path,
    glob_pattern: Option<&str>,
) -> Result<std::collections::HashMap<String, Vec<SymbolReference>>> {
    Ok(find_references_batch_with_scan(
        symbol_names,
        dir,
        glob_pattern,
        FileScanOptions::default(),
    )?
    .references)
}

type ReferenceBatchMap = std::collections::HashMap<String, Vec<SymbolReference>>;

/// Batch reference search with generated-file omission metadata.
pub fn find_references_batch_with_scan(
    symbol_names: &[String],
    dir: &Path,
    glob_pattern: Option<&str>,
    options: FileScanOptions,
) -> Result<RefScan<ReferenceBatchMap>> {
    find_references_batch_with_scan_policy::<true>(
        symbol_names,
        dir,
        glob_pattern,
        options,
        RefCoverage::MatchingNames,
    )
}

/// 公開の出現検索と API 判定で対象の識別子を切り替える。
pub(crate) fn find_references_batch_with_scan_policy<const OCCURRENCES: bool>(
    symbol_names: &[String],
    dir: &Path,
    glob_pattern: Option<&str>,
    options: FileScanOptions,
    coverage: RefCoverage,
) -> Result<RefScan<ReferenceBatchMap>> {
    Ok(scan_references_batch::<OCCURRENCES>(
        symbol_names,
        dir,
        glob_pattern,
        options,
        coverage,
        None,
    )?
    .map(|buckets| {
        buckets
            .into_iter()
            .map(|(name, bucket)| (name, bucket.references))
            .collect()
    }))
}

pub(crate) fn scan_references_batch<const OCCURRENCES: bool>(
    symbol_names: &[String],
    dir: &Path,
    glob_pattern: Option<&str>,
    options: FileScanOptions,
    coverage: RefCoverage,
    limit: Option<usize>,
) -> Result<RefScan<std::collections::HashMap<String, RefBucket>>> {
    use std::collections::HashMap;

    if symbol_names.is_empty() {
        return Ok(RefScan {
            references: HashMap::new(),
            parse_error_files: 0,
            skipped: None,
            failed_files: 0,
            unanalyzable: Vec::new(),
            generated_undetermined: Vec::new(),
            unsupported_only: None,
        });
    }

    let collection = collect_files_scan(dir, glob_pattern, options)?;
    let skipped = collection.skipped(dir);

    // Angular template scan の前処理 (canonicalize / `is_angular_project` の全 dir 走査 /
    // `collect_component_templates` の全 `.ts` 走査) も 1 回で済ます。
    // 非 Angular リポでは `None` となり、template scan を完全に skip する。
    let angular_ctx =
        crate::engine::angular_template_refs::AngularBatchContext::prepare(dir, glob_pattern);
    let acs = build_batch_acs_for::<OCCURRENCES>(symbol_names)?;
    let spellings = NameSpellings::default();
    let (unanalyzable, unsupported_only) =
        scan_coverage(&collection, dir, angular_ctx.as_ref(), |path| {
            coverage == RefCoverage::AllSources
                || unsupported_source_matches(path, |source| {
                    acs.iter().any(|(_, ac)| ac.is_match(source))
                })
        });
    let generated_undetermined = collection.generated_undetermined_truncations(dir);
    let files = collection.files;
    let budget = ParseBudget::from_env()?;
    let pool = build_bounded_pool()?;
    let (buckets, failed_files, parse_error_files) = pool.install(|| {
        scan_reference_files(
            &files,
            budget,
            BatchBuckets::default,
            |path, source| {
                find_refs_batch_with_syntax_status::<OCCURRENCES>(
                    symbol_names,
                    &acs,
                    &spellings,
                    path,
                    source,
                    limit,
                )
            },
            BatchBuckets::merge,
        )
    })?;
    let mut buckets = buckets.into_ordered(symbol_names.len(), limit);

    // Angular template バインディング式からの参照を全名まとめて統合する (GitLab #18)。
    if let Some(ctx) = angular_ctx.as_ref() {
        let template_refs =
            crate::engine::angular_template_refs::find_angular_template_references_batch_with_context(
                symbol_names, ctx,
            );
        for (bucket, mut t) in buckets.iter_mut().zip(template_refs) {
            bucket.append(&mut t);
        }
    }

    let mut merged = HashMap::with_capacity(symbol_names.len());
    for (name, mut bucket) in symbol_names.iter().zip(buckets) {
        bucket.finish();
        if !bucket.references.is_empty() || bucket.omitted.is_some() {
            merged.insert(name.clone(), bucket);
        }
    }

    Ok(RefScan {
        references: merged,
        parse_error_files,
        skipped,
        failed_files,
        unanalyzable,
        generated_undetermined,
        unsupported_only,
    })
}

/// impact analyze 用: symbol_names を AC 事前フィルタで 1 回構築して返す。
/// streaming Pass から per-file 呼び出しのためのユーティリティ。
pub(crate) fn build_ac_case_insensitive(
    symbol_names: &[String],
) -> Result<aho_corasick::AhoCorasick> {
    aho_corasick::AhoCorasick::builder()
        .ascii_case_insensitive(true)
        .build(
            symbol_names
                .iter()
                .map(|name| identifier_prefilter_pattern(name)),
        )
        .map_err(|e| anyhow::anyhow!("Failed to build pattern matcher: {e}"))
}

/// dead-code 判定用 (追加ファイル対応版)。workspace walk で得たファイルに、
/// diff 由来などの明示ファイルを canonical path で追加して参照件数を集計する。
/// hidden ディレクトリ配下でも候補になったファイル自身の参照を取りこぼさないために使う。
///
/// 走査条件は dead-code の参照集計 ([`FileScanOptions::DEAD_CODE_REFERENCES`]) と同じで、
/// 生成物も参照元として数える。
pub fn count_non_definition_refs_split_with_extra_files<F>(
    symbol_names: &[String],
    dir: &Path,
    glob_pattern: Option<&str>,
    extra_files: &[std::path::PathBuf],
    is_test: F,
) -> Result<RefCounts>
where
    F: Fn(&Path) -> bool + Sync,
{
    if symbol_names.is_empty() {
        return Ok(RefCounts::default());
    }

    let budget = ParseBudget::from_env()?;
    let canonical_dir = std::fs::canonicalize(dir)?;
    let mut files = collect_files_scan(
        &canonical_dir,
        glob_pattern,
        FileScanOptions::DEAD_CODE_REFERENCES,
    )?
    .files;
    merge_extra_files(&mut files, &canonical_dir, extra_files);
    count_non_definition_refs_split_in_files(symbol_names, &files, is_test, budget)
}

/// 参照の件数を数えられなかったファイル (読み込み・構文解析の失敗)。
///
/// このファイルからの参照は観測できていないので、`possible_names` に入る名前を
/// 「参照が無い」と断定してはならない (dead-code が生きているシンボルを dead と報告する)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UncountedFile {
    pub path: std::path::PathBuf,
    /// 失敗の内容 (出力の申告に載せる英語の説明)。
    pub cause: String,
    /// このファイルが参照しているかもしれない名前 (`symbol_names` の添字、昇順)。
    /// `None` は中身を確かめられず、どの名前も参照しうることを表す。
    pub possible_names: Option<Vec<usize>>,
    /// テストのファイルか (呼び出し側の `is_test` の判定)。
    pub is_test: bool,
}

/// [`count_non_definition_refs_split_in_files`] の結果。
#[derive(Debug, Default)]
pub struct RefCounts {
    /// 名前 → (production の件数, test の件数)。
    pub counts: std::collections::HashMap<String, (usize, usize)>,
    /// 数えられなかったファイル (パス順)。空でなければ、件数は入力の一部しか数えていない。
    pub uncounted: Vec<UncountedFile>,
}

/// 呼び出し側が収集済みの走査集合 `files` で、非 Definition 参照件数を production / test 別に数える。
///
/// dead-code は走査集合を 1 度だけ収集し、参照件数・member liveness・解析できないソースの
/// 申告を同じ集合から導く (走査の条件を各所で書き直して範囲がずれるのを防ぐ)。
///
/// 読み込み (100MB の上限超過・権限など) や構文解析に失敗したファイルは件数に含められない。
/// 旧実装はこれを黙って捨てていたため、唯一の呼び出しが 100MB を超えるファイルにある関数を
/// dead と報告していた。失敗は [`RefCounts::uncounted`] で返し、呼び出し側が断定を控える。
///
/// dead-code の名前は数千に及び、事前フィルタはほぼ全ファイルを通すので、vendor の生成された
/// `parser.c` (6〜24 MB、木は 1 本で数百 MiB) のような大きいファイルもワーカーの数まで同時に
/// 解析していた。`budget` の閾値以上のファイルは予算に入るぶんだけを同時に解析する
/// ([`crate::engine::parse_budget`])。件数は予算に依らない。
pub fn count_non_definition_refs_split_in_files<F>(
    symbol_names: &[String],
    files: &[std::path::PathBuf],
    is_test: F,
    budget: ParseBudget,
) -> Result<RefCounts>
where
    F: Fn(&Path) -> bool + Sync,
{
    Ok(count_refs_with_positions(symbol_names, files, is_test, budget, None)?.0)
}

pub(crate) const REF_SITE_LIMIT: usize = 32;

#[derive(Default, Debug)]
pub(crate) struct NameCount {
    pub(crate) production: usize,
    pub(crate) tests: usize,
    pub(crate) sites: Vec<(std::sync::Arc<str>, usize, usize, bool)>,
}

impl NameCount {
    // 先頭だけをソートして保持する。ファイル名は同じファイルの全位置で共有する。
    fn keep_site(&mut self, file: &std::sync::Arc<str>, line: usize, column: usize, inline: bool) {
        let at = self
            .sites
            .partition_point(|(f, l, c, t)| (f, *l, *c, *t) <= (file, line, column, inline));
        if at < REF_SITE_LIMIT {
            if self.sites.len() == REF_SITE_LIMIT {
                self.sites.pop();
            }
            self.sites.insert(at, (file.clone(), line, column, inline));
        }
    }

    fn merge(&mut self, other: Self) {
        self.production += other.production;
        self.tests += other.tests;
        for (file, line, column, inline) in other.sites {
            self.keep_site(&file, line, column, inline);
        }
    }
}

/// 位置は参照のある名前だけに持つ。構文エラーなどは出力対象の名前が決まってから絞り込む。
#[derive(Default, Debug)]
pub(crate) struct RefPositions<'a> {
    pub(crate) files: &'a [std::path::PathBuf],
    pub(crate) names: &'a [String],
    pub(crate) by_name: std::collections::HashMap<usize, NameCount>,
    pub(crate) incomplete: std::collections::BTreeMap<std::path::PathBuf, Option<Vec<usize>>>,
}

pub(crate) fn count_refs_with_positions<'a, F>(
    symbol_names: &'a [String],
    files: &'a [std::path::PathBuf],
    is_test: F,
    budget: ParseBudget,
    position_root: Option<&Path>,
) -> Result<(RefCounts, RefPositions<'a>)>
where
    F: Fn(&Path) -> bool + Sync,
{
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let positions = RefPositions {
        files,
        names: symbol_names,
        ..Default::default()
    };
    if symbol_names.is_empty() {
        return Ok((RefCounts::default(), positions));
    }
    let positions = std::sync::Mutex::new(positions);

    let n = symbol_names.len();
    // shared atomic counters: rayon の fold バケットで `(vec![0; n], vec![0; n])` を
    // worker 毎に確保せず、n × 16 bytes 一定のメモリで全 worker から fetch_add する
    // (dead-code は unique_names が大規模リポジトリで数万〜数十万件に達するため)。
    let prod_counts: Vec<AtomicUsize> = (0..n).map(|_| AtomicUsize::new(0)).collect();
    let test_counts: Vec<AtomicUsize> = (0..n).map(|_| AtomicUsize::new(0)).collect();

    // AC は原則 1 個 (aho-corasick 1.1 で数万パターン ≈ 数 MB、詳細は refs_ac_split_size)。
    // ファイル走査と parse は名前数に依らず 1 回で済む。旧実装は 1024 名 chunk 毎に
    // 全ファイルを再読込・再パースしており、dead-code の名前数に比例して全リポ走査が
    // 繰り返されていた。
    let acs = build_batch_acs_for::<true>(symbol_names)?;
    let spellings = NameSpellings::default();
    let uncounted: std::sync::Mutex<Vec<UncountedFile>> = std::sync::Mutex::new(Vec::new());

    let record = |path: &std::path::PathBuf, per_file: FileRefCount| match per_file {
        FileRefCount::Counted(mut per_file, incomplete) => {
            if per_file.is_empty() && incomplete.is_none() {
                return;
            }
            let test_file = is_test(path);
            for (&ix, count) in &mut per_file {
                if test_file {
                    count.tests += std::mem::take(&mut count.production);
                }
                if count.production != 0 {
                    prod_counts[ix].fetch_add(count.production, Ordering::Relaxed);
                }
                if count.tests != 0 {
                    test_counts[ix].fetch_add(count.tests, Ordering::Relaxed);
                }
            }
            if position_root.is_some() {
                let mut all = positions.lock().unwrap();
                if let Some(names) = incomplete {
                    all.incomplete.insert(path.clone(), Some(names));
                }
                for (ix, count) in per_file {
                    // lexer 専用言語は件数だけを数え、位置は従来どおり取得不可とする。
                    if !count.sites.is_empty() {
                        match all.by_name.entry(ix) {
                            std::collections::hash_map::Entry::Occupied(mut e) => {
                                e.get_mut().merge(count)
                            }
                            std::collections::hash_map::Entry::Vacant(e) => {
                                e.insert(count);
                            }
                        }
                    }
                }
            }
        }
        FileRefCount::Uncounted {
            cause,
            possible_names,
            read_error,
        } => {
            if position_root.is_some() {
                let affected = if read_error {
                    None
                } else {
                    possible_names.clone()
                };
                positions
                    .lock()
                    .unwrap()
                    .incomplete
                    .insert(path.clone(), affected);
            }
            let file = UncountedFile {
                path: path.clone(),
                cause,
                possible_names,
                is_test: is_test(path),
            };
            uncounted
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(file);
        }
    };

    // 予算の対象のファイルは、待つ間に mmap を持たないよう実行するときに開き直す。開き直したら
    // 予約より大きくなっていた (書き換えられた) なら、新しい大きさで待ち行列に入れ直す。
    let count_large = |ix: usize, reserved: u64| {
        let path = &files[ix];
        match open_for_count(symbol_names, &acs, &spellings, path) {
            Ok((_, source))
                if source.len() as u64 > reserved && budget.is_large(source.len() as u64) =>
            {
                return JobOutcome::Resubmit {
                    size: source.len() as u64,
                    job: ix,
                };
            }
            Ok((utf8, source)) => record(
                path,
                count_refs_in_source(symbol_names, &acs, &spellings, utf8, &source, position_root),
            ),
            Err(per_file) => record(path, per_file),
        }
        JobOutcome::Done
    };
    let scheduler = BudgetScheduler::new(budget, &count_large);
    rayon::scope(|scope| {
        files.par_iter().enumerate().for_each(|(ix, path)| {
            match open_for_count(symbol_names, &acs, &spellings, path) {
                Ok((_, source)) if budget.is_large(source.len() as u64) => {
                    let size = source.len() as u64;
                    drop(source);
                    scheduler.submit(scope, size, ix);
                }
                Ok((utf8, source)) => record(
                    path,
                    count_refs_in_source(
                        symbol_names,
                        &acs,
                        &spellings,
                        utf8,
                        &source,
                        position_root,
                    ),
                ),
                Err(per_file) => record(path, per_file),
            }
        });
    });
    scheduler.finish()?;

    let mut out = HashMap::with_capacity(n);
    for (i, name) in symbol_names.iter().enumerate() {
        out.insert(
            name.clone(),
            (
                prod_counts[i].load(Ordering::Relaxed),
                test_counts[i].load(Ordering::Relaxed),
            ),
        );
    }
    let mut uncounted = uncounted
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // rayon の完了順に依らず決定論的にする。
    uncounted.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((
        RefCounts {
            counts: out,
            uncounted,
        },
        positions.into_inner().unwrap(),
    ))
}

/// 読み込みに失敗したファイルの原因の説明 (出力の申告に載せる。絶対パスを含めない)。
pub(crate) fn read_failure_cause(path: &Path) -> String {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.len() > parser::MAX_FILE_SIZE => format!(
            "the file exceeds the read limit ({} bytes > {} bytes)",
            metadata.len(),
            parser::MAX_FILE_SIZE
        ),
        Ok(_) => match std::fs::File::open(path) {
            Err(error) => format!("the file could not be opened: {}", error.kind()),
            Ok(_) => "the file could not be read".to_string(),
        },
        Err(error) => format!("the file could not be opened: {}", error.kind()),
    }
}

/// 構文解析に失敗したファイルの原因の説明 (tree-sitter が木を返さなかった。タイムアウトなど)。
pub(crate) const PARSE_FAILURE_CAUSE: &str =
    "the file could not be parsed (e.g. the parse timed out)";

/// 1 ファイルの件数集計の結果。
enum FileRefCount {
    Counted(
        std::collections::HashMap<usize, NameCount>,
        Option<Vec<usize>>,
    ),
    /// 数えられなかった。`possible_names` は参照しうる名前 (`None` は全部)。
    Uncounted {
        cause: String,
        possible_names: Option<Vec<usize>>,
        read_error: bool,
    },
}

/// 読み込み上限を超えたファイルを、ストリームで走査するときのチャンクの大きさ。
const STREAM_SCAN_CHUNK: usize = 8 * 1024 * 1024;

/// ストリームで走査するファイルの上限 (バイト)。これより大きいファイルは中身を確かめず、
/// 全部の名前を参照しうるとみなす。時間ではなくバイト数で区切るのは出力を決定論に保つため。
const STREAM_SCAN_LIMIT: u64 = 1024 * 1024 * 1024;

/// 未観測の JS/TS ファイルにエスケープで綴った公開名が現れ得るか。
pub(crate) fn uncounted_file_may_contain_escape(path: &camino::Utf8Path) -> bool {
    let names = [String::from("\\")];
    build_batch_acs(&names)
        .ok()
        .and_then(|acs| stream_present_indices(&acs, &names, &NameSpellings::default(), path))
        .is_none_or(|indices| !indices.is_empty())
}

/// 読み込めないファイル (100MB の上限超過など) を、メモリを上限付きのまま先頭から走査し、
/// 出現する名前の添字 (昇順) を返す。
///
/// 開けない・途中で読めなくなった・上限を超えた場合は `None` (= 全部の名前を参照しうる)。
/// 途中までの結果で範囲を絞ると、残りの部分にある参照を「無い」と扱ってしまう。
fn stream_present_indices(
    acs: &[(usize, aho_corasick::AhoCorasick)],
    symbol_names: &[String],
    spellings: &NameSpellings,
    path: &camino::Utf8Path,
) -> Option<Vec<usize>> {
    let file = std::fs::File::open(path.as_std_path()).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > STREAM_SCAN_LIMIT {
        return None;
    }
    stream_present_indices_cached(
        acs,
        symbol_names,
        spellings,
        file,
        STREAM_SCAN_CHUNK,
        STREAM_SCAN_LIMIT,
        detect_source_lang(path.as_std_path()),
    )
}

#[cfg(test)]
fn stream_present_indices_from(
    acs: &[(usize, aho_corasick::AhoCorasick)],
    symbol_names: &[String],
    reader: impl std::io::Read,
    chunk_size: usize,
    limit: u64,
    lang: Option<LangId>,
) -> Option<Vec<usize>> {
    stream_present_indices_cached(
        acs,
        symbol_names,
        &NameSpellings::default(),
        reader,
        chunk_size,
        limit,
        lang,
    )
}

/// `stream_present_indices` の本体。`reader` を `chunk_size` ずつ読み、AC の事前フィルタと
/// 同じ判定をする。チャンクの境界をまたぐ出現を落とさないよう、前のチャンクの末尾
/// (パターンの最大長 - 1 バイト) を重ねて検索する。`limit` を超えて読んだら `None`。
fn stream_present_indices_cached(
    acs: &[(usize, aho_corasick::AhoCorasick)],
    symbol_names: &[String],
    spellings: &NameSpellings,
    mut reader: impl std::io::Read,
    chunk_size: usize,
    limit: u64,
    lang: Option<LangId>,
) -> Option<Vec<usize>> {
    if !spellings.candidates(LangId::Rust, symbol_names).is_empty()
        || matches!(
            lang,
            Some(LangId::Javascript | LangId::Typescript | LangId::Tsx)
        ) && !spellings
            .candidates(LangId::Javascript, symbol_names)
            .is_empty()
    {
        return Some((0..symbol_names.len()).collect());
    }
    let overlap = *spellings.stream_overlap.get_or_init(|| {
        symbol_names
            .iter()
            .map(|name| identifier_prefilter_pattern(name).len())
            .max()
            .unwrap_or(0)
            .saturating_sub(1)
            .max(8)
    });
    let num = symbol_names.len();
    let mut present: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut buf: Vec<u8> = Vec::with_capacity(chunk_size + overlap);
    let mut chunk = vec![0u8; chunk_size.max(1)];
    let mut total: u64 = 0;
    let mut format_seen = false;
    let mut escape_seen = false;
    loop {
        let read = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        total += read as u64;
        if total > limit {
            return None;
        }
        if !chunk[..read].is_ascii() {
            return Some((0..num).collect());
        }
        buf.extend_from_slice(&chunk[..read]);
        format_seen |= definition::rust_format::has_format_marker(&buf);
        escape_seen |= definition::rust_format::has_escape_marker(&buf);
        // 復号後の名前は任意の数のチャンクをまたぐので、候補を絞れない。
        if (format_seen && escape_seen) || has_js_identifier_escape(lang, &buf) {
            return Some((0..num).collect());
        }
        present.extend(ac_present_indices_multi(acs, &buf, num));
        if present.len() == num {
            break;
        }
        // 次のチャンクと連結して境界をまたぐ出現を拾えるよう、末尾だけを残す。
        let keep = overlap.min(buf.len());
        buf.drain(..buf.len() - keep);
    }
    let mut present: Vec<usize> = present.into_iter().collect();
    present.sort_unstable();
    Some(present)
}

/// visitor callback 版の per-file ref 走査。
///
/// `SymbolReference` を 1 件も生成せず、identifier にヒットした瞬間に `visitor.on_ref`
/// を直接呼ぶため、per-file の `Vec<Vec<SymbolReference>>` に起因する heap 確保を完全に
/// 廃止できる。呼び出し側（impact streaming Pass）で filter + intern まで一気に処理する。
pub(crate) fn visit_refs_and_defs_in_file_cb<V: RefVisitor>(
    symbol_names: &[String],
    ac: &aho_corasick::AhoCorasick,
    path: &camino::Utf8Path,
    visitor: &mut V,
) -> Result<(), String> {
    let source = parser::read_file(path).map_err(|_| read_failure_cause(path.as_std_path()))?;
    visit_refs_and_defs_in_source_cb(symbol_names, ac, path, &source, visitor)
        .map_err(|_| PARSE_FAILURE_CAUSE.to_owned())
}

pub(crate) fn visit_refs_and_defs_in_source_cb<V: RefVisitor>(
    symbol_names: &[String],
    ac: &aho_corasick::AhoCorasick,
    path: &camino::Utf8Path,
    source: &parser::SourceBuf,
    visitor: &mut V,
) -> Result<()> {
    let num = symbol_names.len();
    let mut present_indices = ac_present_indices(ac, source.as_bytes(), num);
    NameSpellings::default().extend_normalized_candidates(
        path,
        source.as_bytes(),
        symbol_names,
        &mut present_indices,
    );
    visitor.begin(&present_indices, source.as_bytes());
    present_indices.retain(|&index| visitor.wants(index));
    let alias_scan =
        LangId::from_path(path).is_ok_and(|lang| visitor.needs_alias_scan(lang, source.as_bytes()));
    if present_indices.is_empty() && !alias_scan {
        return Ok(());
    }

    let (tree, lang_id) = parser::parse_file(path, source)?;
    let root = tree.root_node();
    if alias_scan {
        visitor.on_tree(root, source.as_bytes());
        if present_indices.is_empty() {
            visitor.finish_tree(root, source.as_bytes(), lang_id);
            return Ok(());
        }
    }
    let definition_kinds = definition_node_kinds(lang_id);

    let name_index = build_name_index(lang_id, symbol_names, &present_indices);

    let matcher = IndexedMatcher {
        name_index: &name_index,
    };
    let mut sink = VisitorAdapter { visitor };
    run_ref_walk(root, source, lang_id, definition_kinds, &matcher, &mut sink);
    visitor.finish_tree(root, source.as_bytes(), lang_id);
    Ok(())
}

/// 単一ファイル内で複数シンボルの参照を index ベースの Vec に格納する。
/// find_references_batch の fold/reduce から呼ばれる。
#[cfg(test)]
pub(crate) fn find_refs_batch_in_file_indexed<const OCCURRENCES: bool>(
    symbol_names: &[String],
    acs: &[(usize, aho_corasick::AhoCorasick)],
    path: &camino::Utf8Path,
) -> Result<Vec<Vec<SymbolReference>>> {
    find_refs_batch_with_syntax_status::<OCCURRENCES>(
        symbol_names,
        acs,
        &NameSpellings::default(),
        path,
        &parser::read_file(path)?,
        None,
    )
    .map(|(buckets, _)| {
        buckets
            .into_ordered(symbol_names.len(), None)
            .into_iter()
            .map(|bucket| bucket.references)
            .collect()
    })
}

fn find_refs_batch_with_syntax_status<const OCCURRENCES: bool>(
    symbol_names: &[String],
    acs: &[(usize, aho_corasick::AhoCorasick)],
    spellings: &NameSpellings,
    path: &camino::Utf8Path,
    buffer: &[u8],
    limit: Option<usize>,
) -> Result<(BatchBuckets, bool)> {
    let num = symbol_names.len();
    let source = search_source::<OCCURRENCES>(buffer);

    // マルチパターン事前フィルタ (AC は ASCII CI で構築済、超集合フィルタ)
    let mut present_indices = ac_present_indices_multi(acs, source, num);
    spellings.extend_normalized_candidates(path, source, symbol_names, &mut present_indices);
    if present_indices.is_empty() {
        return Ok((BatchBuckets::Empty, false));
    }

    // lexer-only 言語は parse_file を呼ばず lexer 経路で identifier 列挙する。
    if let Ok(lang) = LangId::from_path(path)
        && let crate::language::DetectedLang::LexerOnly(lexer_lang) = lang.detected()
    {
        return Ok((
            find_refs_batch_via_lexer(
                symbol_names,
                &present_indices,
                source,
                path,
                lexer_lang,
                limit,
            ),
            false,
        ));
    }

    let (tree, lang_id) = parser::parse_file(path, source)?;
    let root = tree.root_node();
    // 言語別に照合ドメイン別の index を構築する (Xojo は case 折りたたみ、PHP は
    // 関数/メソッド/クラス系の case-insensitive 参照用に folded map を別途持つ)。
    let result = collect_refs_in_tree::<OCCURRENCES>(
        symbol_names,
        &present_indices,
        root,
        source,
        lang_id,
        path,
        limit,
    );
    Ok((result, root.has_error()))
}

/// 件数集計のためにファイルを開く (64KB 超は mmap で、開いただけではページに触れない)。
///
/// 開けなければ件数の代わりに [`FileRefCount::Uncounted`] を返す (呼び出し側で dead の断定を
/// 控えるため、黙って 0 件にしない)。
fn open_for_count<'p>(
    symbol_names: &[String],
    acs: &[(usize, aho_corasick::AhoCorasick)],
    spellings: &NameSpellings,
    path: &'p Path,
) -> std::result::Result<(&'p camino::Utf8Path, parser::SourceBuf), FileRefCount> {
    // UTF-8 でないパスは開けない。中身を確かめられないので全部の名前を参照しうる。
    let Some(utf8) = camino::Utf8Path::from_path(path) else {
        return Err(FileRefCount::Uncounted {
            cause: "the path is not valid UTF-8".to_string(),
            read_error: true,
            possible_names: None,
        });
    };
    parser::read_file(utf8)
        .map(|source| (utf8, source))
        // 上限超過なら中身をストリームで走査して、参照しうる名前を絞る。
        .map_err(|_| FileRefCount::Uncounted {
            cause: read_failure_cause(path),
            read_error: true,
            possible_names: stream_present_indices(acs, symbol_names, spellings, utf8),
        })
}

/// 単一ファイル内の非 Definition 参照件数をカウントする（SymbolReference を確保しない）。
#[cfg(test)]
fn count_refs_in_file(
    symbol_names: &[String],
    acs: &[(usize, aho_corasick::AhoCorasick)],
    path: &camino::Utf8Path,
) -> std::result::Result<Vec<usize>, String> {
    let spellings = NameSpellings::default();
    let result = match open_for_count(symbol_names, acs, &spellings, path.as_std_path()) {
        Ok((path, source)) => {
            count_refs_in_source(symbol_names, acs, &spellings, path, &source, None)
        }
        Err(uncounted) => uncounted,
    };
    match result {
        FileRefCount::Counted(counts, _) => {
            let mut result = vec![0; symbol_names.len()];
            for (ix, count) in counts {
                result[ix] = count.production + count.tests;
            }
            Ok(result)
        }
        FileRefCount::Uncounted { cause, .. } => Err(cause),
    }
}

/// 開いたソースの非 Definition 参照件数をカウントする。構文解析に失敗したら件数の代わりに
/// [`FileRefCount::Uncounted`] を返す。
fn count_refs_in_source(
    symbol_names: &[String],
    acs: &[(usize, aho_corasick::AhoCorasick)],
    spellings: &NameSpellings,
    path: &camino::Utf8Path,
    source: &[u8],
    position_root: Option<&Path>,
) -> FileRefCount {
    let num = symbol_names.len();
    let mut present_indices = ac_present_indices_multi(acs, source, num);
    spellings.extend_normalized_candidates(path, source, symbol_names, &mut present_indices);
    if present_indices.is_empty() {
        return FileRefCount::Counted(Default::default(), None);
    }

    // lexer-only 言語 (現状 Xojo) は tree-sitter parse を持たないため、lexer 経路で
    // 非定義参照のみカウントする。dispatch が漏れると `parse_file` が
    // `UNSUPPORTED_LANGUAGE` を返して `?` でエラーになり、AC で hit していた count が
    // 0 になって dead-code 誤検出の温床になる (GitLab #9 で報告された Xojo の大量誤検出
    // の根本原因)。
    if let Ok(lang) = LangId::from_path(path)
        && let crate::language::DetectedLang::LexerOnly(lexer_lang) = lang.detected()
    {
        return FileRefCount::Counted(
            count_refs_in_file_via_lexer(symbol_names, &present_indices, source, lexer_lang),
            position_root.map(|_| present_indices.into_iter().collect()),
        );
    }

    let (tree, lang_id) = match parser::parse_file(path, source) {
        Ok(parsed) => parsed,
        Err(_) => {
            // 名前の出現は分かっているので、参照しうる名前はそれに絞れる。
            let mut possible: Vec<usize> = present_indices.into_iter().collect();
            possible.sort_unstable();
            return FileRefCount::Uncounted {
                cause: PARSE_FAILURE_CAUSE.to_string(),
                read_error: false,
                possible_names: Some(possible),
            };
        }
    };
    let root = tree.root_node();
    let definition_kinds = definition_node_kinds(lang_id);

    // 言語別に照合ドメイン別の index を構築 (Xojo は case 折りたたみ、PHP は関数/メソッド/
    // クラス系の case-insensitive 参照用に folded map を別途持つ)。
    let name_index = build_name_index(lang_id, symbol_names, &present_indices);

    let file: Option<std::sync::Arc<str>> = position_root.map(|root| {
        let path = path.as_std_path();
        crate::git_support::normalize_workspace_separators(
            &path.strip_prefix(root).unwrap_or(path).to_string_lossy(),
        )
        .into()
    });
    let mut counts = std::collections::HashMap::<usize, NameCount>::new();
    let matcher = IndexedMatcher {
        name_index: &name_index,
    };
    let mut sink = PositionSink {
        callback: &mut |ix: usize, line: usize, column: usize, inline: bool| {
            let count = counts.entry(ix).or_default();
            if inline {
                count.tests += 1;
            } else {
                count.production += 1;
            }
            if let Some(file) = &file {
                count.keep_site(file, line, column, inline);
            }
        },
    };
    run_ref_walk(root, source, lang_id, definition_kinds, &matcher, &mut sink);
    let incomplete = (position_root.is_some() && root.has_error())
        .then(|| present_indices.into_iter().collect());
    FileRefCount::Counted(counts, incomplete)
}

#[cfg(test)]
mod batch_scan_tests {
    use super::*;

    #[test]
    fn batch_uses_only_hit_indices_and_preserves_dense_results() {
        use super::batch::BucketStore;

        let names = ["foo", "bar", "baz", "foo", "zig", "rare"].map(str::to_owned);
        let acs = build_batch_acs_for::<true>(&names).unwrap();
        let spellings = NameSpellings::default();
        let scan = |path: &str, source: &[u8]| {
            find_refs_batch_with_syntax_status::<true>(
                &names,
                &acs,
                &spellings,
                camino::Utf8Path::new(path),
                source,
                None,
            )
            .unwrap()
            .0
        };
        assert!(matches!(scan("main.py", b"pass\n"), BatchBuckets::Empty));
        let sparse = scan("main.py", b"rare()\n");
        assert!(
            matches!(&sparse,BatchBuckets::Sparse { hits, .. } if hits.len()==1 && hits.contains_key(&5))
        );
        let mut all = scan("main.py", b"foo(); bar(); baz(); zig(); rare()\n");
        assert!(matches!(&all, BatchBuckets::Dense(_)));
        all.merge(sparse);
        assert_eq!(all.bucket(5).references.len(), 2);
        assert_eq!(all.bucket(0).references.len(), 1);
        assert_eq!(all.bucket(3).references.len(), 1);

        let php = scan("caller.php", b"<?php FoO();").into_ordered(names.len(), None);
        assert_eq!(php[0].references.len(), 1);
        assert_eq!(php[3].references.len(), 1);
        let js = scan("caller.js", br"\u0066oo();").into_ordered(names.len(), None);
        assert_eq!(js[0].references.len(), 1);
        assert_eq!(js[3].references.len(), 1);
    }

    #[test]
    fn normalization_candidates_are_cached_by_spelling_rule() {
        let names = ["cafe\u{301}", r"\u0066oo", "café", "plain"].map(str::to_owned);
        let cache = NameSpellings::default();
        assert!(cache.candidates(LangId::Python, &names).is_empty());
        assert!(cache.rust.get().is_none() && cache.javascript.get().is_none());
        let rust = cache.candidates(LangId::Rust, &names);
        assert_eq!(rust, [0]);
        assert!(std::ptr::eq(rust, cache.candidates(LangId::Rust, &names)));
        let escaped = cache.candidates(LangId::Javascript, &names);
        assert_eq!(escaped, [1]);
        for lang in [LangId::Javascript, LangId::Typescript, LangId::Tsx] {
            assert!(std::ptr::eq(escaped, cache.candidates(lang, &names)));
        }
    }
}
