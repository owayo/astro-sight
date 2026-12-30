//! Pass 2: per-file streaming 収集 (fold/reduce) の実装。
//!
//! `stream_caller_maps` が tree-sitter parse を 1 回だけ実行し、
//! `ImpactCollector`（`refs::RefVisitor` 実装）で Definition 集合と References を同時に集め、
//! その場で `TypedCallerMap` にフィルタ適用して流す。worker local state は `CHUNK_SIZE` 件
//! ずつに区切って rayon fold/reduce で処理し、各 chunk の終了時に global accumulator へ
//! merge → chunk state を drop することで RSS ピークを抑える。
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::Path;

use anyhow::Result;
use lru::LruCache;

use crate::engine::refs;
use crate::language::LangId;
use crate::models::truncation::TruncationInfo;

use super::collector::{ImpactCollector, WorkerState};
use super::ts_barrels::TsBarrelIndex;
use super::types::{StringPool, SymEntries, TypedCallerMap, new_typed_caller_map};
use super::{FileContext, TARGET_FILE_CACHE_SIZE, ci_key};

/// 1 チャンクの処理単位。大規模リポジトリで worker local state が肥大化するのを防ぐため、
/// ファイルを `CHUNK_SIZE` 件ずつに区切り、各チャンクの fold/reduce が終わったら
/// ただちに global accumulator に merge して chunk local state を drop する。
/// 128 は「chunk 中の一時データ + reduce 2x でも数百 MB 以内」を狙った保守的な値。
const CHUNK_SIZE: usize = 128;

/// impact (context / impact / review) の cross-file 参照検索でデフォルトで除外する
/// ディレクトリ名。
///
/// 二系統:
/// - **vendor 系** (vendor / node_modules / bower_components / .venv / venv / .tox /
///   Pods / Carthage): サードパーティ依存。ユーザーコード変更が vendor 内に影響する
///   ことはほぼ無く (依存方向は逆向き)、同名メソッド (`new` / `update` 等) で
///   万件単位の偽陽性を生む。
/// - **build artifact 系** (target / build / dist / out / .build / DerivedData /
///   bin / obj / coverage / .next / .nuxt / .svelte-kit / .turbo / CMakeFiles):
///   生成物。`.gitignore` に入っているのが普通だが、明示除外しておくことで
///   `.gitignore` を持たないチェックアウトや CI 一時ディレクトリでも安全に動作する。
///   `bin` のうち Cargo パッケージの `src/bin/` はバイナリターゲットのソースなので除外しない
///   (`is_excluded_bin_path`)。
///
/// 解除する場合は `ASTRO_SIGHT_INCLUDE_VENDOR_FOR_IMPACT=1` を設定する
/// (環境変数名は v26.5.115 互換のため変更しない。新規 build artifact 除外も同じ
/// フラグで一括解除される)。`.gitignore` / hidden file の除外は本リストとは別系統で
/// 引き続き有効。生成物 (ヘッダーの生成宣言などで判定したファイル) は除外せず、
/// 呼び出し元として探す (`FileScanOptions::IMPACT_CALLERS`)。
const IMPACT_DEFAULT_EXCLUDED_DIRS: &[&str] = &[
    // vendor / package manager trees
    "vendor",
    "node_modules",
    "bower_components",
    ".venv",
    "venv",
    ".tox",
    "Pods",
    "Carthage",
    // build artifacts
    "target",
    "build",
    "dist",
    "out",
    ".build",
    "DerivedData",
    "bin",
    "obj",
    "coverage",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    "CMakeFiles",
];

pub(super) struct StreamCallerMaps {
    pub(super) truncations: Vec<TruncationInfo>,
    pub(super) implementations: Vec<crate::models::review::ImplementationCheck>,
    pub(super) ts_alias_references: std::collections::HashSet<(String, String)>,
    pub(super) caller_maps: Vec<TypedCallerMap>,
    pub(super) low_caller_maps: Vec<TypedCallerMap>,
    pub(super) informational_caller_maps: Vec<TypedCallerMap>,
    pub(super) string_pool: StringPool,
    /// 消した宣言の名前が残ったファイル。
    pub(super) removed_uses: Vec<super::removed::FileUses>,
    pub(super) rejected_calls: Vec<super::stale_calls::RejectedCall>,
    pub(super) narrowed_uses: Vec<super::narrowed::FileUses>,
}

/// Pass 2 の走査で使う sym_ix ベースの索引 2 本。どちらも入力から純粋に導出される。
struct SymIndexes {
    /// sym_ix → そのシンボルを cross-file 検索対象に含めた FileContext の index 列。
    sym_to_fc: Vec<Vec<u32>>,
    /// FileContext ごとの、sym_ix → 親型の sym_ix (method のみ、参照ファイルの型名照合用)。
    method_parents: Vec<HashMap<u32, usize>>,
    /// method の所有型の sym_ix。変更元の言語や場所で絞らずに探す名前。
    owner_names: HashSet<usize>,
}

/// Pass 2 の走査開始前に 1 度だけ用意する構築物。いずれか 1 つでも構築に失敗したら
/// 走査自体を行わず、エラーを呼び出し側へ返す。
struct Pass2Scan {
    ac: aho_corasick::AhoCorasick,
    files: Vec<std::path::PathBuf>,
    extra_writer_paths: Vec<String>,
    pool: rayon::ThreadPool,
}

pub(super) struct Pass2Evidence<'a, 'diff> {
    pub(super) contracts: &'a [super::contracts::Change],
    pub(super) options: &'a crate::models::impact::ContextAnalysisOptions,
    pub(super) reexport_moves: &'a super::reexport_move::ReexportMoveIndex,
    pub(super) cargo_graph_enabled: bool,
    pub(super) java_constructors: &'a super::java_constructors::Changes,
    pub(super) constructors: Vec<super::constructors::Change>,
    pub(super) narrowed: &'a [super::narrowed::Member],
    pub(super) removals: &'a super::removed::Removals,
    pub(super) swift_targets: super::swift_targets::Targets<'a>,
    pub(super) rust_project: super::rust_path_owner::RustPathOwnerProjectProof,
    pub(super) analysis: &'a crate::engine::diff::DiffAnalysis<'diff>,
}

/// Pass 2 の入力 `file_contexts` が全て case-insensitive 言語 (Xojo 等) かを判定する。
///
/// **`diff_files_all_case_insensitive` (mod.rs / commands.rs) とは意図的に入力集合が
/// 異なる**: `file_contexts` は Pass 1 の「ファイル存在 / ワークスペース境界 /
/// parse 成功」フィルタを通過した diff エントリだけを含むため、mod.rs の事前判定が
/// skip しなかった diff でも Pass 2 ではここで skip し得る (多層防御)。
/// 「重複だから」と `diff_files_all_case_insensitive` に統合してはいけない。
fn all_file_contexts_case_insensitive(file_contexts: &[FileContext]) -> bool {
    !file_contexts.is_empty()
        && file_contexts
            .iter()
            .all(|fc| fc.lang_id.is_case_insensitive())
}

/// `sym_to_fc` / `method_parents` を構築する。
///
/// `sym_to_fc` は per-file の `cross_file_symbol_keys` だけを信頼して構築する。
///
/// 重要: グローバルな `included_symbols` を contains 判定に使ってはいけない。
/// 同名シンボル (例: 異なる class の `new`) が複数ファイルにある場合、
/// 「modified の Factory.php は include / added の Id.php は exclude」のような
/// per-file 判定の差異が、global set の OR 判定で潰されてしまう。
/// 詳しくは `FileContext::cross_file_symbol_keys` の docstring を参照。
fn build_sym_indexes(
    file_contexts: &[FileContext],
    sym_ix: &HashMap<String, usize>,
    n_sym: usize,
) -> SymIndexes {
    let mut sym_to_fc: Vec<Vec<u32>> = vec![Vec::new(); n_sym];
    for (fc_ix, ctx) in file_contexts.iter().enumerate() {
        for sym in &ctx.affected {
            let sym_key = ci_key(ctx.lang_id, &sym.name);
            if !ctx.cross_file_symbol_keys.contains(&sym_key) {
                continue;
            }
            if let Some(&ix) = sym_ix.get(&sym_key) {
                sym_to_fc[ix].push(fc_ix as u32);
            }
        }
    }

    let method_parents = file_contexts
        .iter()
        .map(|ctx| {
            ctx.method_parent_types
                .iter()
                .filter_map(|(name, parent)| {
                    Some((*sym_ix.get(name)? as u32, *sym_ix.get(parent)?))
                })
                .collect()
        })
        .collect();
    let owner_names = file_contexts
        .iter()
        .flat_map(|ctx| ctx.method_parent_types.values().chain(ctx.reach.owners()))
        .filter_map(|owner| sym_ix.get(owner).copied())
        .collect();

    SymIndexes {
        sym_to_fc,
        method_parents,
        owner_names,
    }
}

/// AC 事前フィルタ / 走査対象ファイル / rayon pool を構築する。
///
/// どれか 1 つでも失敗したらエラーを返す (fail-closed)。構築の失敗は「呼び出し元が無い」
/// 証拠ではないので、空結果として続けると `impact --hook` が未解決の呼び出し元を黙って
/// 通してしまう (読めないディレクトリが 1 つあるだけで exit 0 になっていた)。
/// `refs` / `dead-code` と同じく、走査のエラー (権限・不正な除外 glob 等) はそのまま返す。
fn prepare_scan<'a>(
    all_symbol_names: &[String],
    dir: &Path,
    options: &crate::models::impact::ContextAnalysisOptions,
    extra_writers: impl Iterator<Item = &'a str>,
) -> Result<Pass2Scan> {
    let ac = refs::build_ac_case_insensitive(all_symbol_names)?;

    // vendor / node_modules / build artifact 等を impact のデフォルト除外にする。
    // 同名メソッドが大量にある 3rd-party 依存や生成物を含めると cross-file 参照が
    // 万件単位で偽陽性を生む (実測: Laravel/DDD 系で `new` 3,148 件のうち
    // 大半が vendor)。`ASTRO_SIGHT_INCLUDE_VENDOR_FOR_IMPACT=1` で再取込可能。
    //
    // ユーザー指定の `options.exclude_dirs` / `options.exclude_globs` は
    // デフォルト除外に **追加** で適用される (`INCLUDE_VENDOR=1` 時はデフォルトだけ
    // 解除され、ユーザー指定は引き続き効く)。
    let mut excluded_dirs: Vec<&str> = if impact_include_vendor() {
        Vec::new()
    } else {
        IMPACT_DEFAULT_EXCLUDED_DIRS.to_vec()
    };
    // 既定の `bin` 除外は Cargo パッケージの `src/bin/` (バイナリターゲットのソース) を
    // 巻き込むため、セグメント一致から外して後段で判定する (`is_excluded_bin_path`)。
    // 利用者が `--exclude-dir bin` を明示した場合は従来どおり全 `bin` を除外する。
    let cargo_aware_bin_exclusion =
        excluded_dirs.contains(&"bin") && !options.exclude_dirs.iter().any(|d| d == "bin");
    if cargo_aware_bin_exclusion {
        excluded_dirs.retain(|d| *d != "bin");
    }
    excluded_dirs.extend(options.exclude_dirs.iter().map(String::as_str));
    excluded_dirs.sort_unstable();
    excluded_dirs.dedup();
    let excluded_globs: Vec<&str> = options.exclude_globs.iter().map(String::as_str).collect();
    // 生成物も呼び出し元として探す (`FileScanOptions::IMPACT_CALLERS`)。
    let mut files = refs::collect_files_scan_with_excludes(
        dir,
        None,
        &excluded_dirs,
        &excluded_globs,
        refs::FileScanOptions::IMPACT_CALLERS,
    )?
    .files;
    if cargo_aware_bin_exclusion {
        let mut cargo_package_roots: HashMap<std::path::PathBuf, bool> = HashMap::new();
        files.retain(|path| {
            let rel = path.strip_prefix(dir).unwrap_or(path);
            !is_excluded_bin_path(rel, dir, &mut cargo_package_roots)
        });
    }

    // 削除済み、または index だけにある書き込み元にも同じ探索範囲を適用する。
    let overrides = refs::scan_overrides(dir, None, &excluded_globs)?;
    let mut roots = HashMap::new();
    let extra_writer_paths = extra_writers
        .filter(|raw| {
            let p = Path::new(raw);
            super::is_safe_diff_path(raw)
                && !p
                    .components()
                    .any(|c| c.as_os_str().to_str().is_none_or(|s| s.starts_with('.')))
                && !refs::path_has_excluded_segment(p, &excluded_dirs)
                && !(cargo_aware_bin_exclusion && is_excluded_bin_path(p, dir, &mut roots))
                && !overrides
                    .as_ref()
                    .is_some_and(|o| o.matched(dir.join(p), false).is_ignore())
        })
        .map(str::to_owned)
        .collect();

    // rayon fold/reduce は worker local 集約 + reduce acc 併存でピーク RSS が 2x まで
    // 膨らむため、デフォルトは 1 worker (= fold バケット 1 個、ピーク 2x も小さい) とする。
    // 並列性を使いたい CI 環境などでは `ASTRO_SIGHT_IMPACT_WORKERS` で上書きできる。
    let pool = rayon::ThreadPoolBuilder::new()
        .stack_size(crate::engine::WORKER_STACK_SIZE)
        .num_threads(impact_worker_count())
        .build()
        .map_err(|e| anyhow::anyhow!("Failed to build impact worker pool: {e}"))?;

    Ok(Pass2Scan {
        ac,
        files,
        extra_writer_paths,
        pool,
    })
}

/// 既定の除外リストの `bin` に当たるか (パスのどこかに `bin` セグメントがあるか)。
///
/// ただし Cargo パッケージの `src/bin/` (直上が `src` で、その親に `Cargo.toml` がある) は
/// バイナリターゲットのソースディレクトリ (Cargo の自動検出規約) でビルド成果物ではないので
/// 除外しない。`bin` を一律に除外すると `src/bin/*.rs` の呼び出し側が申告なしで落ち、
/// refs / dead-code では数えられるのに impact だけ見逃す状態になっていた。
/// `Cargo.toml` の有無は `cargo_package_roots` にパッケージルートごとにキャッシュする。
/// staged の snapshot が書き出さなかった symlink のために、実際の checkout と有無が違いうる
/// `Cargo.toml` はあるとみなし、除外しない (Issue #376)。
fn is_excluded_bin_path(
    rel: &Path,
    dir: &Path,
    cargo_package_roots: &mut HashMap<std::path::PathBuf, bool>,
) -> bool {
    let components: Vec<&std::ffi::OsStr> = rel.components().map(|c| c.as_os_str()).collect();
    components.iter().enumerate().any(|(i, name)| {
        if *name != "bin" {
            return false;
        }
        let is_cargo_src_bin = i >= 1 && components[i - 1] == "src" && {
            let package_root: std::path::PathBuf = components[..i - 1].iter().collect();
            *cargo_package_roots
                .entry(package_root)
                .or_insert_with_key(|root| {
                    let manifest = root.join("Cargo.toml");
                    crate::git_support::tree_view(dir).hides(&manifest)
                        || dir.join(manifest).is_file()
                })
        };
        !is_cargo_src_bin
    })
}

/// `TARGET_FILE_CACHE_SIZE` 上限の per-worker LRU キャッシュを作る。
fn new_target_file_cache<V>() -> LruCache<String, V> {
    LruCache::new(NonZeroUsize::new(TARGET_FILE_CACHE_SIZE).expect("cache size is non-zero"))
}

/// rayon fold の初期 worker local state。
fn new_worker_state(n_fc: usize, n_sym: usize) -> WorkerState {
    WorkerState {
        truncations: Vec::new(),
        local_maps: (0..n_fc).map(|_| new_typed_caller_map()).collect(),
        local_low_maps: (0..n_fc).map(|_| new_typed_caller_map()).collect(),
        local_informational_maps: (0..n_fc).map(|_| new_typed_caller_map()).collect(),
        local_unaffected_maps: (0..n_fc).map(|_| new_typed_caller_map()).collect(),
        rivals: Vec::new(),
        import_facts_cache: new_target_file_cache(),
        alias_sources: new_target_file_cache(),
        ref_hit: vec![false; n_sym],
        ref_events: Vec::new(),
        def_events: Vec::new(),
        removed_uses: Vec::new(),
        rejected_calls: Vec::new(),
        narrowed_uses: Vec::new(),
    }
}

/// `ASTRO_SIGHT_INCLUDE_VENDOR_FOR_IMPACT=1` のとき impact のデフォルト除外を解除する。
/// (環境変数名は v26.5.115 との後方互換のため `_VENDOR_` のままだが、build artifact
/// 除外も同じフラグで解除される。)
fn impact_include_vendor() -> bool {
    std::env::var("ASTRO_SIGHT_INCLUDE_VENDOR_FOR_IMPACT")
        .ok()
        .filter(|v| !v.is_empty() && v != "0")
        .is_some()
}

/// impact streaming Pass の並列度。デフォルトは 1 (= fold/reduce のピーク 2x を避けて
/// RSS を最小化)。CI 等で速度優先にしたい場合は `ASTRO_SIGHT_IMPACT_WORKERS` で上書きする。
fn impact_worker_count() -> usize {
    std::env::var("ASTRO_SIGHT_IMPACT_WORKERS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(1)
}

/// Pass 2: per-file で tree-sitter parse を 1 回実行し、Definition 集合と References を
/// 同時に集める。References は参照位置ごとのフィルタを per-file で
/// 適用し、その場で per-worker local の `TypedCallerMap` に流す。候補 Vec は保持しない。
///
/// worker local state の肥大化を抑えるため、ファイル群を `CHUNK_SIZE` 件ずつに区切って
/// rayon fold/reduce を動かし、chunk 終了時に global accumulator へ merge → chunk state を
/// drop する。これにより次の chunk 開始時には前回の chunk local は解放済みとなる。
pub(super) fn stream_caller_maps(
    file_contexts: &mut [FileContext],
    all_symbol_names: &[String],
    sym_ix: &HashMap<String, usize>,
    dir: &Path,
    evidence: Pass2Evidence<'_, '_>,
) -> Result<StreamCallerMaps> {
    let Pass2Evidence {
        contracts,
        options,
        reexport_moves,
        cargo_graph_enabled,
        java_constructors,
        constructors,
        narrowed,
        removals,
        swift_targets,
        rust_project: mut rust_path_owner_project,
        analysis,
    } = evidence;
    let rust_diff_files = analysis.files();
    let rust_diff_input = analysis.input();
    let n_sym = all_symbol_names.len();
    let n_fc = file_contexts.len();

    // CI 言語 skip で解析を打ち切るときに返す空結果。
    let empty_result = || StreamCallerMaps {
        truncations: Vec::new(),
        implementations: Vec::new(),
        ts_alias_references: Default::default(),
        caller_maps: (0..n_fc).map(|_| new_typed_caller_map()).collect(),
        low_caller_maps: (0..n_fc).map(|_| new_typed_caller_map()).collect(),
        informational_caller_maps: (0..n_fc).map(|_| new_typed_caller_map()).collect(),
        string_pool: StringPool::new(),
        removed_uses: Vec::new(),
        rejected_calls: Vec::new(),
        narrowed_uses: Vec::new(),
    };

    // case-insensitive 言語 (Xojo 等) のみで構成された diff では cross-file 解析を
    // skip する。
    //
    // v26.5 まで: tree-sitter-xojo の parse_file が 1GB/秒で OOM するため CI 言語 diff
    // を skip する load-bearing fix だった。
    //
    // v26.6 以降: tree-sitter-xojo を削除し Xojo は lexer-only に移行。OOM リスクは
    // 完全に排除された。ただし以下の理由から cross-file 解析は **依然として skip** する:
    // (1) CI 言語の `Foo`/`foo`/`FOO` 同一視 + Xojo 系プロジェクトでの汎用名 (`e`/`row`/
    //     `setting` 等) の多用により、同名シンボルの per-reference fanout でノイズが
    //     大量発生し実用精度が出ない。
    // (2) lexer-only 言語の symbols/refs は PR3 で復活したが、impact 解析 (Pass2/Pass3)
    //     の lexer 経路は別途設計が必要 (将来の PR)。
    //
    // `ASTRO_SIGHT_FORCE_CI_LANG_IMPACT=1` で従来挙動に戻せる (デバッグ用)。
    let all_ci = all_file_contexts_case_insensitive(file_contexts);
    let force = std::env::var("ASTRO_SIGHT_FORCE_CI_LANG_IMPACT")
        .ok()
        .as_deref()
        == Some("1");
    crate::commands::log_phase(
        &format!(
            "context.pass2.ci_skip all_ci={all_ci} force={force} fc_langs={:?}",
            file_contexts
                .iter()
                .map(|fc| fc.lang_id)
                .collect::<Vec<_>>()
        ),
        "info",
        0,
    );
    if all_ci && !force {
        crate::commands::log_phase("context.pass2.ci_skip", "applied", 0);
        return Ok(empty_result());
    }

    let SymIndexes {
        sym_to_fc,
        method_parents,
        mut owner_names,
    } = build_sym_indexes(file_contexts, sym_ix, n_sym);
    // Java のコンストラクターの呼び出しも、クラスの名前のあるファイルを読んで探す。
    owner_names.extend(
        java_constructors
            .keys()
            .filter_map(|class| sym_ix.get(class).copied()),
    );

    let objects = file_contexts
        .iter()
        .any(|c| !c.object_member_changes.is_empty());
    let has_ts_changes = file_contexts
        .iter()
        .any(|ctx| super::import_facts::lang_is_ts_family(ctx.lang_id));
    let mut index_modules = ((objects || has_ts_changes)
        && options.new_side == crate::models::impact::DiffNewSide::Index)
        .then(|| TsBarrelIndex::from_index(dir))
        .transpose()?;
    let extra_writers = rust_diff_files
        .iter()
        .filter(|f| objects && f.new_path == "/dev/null")
        .map(|f| f.old_path.as_str())
        .chain(
            index_modules
                .iter()
                .flat_map(|index| index.snapshot_paths())
                .filter(|p| !dir.join(p).is_file()),
        );
    let Pass2Scan {
        ac,
        mut files,
        pool: rayon_pool,
        extra_writer_paths,
    } = prepare_scan(all_symbol_names, dir, options, extra_writers)?;
    let implementations = super::contracts::check(dir, &files, options.new_side, contracts);
    let mut ts_barrels = if options.new_side == crate::models::impact::DiffNewSide::WorkingTree {
        TsBarrelIndex::build(dir, &files, file_contexts)
    } else {
        TsBarrelIndex::default()
    };
    index_modules
        .as_mut()
        .unwrap_or(&mut ts_barrels)
        .index_changes(file_contexts);
    super::object_members::project::check(
        dir,
        (&files, &extra_writer_paths),
        file_contexts,
        &ts_barrels,
        index_modules.as_ref(),
        options.new_side,
        (analysis.sections(), rust_diff_files),
    );
    if let Some(index) = &index_modules {
        files.extend(
            extra_writer_paths
                .iter()
                .filter(|p| !index.omits_index_path(p))
                .map(|p| dir.join(p))
                .filter(|p| {
                    camino::Utf8Path::from_path(p).is_some_and(|p| {
                        LangId::from_path(p).is_ok_and(super::import_facts::lang_is_ts_family)
                    })
                }),
        );
        files.sort_unstable();
        files.dedup();
    }

    // 全 chunk を通して 1 つの StringPool を共有する。workers=1 なら lock 競合は発生しない。
    let string_pool = std::sync::Mutex::new(StringPool::new());
    let python_import_cache = super::python_imports::PythonImportCache::new(
        dir,
        &files,
        rust_diff_files
            .iter()
            .flat_map(|file| [file.old_path.as_str(), file.new_path.as_str()]),
    );
    let mut nominal = HashMap::new();
    let mut constant_names = HashMap::new();
    for ctx in file_contexts
        .iter()
        .filter(|ctx| ctx.lang_id == LangId::Rust)
    {
        let private_structs: std::collections::HashSet<_> = ctx
            .affected
            .iter()
            .filter(|s| s.kind == "struct" && ctx.rust_private_root_names.contains(&s.name))
            .map(|s| s.name.as_str())
            .collect();
        for symbol in &ctx.affected {
            let constant = symbol.kind == "constant"
                && symbol.change_type == "modified"
                && !ctx.rust_kind_changes.contains(&symbol.name);
            *constant_names
                .entry(ci_key(LangId::Rust, &symbol.name))
                .or_insert(true) &= constant;
            // impl の所有型は同名の構造体と同じ宣言を指す。
            let matches = (matches!(symbol.kind.as_str(), "enum" | "struct" | "union")
                || symbol.kind == "impl" && private_structs.contains(symbol.name.as_str()))
                && !ctx.rust_kind_changes.contains(&symbol.name);
            *nominal.entry(symbol.name.as_str()).or_insert(true) &= matches;
        }
    }
    let rust_nominal_names: std::collections::HashSet<_> = nominal
        .into_iter()
        .filter_map(|(name, matches)| matches.then_some(name))
        .collect();
    let rust_constant_names = constant_names
        .into_iter()
        .filter_map(|(name, constant)| constant.then_some(name))
        .collect();
    if options.new_side == crate::models::impact::DiffNewSide::Index
        && (!rust_nominal_names.is_empty()
            || file_contexts.iter().any(|ctx| {
                !ctx.rust_function_names.is_empty() && !ctx.sig_changes.is_empty()
                    || !ctx.rust_free_function_names.is_empty()
                    || !ctx.rust_super_functions.is_empty()
                    || !ctx.rust_private_method_owners.is_empty()
                    || !ctx.rust_private_root_functions.is_empty()
                    || !ctx.rust_private_root_items.is_empty()
                    || ctx.rust_receiverless_associated_names.contains("new")
            }))
    {
        rust_path_owner_project.staged_binding_diff = Some(rust_diff_input.into());
    }
    for ctx in file_contexts
        .iter()
        .filter(|ctx| !ctx.rust_inherent_method_owners.is_empty())
    {
        rust_path_owner_project
            .alias_cache
            .track_method_source(dir, Path::new(&ctx.new_path));
    }
    let rust_owner_sources: Vec<_> = (0..n_fc).map(|_| Default::default()).collect();
    let rust_source_paths = file_contexts
        .iter()
        .map(|context| {
            (context.lang_id == crate::language::LangId::Rust)
                .then(|| dir.join(&context.new_path).canonicalize().ok())
                .flatten()
        })
        .collect::<Vec<_>>();
    let rust_cargo_reachability =
        super::rust_cargo_reachability::RustCargoReachability::new(dir, cargo_graph_enabled);
    let java_types = if options.new_side == crate::models::impact::DiffNewSide::WorkingTree {
        super::java_types::Project::build(dir, &files, file_contexts, rust_diff_input)
    } else {
        Default::default()
    };
    let c_includes = super::c_includes::IncludeIndex::new(&files);
    let has_hidden_names = |ctx: &FileContext| ctx.reach.has_hidden_names();
    let swift_targets = if file_contexts.iter().any(has_hidden_names) {
        let changed = file_contexts.iter().map(|ctx| ctx.new_path.clone());
        let swift = files
            .iter()
            .filter(|path| path.extension() == Some("swift".as_ref()));
        let swift = swift.filter_map(|path| path.strip_prefix(dir).ok()?.to_str());
        swift_targets
            .read_all(changed.chain(swift.map(crate::git_support::normalize_workspace_separators)))
    } else {
        Default::default()
    };
    let changed_paths = rust_diff_files
        .iter()
        .flat_map(|file| [file.old_path.as_str(), file.new_path.as_str()]);
    let constructors = super::constructors::Index::build(dir, &files, constructors, changed_paths);
    let extended_names: std::collections::HashSet<&str> = file_contexts
        .iter()
        .flat_map(|ctx| ctx.reach.extended().names())
        .map(String::as_str)
        .collect();
    let init_state = || new_worker_state(n_fc, n_sym);

    let mut global_maps: Vec<TypedCallerMap> = (0..n_fc).map(|_| new_typed_caller_map()).collect();
    let mut global_low_maps: Vec<TypedCallerMap> =
        (0..n_fc).map(|_| new_typed_caller_map()).collect();
    let mut global_informational_maps: Vec<TypedCallerMap> =
        (0..n_fc).map(|_| new_typed_caller_map()).collect();
    let mut unaffected_maps: Vec<TypedCallerMap> =
        (0..n_fc).map(|_| new_typed_caller_map()).collect();
    let mut rivals = std::collections::HashSet::new();
    let mut removed_uses = Vec::new();
    let mut rejected_calls = Vec::new();
    let mut narrowed_uses = Vec::new();
    let mut truncations = Vec::new();

    for chunk in files.chunks(CHUNK_SIZE) {
        let chunk_state = rayon_pool.install(|| {
            use rayon::prelude::*;
            chunk
                .par_iter()
                .fold(init_state, |mut state, path| {
                    let Some(path_str) = path.to_str() else {
                        let relative = path.strip_prefix(dir).unwrap_or(path).to_string_lossy();
                        state
                            .truncations
                            .push(TruncationInfo::impact_scan_incomplete(
                                &crate::git_support::normalize_workspace_separators(&relative),
                                "the path is not UTF-8",
                            ));
                        return state;
                    };
                    let utf8_path = camino::Utf8Path::new(path_str);
                    // dir 相対の表示パス。diff のパス (常に `/` 区切り) と文字列で突き合わせる
                    // (同一ファイルの判定・import の解決・出力の impacted_callers) ので、Windows でも
                    // 区切りを `/` にそろえる (`\` のままだと変更元ファイル自身の参照まで外部の
                    // 呼び出し元に数える)
                    let display_path = path
                        .strip_prefix(dir)
                        .ok()
                        .and_then(|p| p.to_str())
                        .map(crate::git_support::normalize_workspace_separators);
                    let display_path_str = display_path.as_deref().unwrap_or(path_str);
                    let ref_lang = LangId::from_path(utf8_path).ok();
                    let index = index_modules
                        .as_ref()
                        .filter(|_| ref_lang.is_some_and(super::import_facts::lang_is_ts_family));
                    // 作業ツリーにしかないファイルは index の読み込み失敗に数えない。
                    if index.is_some_and(|i| i.omits_index_path(display_path_str)) {
                        return state;
                    }

                    // 本 per-file の可変バッファを `ImpactCollector` にまとめて borrow し、
                    // `visit_refs_and_defs_in_file_cb` の内部から callback で直接流す。
                    // `Vec<Vec<SymbolReference>>` のような per-file の中間バッファを作らない。
                    {
                        let WorkerState {
                            truncations,
                            local_maps,
                            local_low_maps,
                            local_informational_maps,
                            local_unaffected_maps,
                            rivals,
                            import_facts_cache,
                            alias_sources,
                            ref_hit,
                            ref_events,
                            def_events,
                            removed_uses,
                            rejected_calls,
                            narrowed_uses,
                        } = &mut state;
                        let dir_str = dir.to_str().unwrap_or("");
                        let mut collector = ImpactCollector {
                            new_side_is_worktree: options.new_side
                                == crate::models::impact::DiffNewSide::WorkingTree,
                            java_constructors,
                            constructors: &constructors,
                            removals,
                            swift_targets: &swift_targets,
                            sees_internals: false,
                            removed_uses,
                            rejected_calls,
                            narrowed,
                            narrowed_uses,
                            removed_names: Default::default(),
                            removed_seen: Default::default(),
                            java_types: &java_types,
                            java_sites: Default::default(),
                            go_file: None,
                            own_bindings: Default::default(),
                            python_self_calls: Default::default(),
                            extended_names: &extended_names,
                            optional_sites: Default::default(),
                            local_unaffected_maps,
                            rivals,
                            c_includes: &c_includes,
                            jsx_shapes: Vec::new(),
                            jsx_parse_clean: std::cell::OnceCell::new(),
                            import_spans: std::cell::OnceCell::new(),
                            python_imports: std::cell::OnceCell::new(),
                            rust_std_origin: std::cell::OnceCell::new(),
                            rust_collections: std::cell::OnceCell::new(),
                            rust_nominal_names: &rust_nominal_names,
                            rust_constant_names: &rust_constant_names,
                            staged_rust_source_matches: Default::default(),
                            rust_type_evidence: options.rust_type_evidence.as_deref(),
                            rust_evidence_source_matches: Default::default(),
                            rust_method_sites: Default::default(),
                            rust_reader_verdict: Default::default(),
                            rust_local_macros: std::cell::OnceCell::new(),
                            rust_opaque_attributes: std::cell::OnceCell::new(),
                            rust_path_owner: std::cell::OnceCell::new(),
                            rust_scope_rebinds: Default::default(),
                            rust_scope_attributes: Default::default(),
                            rust_macro_copy: std::cell::OnceCell::new(),
                            rust_token_trees: std::cell::OnceCell::new(),
                            rust_path_owner_project: &rust_path_owner_project,
                            rust_source_paths: &rust_source_paths,
                            rust_path_owner_enabled: options.new_side
                                == crate::models::impact::DiffNewSide::WorkingTree,
                            rust_std_project_allowed: std::cell::OnceCell::new(),
                            rust_std_project: &rust_path_owner_project.std_project,
                            rust_cargo_reachability: &rust_cargo_reachability,
                            rust_owner_sources: &rust_owner_sources,
                            rust_ref_module: Default::default(),
                            rust_binding_view: Default::default(),
                            rust_ref_unrelocated: Default::default(),
                            rust_private_calls: Default::default(),
                            rust_method_bindings: Default::default(),
                            python_import_cache: &python_import_cache,
                            changed_names: sym_ix,
                            sym_to_fc: &sym_to_fc,
                            file_contexts,
                            all_symbol_names,
                            method_parents: &method_parents,
                            owner_names: &owner_names,
                            pool: &string_pool,
                            path_str: display_path_str,
                            source_path_str: path_str,
                            local_maps: local_maps.as_mut_slice(),
                            local_low_maps: local_low_maps.as_mut_slice(),
                            local_informational_maps: local_informational_maps.as_mut_slice(),
                            test_regions: std::cell::OnceCell::new(),
                            ref_hit: ref_hit.as_mut_slice(),
                            ref_events,
                            def_events,
                            import_facts_cache,
                            alias_sources,
                            dir: dir_str,
                            ref_lang,
                            reexport_moves,
                            ts_barrels: &ts_barrels,
                            import_modules: index_modules.as_ref().unwrap_or(&ts_barrels),
                            js_reached: HashSet::new(),
                            js_members: HashSet::new(),
                        };
                        let visited = if let Some(index) = index {
                            index.index_source(display_path_str).ok_or_else(|| {
                                format!(
                                    "the staged file could not be read within the {} byte limit",
                                    crate::commands::MAX_INPUT_SIZE
                                )
                            }).and_then(|source| {
                                refs::visit_refs_and_defs_in_source_cb(
                                    all_symbol_names,
                                    &ac,
                                    utf8_path,
                                    &crate::engine::parser::SourceBuf::Vec(source),
                                    &mut collector,
                                )
                                .map_err(|_| refs::PARSE_FAILURE_CAUSE.to_owned())
                            })
                        } else {
                            refs::visit_refs_and_defs_in_file_cb(
                                all_symbol_names,
                                &ac,
                                utf8_path,
                                &mut collector,
                            )
                        };
                        match visited {
                            Ok(()) => collector.finish_file(),
                            Err(cause) => {
                                collector.reset_buffers();
                                truncations.push(TruncationInfo::impact_scan_incomplete(
                                    display_path_str,
                                    &cause,
                                ));
                            }
                        }
                    }
                    state
                })
                .reduce(init_state, |mut acc, local| {
                    merge_typed_maps(&mut acc.local_maps, local.local_maps);
                    merge_typed_maps(&mut acc.local_low_maps, local.local_low_maps);
                    merge_typed_maps(
                        &mut acc.local_informational_maps,
                        local.local_informational_maps,
                    );
                    merge_typed_maps(&mut acc.local_unaffected_maps, local.local_unaffected_maps);
                    acc.rivals.extend(local.rivals);
                    acc.removed_uses.extend(local.removed_uses);
                    acc.rejected_calls.extend(local.rejected_calls);
                    acc.narrowed_uses.extend(local.narrowed_uses);
                    acc.truncations.extend(local.truncations);
                    acc
                })
        });

        // chunk 結果を global にマージし、chunk state をスコープ終了で drop させる。
        merge_typed_maps(&mut global_maps, chunk_state.local_maps);
        merge_typed_maps(&mut global_low_maps, chunk_state.local_low_maps);
        merge_typed_maps(
            &mut global_informational_maps,
            chunk_state.local_informational_maps,
        );
        merge_typed_maps(&mut unaffected_maps, chunk_state.local_unaffected_maps);
        rivals.extend(chunk_state.rivals);
        removed_uses.extend(chunk_state.removed_uses);
        rejected_calls.extend(chunk_state.rejected_calls);
        narrowed_uses.extend(chunk_state.narrowed_uses);
        truncations.extend(chunk_state.truncations);
    }
    truncations
        .sort_unstable_by(|a, b| a.path.cmp(&b.path).then_with(|| a.message.cmp(&b.message)));
    settle_unaffected(
        unaffected_maps,
        &rivals,
        &mut global_maps,
        &mut global_informational_maps,
    );

    let pool = string_pool
        .into_inner()
        .expect("string pool mutex poisoned on unwrap");
    Ok(StreamCallerMaps {
        truncations,
        implementations,
        ts_alias_references: ts_barrels
            .ts_alias_references
            .into_inner()
            .expect("TS aliases"),
        caller_maps: global_maps,
        low_caller_maps: global_low_maps,
        informational_caller_maps: global_informational_maps,
        string_pool: pool,
        removed_uses,
        rejected_calls,
        narrowed_uses,
    })
}

/// 足した引数に届かない呼び出しを、情報提供に回す。同じ名前の別の宣言 (`rivals`) があれば、呼び出しの指す先が
/// 変わりうるので影響に残す。
fn settle_unaffected(
    unaffected: Vec<TypedCallerMap>,
    rivals: &std::collections::HashSet<(u32, u32)>,
    callers: &mut [TypedCallerMap],
    informational: &mut [TypedCallerMap],
) {
    let mut contested: Vec<TypedCallerMap> = Vec::new();
    let mut settled: Vec<TypedCallerMap> = Vec::new();
    for (fc, map) in unaffected.into_iter().enumerate() {
        let (mut rival_calls, mut calls) = (new_typed_caller_map(), new_typed_caller_map());
        for (key, (name, entries)) in map {
            for entry in entries {
                let is_rival = rivals.contains(&(fc as u32, entry.0));
                let target = if is_rival {
                    &mut rival_calls
                } else {
                    &mut calls
                };
                let line = target
                    .entry(key)
                    .or_insert_with(|| (name, SymEntries::new()));
                line.1.push(entry);
            }
        }
        contested.push(rival_calls);
        settled.push(calls);
    }
    merge_typed_maps(callers, contested);
    merge_typed_maps(informational, settled);
}

/// 2 つの `Vec<TypedCallerMap>` をエントリ単位で重複排除しつつ merge する。
fn merge_typed_maps(dst: &mut [TypedCallerMap], src: Vec<TypedCallerMap>) {
    for (acc_m, local_m) in dst.iter_mut().zip(src) {
        for (key, (name, entries)) in local_m {
            let entry = acc_m
                .entry(key)
                .or_insert_with(|| (name, SymEntries::new()));
            for (sym_ix_val, sym_name) in entries {
                if !entry.1.iter().any(|(existing_ix, existing_name)| {
                    *existing_ix == sym_ix_val && *existing_name == sym_name
                }) {
                    entry.1.push((sym_ix_val, sym_name));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::language::LangId;

    fn file_context(new_path: &str, lang_id: LangId) -> FileContext {
        FileContext {
            rebound_const_callers: Default::default(),
            python_modified_direct_function_names: Default::default(),
            python_modified_module_function_names: Default::default(),
            js_modified_direct_function_names: Default::default(),
            new_path: new_path.to_string(),
            lang_id,
            affected: Vec::new(),
            sig_changes: Vec::new(),
            compatible_signature_keys: std::collections::HashSet::new(),
            hunks: Vec::new(),
            call_edges: Vec::new(),
            cross_file_symbol_keys: std::collections::HashSet::new(),
            method_parent_types: Default::default(),
            changed_methods: Default::default(),
            reach: Default::default(),
            affected_name_by_cikey: HashMap::new(),
            object_member_changes: HashMap::new(),
            jsx_prop_changes: HashMap::new(),
            rust_function_names: Default::default(),
            rust_free_function_names: Default::default(),
            rust_super_functions: Default::default(),
            rust_receiverless_associated_names: Default::default(),
            rust_free_function_diff: None,
            rust_method_visibility: None,
            rust_kind_changes: Default::default(),
            rust_private_root_names: Default::default(),
            rust_private_root_functions: Default::default(),
            rust_crate_functions: Default::default(),
            rust_private_root_items: Default::default(),
            rust_private_method_owners: Default::default(),
            rust_inherent_method_owners: Default::default(),
            rust_private_types: Default::default(),
            rust_owner_derive: false,
            rust_private_widening_names: Default::default(),
            rust_explicit_widenings: Default::default(),
            rust_value_only_constants: Default::default(),
        }
    }

    // Pass 1 が 1 件も FileContext を残さなかった場合は skip しない (通常経路へ)
    #[test]
    fn all_file_contexts_case_insensitive_empty_is_false() {
        assert!(!all_file_contexts_case_insensitive(&[]));
    }

    // 全件が CI 言語 (Xojo) なら skip 対象
    #[test]
    fn all_file_contexts_case_insensitive_all_xojo() {
        let fcs = vec![
            file_context("a.xojo_code", LangId::Xojo),
            file_context("b.xojo_code", LangId::Xojo),
        ];
        assert!(all_file_contexts_case_insensitive(&fcs));
    }

    /// 既定の `bin` 除外は Cargo パッケージの `src/bin/` (バイナリターゲットのソース) を
    /// 巻き込まない。それ以外の `bin` (ビルド成果物・`Cargo.toml` の無い `src/bin`) は従来どおり除外。
    #[test]
    fn bin_exclusion_keeps_cargo_src_bin_sources() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        std::fs::create_dir_all(root.join("crates/tool")).unwrap();
        std::fs::write(root.join("crates/tool/Cargo.toml"), "[package]\n").unwrap();
        std::fs::create_dir_all(root.join("web/src")).unwrap();

        let mut cache = HashMap::new();
        let mut excluded = |rel: &str| is_excluded_bin_path(Path::new(rel), root, &mut cache);
        // Cargo パッケージの src/bin (ルート / ワークスペース配下の両方)。
        assert!(!excluded("src/bin/tool.rs"));
        assert!(!excluded("src/bin/tool/main.rs"));
        assert!(!excluded("crates/tool/src/bin/run.rs"));
        // 対照: ビルド成果物の bin と、Cargo.toml を持たない src/bin は除外する。
        assert!(excluded("bin/Debug/app.js"));
        assert!(excluded("MyApp/bin/Release/site.js"));
        assert!(excluded("web/src/bin/cli.js"));
        assert!(
            excluded("src/bin/nested/bin/gen.rs"),
            "内側の bin は src 直下ではない"
        );
        // bin を含まないパスは対象外。
        assert!(!excluded("src/main.rs"));
    }

    /// staged の snapshot が `Cargo.toml` の symlink を書き出さなくても、実際の checkout では
    /// パッケージの `src/bin` なので除外しない。大文字小文字だけが違う名前の symlink も、
    /// `Cargo.toml` として開けうる (Issue #376)。
    #[test]
    fn bin_exclusion_keeps_src_bin_beside_manifests_omitted_by_the_snapshot() {
        for (link, kept) in [
            ("Cargo.toml", "src/bin/tool.rs"),
            ("crates/tool/CARGO.TOML", "crates/tool/src/bin/run.rs"),
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let root = dir.path();
            std::fs::create_dir_all(root.join("crates/tool/src/bin")).unwrap();
            std::fs::create_dir_all(root.join("src/bin")).unwrap();
            std::fs::create_dir_all(root.join("web/src/bin")).unwrap();
            crate::git_support::fake_snapshot_record(
                root,
                &format!(
                    "{{\"path\":\"{link}\",\"kind\":\"symlink\",\"target\":\"regular_file\"}}"
                ),
            );
            let mut cache = HashMap::new();
            assert!(
                !is_excluded_bin_path(Path::new(kept), root, &mut cache),
                "{link}"
            );
            // 対照: 書き出さなかった symlink の無いディレクトリの `src/bin` は除外する。
            assert!(
                is_excluded_bin_path(Path::new("web/src/bin/cli.js"), root, &mut cache),
                "{link}"
            );
        }
    }

    // CI 言語と通常言語が混在する diff では skip しない
    #[test]
    fn all_file_contexts_case_insensitive_mixed_is_false() {
        let fcs = vec![
            file_context("a.xojo_code", LangId::Xojo),
            file_context("b.rs", LangId::Rust),
        ];
        assert!(!all_file_contexts_case_insensitive(&fcs));
    }
}
