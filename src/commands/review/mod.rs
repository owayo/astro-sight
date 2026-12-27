use anyhow::Result;
use std::collections::HashSet;
use tracing::info;

use crate::config::SwiftProtocolMethods;
use crate::error::{AstroError, ErrorCode};
use crate::models::review::{ApiChanges, ApiSymbol, ApiSymbolChange, DeadSymbol, ReviewResult};
use crate::service::AppService;

use super::api_changes::{api_diff_files, detect_api_changes_with_renames_and_blobs};
use crate::output::{OutputOptions, serialize_cli_document, write_cli_output};

use super::common::{MAX_INPUT_SIZE, log_phase, read_to_string_limited, timed, timed_ok};
use super::dead_code::{
    detect_dead_symbols_with_swift_protocols, filter_dead_by_touched_symbols,
    filter_dead_by_wip_added, filter_diff_files_for_dead_code, resolve_dead_code_excludes,
    resolve_framework_globs, resolve_framework_globs_with_auto_detect,
};
use super::git_input::{DiffSourceResolution, GitDiffShortRead, resolve_diff_source, run_git_diff};
use hook::review_hook_output;
use missing_cochange::{ReviewCochangeInput, detect_missing_cochanges_scoped};

mod cochange_scope;
pub mod hook;
use super::git_snapshot as index_snapshot;
pub(crate) mod missing_cochange;
mod recent_cochange;
mod rename_candidates;
#[cfg(test)]
mod retry_tests;

// ---------------------------------------------------------------------------
// Review コマンド: impact / cochange / API surface diff / dead symbol 統合
// ---------------------------------------------------------------------------

/// `cmd_review` の引数一式。`CmdAstOpts` と同じく、隣接する同型引数
/// (`diff`/`diff_file`、`git`/`staged`/`hook`) の取り違えを型と名前で防ぐ。
pub struct CmdReviewOpts<'a> {
    pub dir: &'a str,
    pub diff: Option<&'a str>,
    pub diff_file: Option<&'a str>,
    pub git: bool,
    /// `--base` の指定。省略なら `None` (既定の HEAD を使い、HEAD が unborn なら skip)。
    pub base: Option<&'a str>,
    pub staged: bool,
    pub rust_type_evidence: Option<&'a std::path::Path>,
    pub min_confidence: f64,
    /// missing_cochanges が要求する最小共変更回数
    /// (0 = review 既定 `REVIEW_COCHANGE_MIN_SAMPLES` に倒す。engine 既定の 2 ではない)。
    pub cochange_min_samples: usize,
    pub output: OutputOptions,
    pub hook: bool,
    pub framework: Option<&'a str>,
    pub extra_exclude_dirs: &'a [String],
    pub extra_exclude_globs: &'a [String],
    pub dead_scope: crate::cli::DeadScope,
    pub strict_public_const_values: bool,
    pub strict_public_type_annotations: bool,
    pub include_wip_dead: bool,
    /// 生成物を cochange の起点・候補に残すか (グローバル `--include-generated` の解決結果)。
    pub include_generated: bool,
}

const REVIEW_MAX_ATTEMPTS: usize = 3;

pub(super) fn prepare_dead_code_snapshot(
    dir: &str,
    base: &str,
    diff: &str,
) -> Result<index_snapshot::IndexSnapshot> {
    match index_snapshot::IndexSnapshot::prepare(
        dir,
        base,
        diff,
        index_snapshot::SnapshotBudget::DEFAULT,
    )? {
        index_snapshot::PreparedSnapshot::Ready(snapshot) => Ok(snapshot),
        index_snapshot::PreparedSnapshot::OverBudget(_) => Err(AstroError::new(
            ErrorCode::InvalidRequest,
            "staged dead-code snapshot exceeds the analysis limit",
        )
        .into()),
    }
}

pub fn cmd_review(service: &AppService, opts: &CmdReviewOpts<'_>) -> Result<()> {
    cmd_review_with_swift_protocols(service, opts, &SwiftProtocolMethods::default())
}

/// 検証済みの外部 Swift protocol 要件を各 review 試行で共有する。
pub fn cmd_review_with_swift_protocols(
    service: &AppService,
    opts: &CmdReviewOpts<'_>,
    swift_protocols: &SwiftProtocolMethods,
) -> Result<()> {
    let git_input = opts.git && opts.diff.is_none() && opts.diff_file.is_none();
    let result = retry_review(git_input, |_| {
        review_attempt_with_swift_protocols(
            service,
            opts,
            swift_protocols,
            index_snapshot::SnapshotBudget::DEFAULT,
            |_, _| {},
        )
    });
    if opts.hook && result.as_ref().is_err_and(review_input_changed) {
        eprintln!("review input kept changing; run review again");
    }
    result
}

fn review_input_changed(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<AstroError>()
        .is_some_and(|error| error.code == ErrorCode::ReviewInputChanged)
}

/// Git 入力だけを差分取得からやり直す。結果や一時 snapshot は試行をまたいで持たない。
fn retry_review<T>(git_input: bool, mut attempt: impl FnMut(usize) -> Result<T>) -> Result<T> {
    let attempts = if git_input { REVIEW_MAX_ATTEMPTS } else { 1 };
    for number in 1..=attempts {
        match attempt(number) {
            Err(error)
                if git_input
                    && (review_input_changed(&error)
                        || error.downcast_ref::<GitDiffShortRead>().is_some()) => {}
            result => return result,
        }
    }
    Err(AstroError::new(
        ErrorCode::ReviewInputChanged,
        format!(
            "review input kept changing during analysis ({attempts} attempts); run review again"
        ),
    )
    .into())
}

/// 競合しうる読み込みと出力前の確認を一つの試行に閉じる。
/// before_check は同期テスト用。本番の空クロージャは最適化で除かれる。
#[cfg(test)]
fn review_attempt(
    service: &AppService,
    opts: &CmdReviewOpts<'_>,
    before_check: impl FnMut(&ReviewResult, &str),
) -> Result<()> {
    review_attempt_with_swift_protocols(
        service,
        opts,
        &SwiftProtocolMethods::default(),
        index_snapshot::SnapshotBudget::DEFAULT,
        before_check,
    )
}

fn review_attempt_with_swift_protocols(
    service: &AppService,
    opts: &CmdReviewOpts<'_>,
    swift_protocols: &SwiftProtocolMethods,
    snapshot_budget: index_snapshot::SnapshotBudget,
    mut before_check: impl FnMut(&ReviewResult, &str),
) -> Result<()> {
    // 本体は従来の局所変数名のまま使うため、ここで一括分解する
    // (全フィールド Copy。本体側の書き換えゼロ = 引数取り違えの余地ゼロ)。
    let &CmdReviewOpts {
        dir,
        diff,
        diff_file,
        git,
        base,
        staged,
        rust_type_evidence,
        min_confidence,
        cochange_min_samples,
        output,
        hook,
        framework,
        extra_exclude_dirs,
        extra_exclude_globs,
        dead_scope,
        strict_public_const_values,
        strict_public_type_annotations,
        include_wip_dead,
        include_generated,
    } = opts;
    // `--hook` の出力は Claude Code の Stop hook が消費する compact JSON 契約。
    // 明示的な `--format toon` は満たせないのでここで弾く (config 由来なら JSON に倒す)。
    if hook {
        output.ensure_json_protocol("review --hook")?;
    }
    // 空の差分でも明示指定の誤りは報告する。自動検出は解析先が決まってから行う。
    let framework_globs = resolve_framework_globs(framework)?;
    // 1. diff 取得（context コマンドと同じ入力方式）
    let source = resolve_diff_source(dir, diff, diff_file, git, base, staged)?;
    let evidence = super::load_rust_type_evidence(rust_type_evidence, dir, &source, staged)?;
    let empty_result = |skipped, truncations| -> Result<ReviewResult> {
        super::verify_rust_type_evidence(evidence.as_deref(), dir)?;
        Ok(ReviewResult {
            impact: crate::models::impact::ContextResult {
                rust_type_evidence: evidence.as_ref().map(|e| e.scope().clone()),
                ..Default::default()
            },
            skipped,
            truncations,
            ..Default::default()
        })
    };
    let (diff_input, truncations, pinned_base, workspace_prefix) = match source {
        DiffSourceResolution::Diff {
            diff,
            truncations,
            base_commit,
            workspace_prefix,
        } => (diff, truncations, base_commit, workspace_prefix),
        // git 管理外: hook は完全 silent、通常は空結果 + skipped で exit 0。
        DiffSourceResolution::Skipped(skip) => {
            return emit_review_short_circuit(
                hook,
                output,
                dir,
                strict_public_const_values,
                strict_public_type_annotations,
                empty_result(Some(skip), Vec::new())?,
            );
        }
        DiffSourceResolution::NotRequested => {
            let stdin = std::io::stdin();
            (
                read_to_string_limited(stdin.lock(), MAX_INPUT_SIZE, "stdin input")?,
                Vec::new(),
                None,
                None,
            )
        }
    };
    let analysis_base = pinned_base
        .as_deref()
        .or(base)
        .unwrap_or(crate::git_support::DEFAULT_GIT_BASE);
    // 構築前後の入力変化を検出するため、index と作業ツリーの両方を記録する。
    let working_tree_diff = if staged {
        pinned_base
            .as_deref()
            .map(|commit| super::git_input::worktree_for_staged_review(dir, commit))
            .transpose()?
    } else {
        None
    };

    if diff_input.trim().is_empty() {
        ensure_review_diff_unchanged(
            dir,
            pinned_base.as_deref(),
            staged,
            &diff_input,
            working_tree_diff.as_deref(),
        )?;
        return emit_review_short_circuit(
            hook,
            output,
            dir,
            strict_public_const_values,
            strict_public_type_annotations,
            empty_result(None, truncations)?,
        );
    }

    // 2. impact 分析
    //
    // diff の全 changed file が case-insensitive 言語 (Xojo) のみで構成される場合は
    // review 全体を空結果として返す。
    //
    // v26.5 まで: tree-sitter-xojo の OOM 防止が主目的の重要な回避策。
    // v26.6 以降: tree-sitter-xojo を削除して OOM リスクは解消。だが lexer-only 言語の
    // cross-file refs と dead-code review は汎用名ノイズが多く実用精度が出ないため引き続き
    // skip する。本格的な lexer-only review 解析は将来の PR で対応予定。
    // `ASTRO_SIGHT_FORCE_CI_LANG_IMPACT=1` で従来挙動に戻せる (デバッグ用)。
    // diff は CI 言語判定 / changed_file_set / api_changes / dead_code filter / touched-symbols
    // で繰り返し参照するため、ここで一度だけ parse して再利用する。
    let analysis = crate::engine::diff::DiffAnalysis::new(&diff_input)?;
    let diff_files = analysis.files();
    if crate::engine::impact::should_skip_ci_only_diff(diff_files) {
        ensure_review_diff_unchanged(
            dir,
            pinned_base.as_deref(),
            staged,
            &diff_input,
            working_tree_diff.as_deref(),
        )?;
        log_phase("review.skip_ci_only", "applied", 0);
        return emit_review_short_circuit(
            hook,
            output,
            dir,
            strict_public_const_values,
            strict_public_type_annotations,
            empty_result(None, truncations)?,
        );
    }
    // staged は記録した index と作業ツリーの組を、解析に進む前に確かめる。短絡する経路は返す直前の
    // 確認だけで済ませる (記録の直後にも確かめると、間に diff の parse しか無いまま読み直しが続く)。
    if working_tree_diff.is_some() {
        ensure_review_diff_unchanged(
            dir,
            pinned_base.as_deref(),
            staged,
            &diff_input,
            working_tree_diff.as_deref(),
        )?;
    }

    let new_side = super::git_input::diff_new_side(diff, diff_file, git, staged);
    if pinned_base.is_none() {
        index_snapshot::verify_explicit_new_side(dir, &analysis)?;
    }
    let StagedSource {
        snapshot,
        over_budget,
        notice: snapshot_notice,
        keep_reference_downgrades_blocking,
    } = if matches!(new_side, crate::models::impact::DiffNewSide::Index) {
        timed_ok("staged_snapshot", || {
            prepare_staged_source(dir, analysis_base, &analysis, snapshot_budget)
        })?
    } else {
        StagedSource::default()
    };
    let analysis_dir = match &snapshot {
        Some(snapshot) => snapshot.dir()?,
        None => dir,
    };
    let framework_globs = if framework.is_none() {
        resolve_framework_globs_with_auto_detect(None, analysis_dir)?
    } else {
        framework_globs
    };

    let api_files = api_diff_files(diff_files, &diff_input);
    let renames = crate::engine::diff::parse_hunkless_changes(&diff_input);
    let api_snapshot = over_budget
        .map(|over| {
            over.changed_sources(
                dir,
                analysis_base,
                &diff_input,
                api_files.iter().chain(&renames),
            )
        })
        .transpose()?;
    let api_dir = api_snapshot
        .as_ref()
        .map(|snapshot| snapshot.dir())
        .transpose()?
        .unwrap_or(analysis_dir);
    // 型依存で変わった契約を impact の起点にするため、API 差分を先に求める。
    let (mut api_changes, rename_report) = {
        let base_blobs = super::git_input::GitBlobBatch::new(api_dir, analysis_base);
        let api_changes = timed("api_changes", || {
            detect_api_changes_with_renames_and_blobs(
                api_dir,
                dir,
                analysis_base,
                &api_files,
                &renames,
                &base_blobs,
                // 同じ基準コミットと作業ツリーを比較し、解析後に再照合する --git の差分だけを使う。
                (pinned_base.is_some()
                    && !staged
                    && api_dir == dir
                    && !crate::git_support::is_inside_index_snapshot(dir))
                .then_some(&analysis),
            )
        });
        let rename_report = timed("rename_candidates", || {
            if api_snapshot.is_some() {
                rename_candidates::RenameReport::default()
            } else {
                rename_candidates::collect_rename_candidates(
                    analysis_dir,
                    diff_files,
                    analysis.sections(),
                    &base_blobs,
                )
            }
        });
        (api_changes, rename_report)
    };
    if keep_reference_downgrades_blocking {
        keep_reference_based_downgrades_blocking(&mut api_changes);
    }
    super::api_changes::added_reference_summary::apply_source(
        &mut api_changes.added_reference_summary,
        new_side,
        snapshot.is_some(),
    );

    let (mut impact, impact_evidence) = timed_ok("context", || {
        // review の `--exclude-dir` / `--exclude-glob` は impact 解析と dead_symbols の
        // 両方に作用させる (v26.5.117 で挙動を統一)。
        // staged は changed file / refs / API / dead-code を同じ raw index tree から読む。
        let context_options = crate::models::impact::ContextAnalysisOptions {
            exclude_dirs: extra_exclude_dirs.to_vec(),
            exclude_globs: extra_exclude_globs.to_vec(),
            derived_contract_changes: api_changes.type_dependency_symbols.clone(),
            rust_type_evidence: evidence.clone(),
            new_side: if snapshot.is_some() {
                crate::models::impact::DiffNewSide::WorkingTree
            } else {
                new_side
            },
        };
        service.analyze_context_at_checkout(&analysis, analysis_dir, &context_options, dir)
    })?;
    let unverified_object_members = impact_evidence.unverified_object_members;
    for change in &mut api_changes.modified {
        if change.no_resolved_internal_callers
            && impact_evidence
                .ts_alias_references
                .contains(&(change.file.clone(), change.name.clone()))
        {
            change.no_resolved_internal_callers = false;
            change.reference_evidence = None;
        }
    }
    let unverified_removals = api_changes.compatible_modified.extract_if(.., |change| {
        change.reason == "unused_object_members"
            && unverified_object_members
                .get(&change.file)
                .is_some_and(|names| names.contains(&change.name))
    });
    let previous = api_changes.modified.len();
    api_changes
        .modified
        .extend(unverified_removals.map(unverified_modification));
    let binding_names = add_binding_changes(&mut api_changes, impact_evidence.bindings);
    apply_implementation_checks(&mut api_changes, impact_evidence.implementations);
    super::api_changes::fill_modification_diagnostics(&mut api_changes.modified[previous..]);
    attach_contract_evidence(&api_changes, &mut impact);
    drop_reported_removals(&api_changes, &mut impact, &binding_names);
    if matches!(new_side, crate::models::impact::DiffNewSide::Index) && snapshot.is_none() {
        invalidate_staged_syntax_evidence(&mut api_changes, &mut impact);
    }

    // 3. diff に含まれるファイルリストを収集
    let changed_file_set: HashSet<String> = diff_files
        .iter()
        .flat_map(|f| {
            let mut s = Vec::new();
            if f.new_path != "/dev/null" {
                s.push(f.new_path.clone());
            }
            if f.old_path != "/dev/null" {
                s.push(f.old_path.clone());
            }
            s
        })
        .collect();

    // 4. cochange 分析 → missing_cochanges 検出
    let cochange_report = timed_ok("cochange", || {
        detect_missing_cochanges_scoped(
            service,
            ReviewCochangeInput {
                dir,
                analysis_dir,
                // 差分の取得で取った prefix は `dir` のもの。スナップショットでは使わない。
                analysis_prefix: workspace_prefix.as_deref().filter(|_| snapshot.is_none()),
                changed_files: &changed_file_set,
                diff_files,
                min_confidence,
                min_samples: cochange_min_samples,
                base: Some(analysis_base),
                staged: matches!(new_side, crate::models::impact::DiffNewSide::Index),
                include_generated,
                exclude_dirs: extra_exclude_dirs,
                exclude_globs: extra_exclude_globs,
            },
        )
    })?;

    // 6. dead symbol 検出
    let dead_opts = ReviewDeadSymbolsOpts {
        dir: analysis_dir,
        analysis: &analysis,
        framework_globs: &framework_globs,
        extra_exclude_dirs,
        extra_exclude_globs,
        dead_scope,
        hook,
        include_wip_dead,
        api_added: &api_changes.added,
        swift_protocols,
    };
    let dead_phase = timed_ok("dead_code", || review_dead_symbols(&dead_opts))?;
    let ReviewDeadSymbols {
        dead: dead_symbols,
        test_only: test_only_symbols,
        external_entry: external_entry_symbols,
        unverified: unverified_symbols,
        truncations: dead_truncations,
    } = dead_phase;
    let mut truncations = truncations;
    truncations.extend(snapshot_notice);
    truncations.append(&mut impact.truncations);
    truncations.extend(dead_truncations);
    truncations.append(&mut api_changes.parse_truncations);
    // dead-code と API 差分は同じ原因 (属性を解決できないなど) を別々に申告しうるので、
    // まったく同じ申告は 1 件にする (最初に現れた順を保つ)。
    let mut unique: Vec<crate::models::truncation::TruncationInfo> =
        Vec::with_capacity(truncations.len());
    for truncation in truncations {
        if !unique.contains(&truncation) {
            unique.push(truncation);
        }
    }
    let truncations = unique;

    let mut result = ReviewResult {
        rename_candidates: rename_report.candidates,
        rename_candidate_diagnostics: rename_report.diagnostics,
        impact,
        missing_cochanges: cochange_report.missing,
        cochange_diagnostics: cochange_report.diagnostics,
        api_changes,
        dead_symbols,
        test_only_symbols,
        external_entry_symbols,
        unverified_symbols,
        skipped: None,
        truncations,
    };

    super::host_entries::attach_api_proofs(&mut result);
    super::reference_evidence::clear_staged_fallback(&mut result, new_side, snapshot.is_some());
    rename_candidates::clear_staged_fallback(&mut result, new_side, snapshot.is_some());
    let compatible_impacts = if hook && !keep_reference_downgrades_blocking {
        super::api_changes::compatible_impact_names_for_api(
            api_dir,
            analysis_base,
            diff_files,
            &result.api_changes,
        )
    } else {
        Default::default()
    };
    before_check(&result, analysis_dir);
    ensure_review_diff_unchanged(
        dir,
        pinned_base.as_deref(),
        staged,
        &diff_input,
        working_tree_diff.as_deref(),
    )?;
    super::verify_rust_type_evidence(evidence.as_deref(), dir)?;

    if hook {
        let blocking = review_hook_output(
            &result,
            analysis_dir,
            strict_public_const_values,
            strict_public_type_annotations,
            analysis.sections(),
            diff_files,
            &hook::HookImpactEvidence {
                compatible: compatible_impacts,
                unverified_object_members,
            },
        )?;
        // `process::exit` はデストラクタを走らせないため、staged の一時スナップショットを
        // exit の前に片付ける (Drop 任せにすると blocking のたびに一時ディレクトリが残る)。
        drop(api_snapshot);
        drop(snapshot);
        if blocking {
            std::process::exit(1);
        }
        return Ok(());
    }

    let text = serialize_cli_document(&result, output)?;
    info!(
        command = "review",
        dir = dir,
        output_bytes = text.len(),
        "command completed"
    );
    write_cli_output(text)
}

/// 解析の間に index / 作業ツリー側が変わった場合、異なる時点の情報を混ぜた結果を返さない。
/// 基点には固定済みコミットを使い、HEAD の移動だけでは誤って失敗しない。
fn ensure_review_diff_unchanged(
    dir: &str,
    pinned_base: Option<&str>,
    staged: bool,
    original_diff: &str,
    original_working_tree_diff: Option<&str>,
) -> Result<()> {
    if let Some(base) = pinned_base {
        let current_diff = run_git_diff(dir, base, staged)?;
        if current_diff != original_diff {
            return Err(AstroError::new(
                ErrorCode::ReviewInputChanged,
                "review input changed during analysis; run review again",
            )
            .into());
        }
        if let Some(original) = original_working_tree_diff {
            let current = super::git_input::worktree_for_staged_review(dir, base)?;
            if current != original {
                return Err(AstroError::new(
                    ErrorCode::ReviewInputChanged,
                    "review working tree changed during analysis; run review again",
                )
                .into());
            }
        }
    }
    Ok(())
}

/// staged review の解析元。スナップショットを作れたらそれを、作れなければ縮退の申告を持つ。
#[derive(Default)]
struct StagedSource {
    snapshot: Option<index_snapshot::IndexSnapshot>,
    over_budget: Option<index_snapshot::OverBudget>,
    notice: Option<crate::models::truncation::TruncationInfo>,
    /// 作業ツリー由来の参照を根拠にした API の降格を blocking に戻すか。
    keep_reference_downgrades_blocking: bool,
}

/// staged review の index を固定する。完全展開の上限を超えたときも、API 比較の新側には index を使う。
/// 作業ツリーの追跡ファイルが index と同じなら、作業ツリーから集めた参照は staged のものと
/// 一致する。違うときは参照の状況を根拠にした降格を確定させない (fail-closed)。
fn prepare_staged_source(
    dir: &str,
    base: &str,
    analysis: &crate::engine::diff::DiffAnalysis<'_>,
    budget: index_snapshot::SnapshotBudget,
) -> Result<StagedSource> {
    Ok(
        match index_snapshot::IndexSnapshot::prepare(dir, base, analysis.input(), budget)? {
            index_snapshot::PreparedSnapshot::Ready(snapshot) => StagedSource {
                snapshot: Some(snapshot),
                ..StagedSource::default()
            },
            index_snapshot::PreparedSnapshot::OverBudget(over) => {
                if analysis
                    .files()
                    .iter()
                    .any(|file| file.new_path.to_ascii_lowercase().ends_with(".swift"))
                {
                    return Err(AstroError::new(
                        ErrorCode::InvalidRequest,
                        "staged Swift review snapshot exceeds the analysis limit",
                    )
                    .into());
                }
                let matches = working_tree_matches_index(dir);
                let notice = over.truncation(matches);
                StagedSource {
                    snapshot: None,
                    over_budget: Some(over),
                    notice: Some(notice),
                    keep_reference_downgrades_blocking: !matches,
                }
            }
        },
    )
}

/// 作業ツリーの追跡ファイルが index と同じか (`git diff --quiet`)。hook が渡した
/// `GIT_INDEX_FILE` も staged diff と同じく尊重する。判定できなければ「違う」に倒す
/// (参照に依存する降格を確定させない側)。submodule の変更も、解析用の diff と同じく
/// 利用者の ignore の設定に依らずに数える。
fn working_tree_matches_index(dir: &str) -> bool {
    crate::git_support::git_command_for_dir(dir)
        .args([
            "diff",
            "--quiet",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
        ])
        .current_dir(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// 作業ツリーから集めた参照を根拠にした API の降格を取り消し、blocking のバケットへ戻す。
///
/// staged review のスナップショットを作れなかったとき (上限超過) は、参照を作業ツリーから
/// 集める。作業ツリーに未ステージの変更があると、その参照は commit される内容と一致しない
/// ため、「呼び出し側が追随済み」「互換」「参照が残っていない」の証明にならない。
fn keep_reference_based_downgrades_blocking(api: &mut ApiChanges) {
    // index のソースを確かめられないとき、作業ツリーの型差分も index の証拠にはしない。
    api.type_change_evidence.clear();
    // 再束縛先と利用箇所は作業ツリーの証拠なので、index の事実として残さない。
    api.import_rebindings.clear();
    let closed = std::mem::take(&mut api.modified_closed_in_diff);
    api.modified.extend(closed);
    let compatible = std::mem::take(&mut api.compatible_modified);
    api.modified
        .extend(compatible.into_iter().map(unverified_modification));
    let dead = std::mem::take(&mut api.removed_dead);
    api.removed.extend(dead);
    let unresolved = std::mem::take(&mut api.removed_unresolved);
    api.removed
        .extend(unresolved.into_iter().map(|removal| removal.symbol));
    // 未ステージの参照から得た理由・位置を index の証拠として残さない。
    for change in &mut api.modified {
        change.unverified = None;
    }
    for symbol in &mut api.removed {
        symbol.name_lookups = None;
        symbol.stale_imports = None;
    }
    super::api_changes::fill_modification_diagnostics(&mut api.modified);
}

fn unverified_modification(
    change: crate::models::review::CompatibleApiModification,
) -> ApiSymbolChange {
    ApiSymbolChange {
        change_evidence: change.change_evidence,
        inline_module: change.inline_module,
        ..ApiSymbolChange::new(
            change.name,
            change.kind,
            change.file,
            change.old_signature,
            change.new_signature,
        )
    }
}

/// `api.rm` に出す宣言の残った利用は、impact に重ねて出さない。`api.rm_unresolved` は止めない報告なので、
/// そちらに出る宣言の利用は impact にも残す。
fn drop_reported_removals(
    api: &ApiChanges,
    impact: &mut crate::models::impact::ContextResult,
    binding_names: &[(String, String)],
) {
    let reported: HashSet<(&str, &str)> = api
        .removed
        .iter()
        .map(|removal| (removal.file.as_str(), removal.name.as_str()))
        .chain(
            binding_names
                .iter()
                .map(|(file, name)| (file.as_str(), name.as_str())),
        )
        .collect();
    if reported.is_empty() {
        return;
    }
    for change in &mut impact.changes {
        let (path, before) = (change.path.as_str(), change.affected_symbols.len());
        change.affected_symbols.retain(|symbol| {
            let name = symbol.qualified_name.as_deref().unwrap_or(&symbol.name);
            symbol.change_type != "removed" || !reported.contains(&(path, name))
        });
        if change.affected_symbols.len() == before {
            continue;
        }
        let kept: HashSet<String> = change
            .affected_symbols
            .iter()
            .filter(|symbol| symbol.change_type == "removed")
            .map(|symbol| symbol.name.clone())
            .collect();
        for callers in [
            &mut change.impacted_callers,
            &mut change.low_confidence_callers,
        ] {
            for caller in callers.iter_mut() {
                let dropped: Vec<String> = caller
                    .removed_symbols
                    .extract_if(.., |name| !kept.contains(name))
                    .collect();
                caller.symbols.retain(|name| !dropped.contains(name));
            }
            callers.retain(|caller| !caller.symbols.is_empty());
        }
    }
    impact.changes.retain(|change| {
        !change.affected_symbols.is_empty() || !change.impacted_callers.is_empty()
    });
}

/// 既に import の解決や型の比較で報告したものは、そちらの根拠を残す。
fn add_binding_changes(
    api: &mut ApiChanges,
    changes: Vec<crate::engine::impact::BindingChange>,
) -> Vec<(String, String)> {
    let mut reported = Vec::new();
    for change in changes {
        let same = |path: &str, name: &str| {
            path == change.path
                && (name == change.name
                    || name
                        .strip_suffix(&change.name)
                        .is_some_and(|prefix| prefix.ends_with('.')))
        };
        if let Some((old, new)) = change.signatures {
            if !api
                .modified
                .iter()
                .chain(&api.modified_closed_in_diff)
                .any(|item| same(&item.file, &item.name))
                && !api
                    .compatible_modified
                    .iter()
                    .any(|item| same(&item.file, &item.name))
            {
                api.modified.push(ApiSymbolChange::new(
                    change.name,
                    change.kind.to_owned(),
                    change.path,
                    Some(old),
                    Some(new),
                ));
            }
        } else if !api.removed.iter().any(|item| same(&item.file, &item.name)) {
            api.removed.push(ApiSymbol {
                name: change.name,
                kind: change.kind.to_owned(),
                file: change.path,
                inline_module: None,
                refs_internal: 0,
                cfg_availability: None,
                name_lookups: None,
                stale_imports: None,
            });
        } else {
            // import の報告はパッケージ名を付ける。impact 側の名前も重複の照合に使う。
            reported.push((change.path, change.name));
        }
    }
    reported
}

fn apply_implementation_checks(
    api: &mut ApiChanges,
    checks: Vec<crate::models::review::ImplementationCheck>,
) {
    for check in &checks {
        if !check.added || check.reason != crate::models::review::ImplementationReason::Missing {
            continue;
        }
        let key = format!("{}.{}", check.owner, check.member);
        api.added
            .retain(|item| item.file != check.file || item.name != key);
        api.added_reference_summary
            .retain(|item| item.file != check.file || item.name != key);
        if !api
            .modified
            .iter()
            .any(|item| item.file == check.file && item.name == check.owner)
        {
            api.modified.push(ApiSymbolChange::new(
                check.owner.clone(),
                check.kind.to_owned(),
                check.file.clone(),
                None,
                None,
            ));
        }
    }
    api.implementations = checks;
}

/// API で特定した型依存を、同じ宣言に由来する impact の根拠にも載せる。
fn attach_contract_evidence(api: &ApiChanges, impact: &mut crate::models::impact::ContextResult) {
    use crate::models::change_evidence::{ChangeAnalysis, ChangedPart};
    if api.type_dependency_symbols.is_empty() {
        return;
    }
    let evidence: std::collections::BTreeMap<_, _> = api
        .modified
        .iter()
        .chain(super::api_changes::closed_return_declarations(api).into_values())
        .map(|change| {
            (
                &change.file,
                &change.name,
                &change.kind,
                &change.change_evidence,
            )
        })
        .chain(api.compatible_modified.iter().map(|change| {
            (
                &change.file,
                &change.name,
                &change.kind,
                &change.change_evidence,
            )
        }))
        .filter_map(|(path, name, kind, evidence)| {
            let evidence = evidence.as_ref()?;
            (evidence.analysis == ChangeAnalysis::Known
                && api.type_dependency_symbols.get(path)?.contains(name))
            .then_some(((path, name, kind), evidence))
        })
        .collect();
    for file in &mut impact.changes {
        for symbol in &mut file.affected_symbols {
            if let Some(current) = &mut symbol.change_evidence
                && current.analysis == ChangeAnalysis::Known
                && let Some(contract) = evidence.get(&(&file.path, &symbol.name, &symbol.kind))
            {
                current.add_type_parts(contract.changed_parts.iter().copied().filter(|part| {
                    matches!(
                        part,
                        ChangedPart::ParamAnnotation
                            | ChangedPart::ReturnAnnotation
                            | ChangedPart::ReferencedType
                    )
                }));
            }
        }
    }
}

fn invalidate_staged_syntax_evidence(
    api: &mut ApiChanges,
    impact: &mut crate::models::impact::ContextResult,
) {
    use crate::models::change_evidence::{ChangeEvidence, ChangeUnknownReason};
    for change in api
        .modified
        .iter_mut()
        .chain(&mut api.modified_closed_in_diff)
        .chain(&mut api.const_value_changes)
        .chain(
            api.type_annotation_changes
                .iter_mut()
                .map(|entry| &mut entry.change),
        )
        .chain(
            api.callback_body_changes
                .iter_mut()
                .map(|entry| &mut entry.change),
        )
    {
        change.change_evidence = Some(ChangeEvidence::unknown(
            ChangeUnknownReason::SourceUnavailable,
        ));
    }
    for change in &mut api.compatible_modified {
        change.change_evidence = Some(ChangeEvidence::unknown(
            ChangeUnknownReason::SourceUnavailable,
        ));
    }
    for file in &mut impact.changes {
        for symbol in &mut file.affected_symbols {
            if symbol.change_evidence.is_some() {
                symbol.change_evidence = Some(ChangeEvidence::unknown(
                    ChangeUnknownReason::SourceUnavailable,
                ));
            }
        }
    }
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    #[test]
    fn unavailable_snapshot_discards_worktree_nullable_type_evidence() {
        let mut api = ApiChanges {
            type_change_evidence: vec![crate::models::review::TypeChangeEvidence {
                file: "render.ts".to_owned(),
                name: "word".to_owned(),
                kind: "function".to_owned(),
                changes: vec![crate::models::review::NullableTypeChange {
                    position: crate::models::review::TypeChangePosition::Input,
                    parameter: Some(0),
                    property_path: Vec::new(),
                    direction: crate::models::review::TypeChangeDirection::Widening,
                    member: "null".to_owned(),
                }],
                usage: crate::models::review::TypeChangeUsage::DirectCallsProven,
                scope: "repository".to_owned(),
            }],
            ..ApiChanges::default()
        };
        keep_reference_based_downgrades_blocking(&mut api);
        assert!(api.type_change_evidence.is_empty());
    }

    #[test]
    fn change_evidence_staged_fallback_does_not_keep_worktree_proof() {
        use crate::models::change_evidence::{ChangeAnalysis, ChangeUnknownReason, ChangedPart};
        use crate::models::impact::{ContextAnalysisOptions, DiffNewSide};
        let temporary = tempfile::tempdir().unwrap();
        let repo = temporary.path();
        crate::commands::tests::common::init_git_repo_for_test(repo);
        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(repo)
                    .status()
                    .unwrap()
                    .success()
            )
        };
        fs::write(
            repo.join("convert.py"),
            "def enabled(value):\n    return bool(value)\n",
        )
        .unwrap();
        fs::write(
            repo.join("entry.py"),
            "from convert import enabled\nprint(enabled(1))\n",
        )
        .unwrap();
        fs::write(
            repo.join("rename.py"),
            "def before(value):\n    return value\n",
        )
        .unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "initial"]);
        let base = String::from_utf8(
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(repo)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let base = base.trim();
        fs::write(
            repo.join("convert.py"),
            "def enabled(value) -> bool:\n    return bool(value)\n",
        )
        .unwrap();
        fs::write(
            repo.join("rename.py"),
            "def after(value):\n    return value\n",
        )
        .unwrap();
        git(&["add", "."]);
        fs::write(
            repo.join("convert.py"),
            "def enabled(value) -> bool:\n    return not value\n",
        )
        .unwrap();
        let dir = repo.to_str().unwrap();
        let diff = run_git_diff(dir, base, true).unwrap();
        let fallback = prepare_staged_source(
            dir,
            base,
            &crate::engine::diff::DiffAnalysis::new(&diff).unwrap(),
            index_snapshot::SnapshotBudget {
                files: 1,
                bytes: u64::MAX,
            },
        )
        .unwrap();
        assert!(fallback.snapshot.is_none());
        assert!(fallback.keep_reference_downgrades_blocking);
        let files = crate::engine::diff::parse_unified_diff(&diff);
        let mut api = crate::commands::api_changes::detect_api_changes(dir, base, &files);
        let proof = api.modified[0].change_evidence.as_ref().unwrap();
        assert_eq!(proof.analysis, ChangeAnalysis::Known);
        assert!(proof.changed_parts.contains(&ChangedPart::Body));
        let mut impact = AppService::new()
            .analyze_context(
                &diff,
                dir,
                &ContextAnalysisOptions {
                    new_side: DiffNewSide::Index,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            impact.changes[0].affected_symbols[0]
                .change_evidence
                .as_ref()
                .unwrap()
                .annotation_only,
            Some(true)
        );
        invalidate_staged_syntax_evidence(&mut api, &mut impact);
        assert_eq!(api.modified.len(), 1);
        for proof in [
            api.modified[0].change_evidence.as_ref().unwrap(),
            impact.changes[0].affected_symbols[0]
                .change_evidence
                .as_ref()
                .unwrap(),
        ] {
            assert_eq!(proof.analysis, ChangeAnalysis::Unknown);
            assert_eq!(
                proof.unknown_reason,
                Some(ChangeUnknownReason::SourceUnavailable)
            );
            assert_eq!(proof.annotation_only, None);
            assert_eq!(proof.call_shape_unchanged, None);
        }
        let base_blobs = super::super::git_input::GitBlobBatch::new(dir, base);
        let rename_report = rename_candidates::collect_rename_candidates(
            dir,
            &files,
            &crate::engine::diff::FileSections::split(&diff),
            &base_blobs,
        );
        assert!(
            rename_report.candidates.iter().any(|candidate| {
                candidate.old.name == "before" && candidate.new.name == "after"
            })
        );
        let mut result = ReviewResult {
            api_changes: api,
            impact,
            rename_candidates: rename_report.candidates,
            rename_candidate_diagnostics: rename_report.diagnostics,
            ..Default::default()
        };
        let original_count = result.rename_candidates.len();
        let blocking = super::hook::build_review_hook_json(&result, dir, false).is_blocking;
        rename_candidates::clear_staged_fallback(&mut result, DiffNewSide::WorkingTree, false);
        assert_eq!(result.rename_candidates.len(), original_count);
        rename_candidates::clear_staged_fallback(&mut result, DiffNewSide::Index, true);
        assert_eq!(result.rename_candidates.len(), original_count);
        rename_candidates::clear_staged_fallback(&mut result, DiffNewSide::Index, false);
        assert!(result.rename_candidates.is_empty());
        assert_eq!(result.rename_candidate_diagnostics.len(), 1);
        let diagnostic = &result.rename_candidate_diagnostics[0];
        assert!(matches!(
            diagnostic.reason,
            crate::models::rename_candidate::RenameDiagnosticReason::SourceUnavailable
        ));
        assert!(
            diagnostic.file.is_none() && diagnostic.side.is_none() && diagnostic.omitted.is_none()
        );
        assert_eq!(
            super::hook::build_review_hook_json(&result, dir, false).is_blocking,
            blocking
        );
    }

    #[test]
    fn swift_protocol_over_budget_staged_review_rejects_worktree_evidence() {
        let temporary = tempfile::tempdir().unwrap();
        let repo = temporary.path();
        crate::commands::tests::common::init_git_repo_for_test(repo);
        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(repo)
                    .status()
                    .unwrap()
                    .success()
            )
        };
        fs::write(repo.join("Point.swift"), "public struct Point {}\n").unwrap();
        fs::write(repo.join("Conformance.swift"), "\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        let base = String::from_utf8(
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(repo)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        fs::write(
            repo.join("Point.swift"),
            "public struct Point {\n public func hash(into value: inout Hasher) {}\n}\n",
        )
        .unwrap();
        git(&["add", "Point.swift"]);
        fs::write(
            repo.join("Conformance.swift"),
            "extension Point: Hashable {}\n",
        )
        .unwrap();
        let dir = repo.to_str().unwrap();
        let diff = run_git_diff(dir, base.trim(), true).unwrap();
        let result = prepare_staged_source(
            dir,
            base.trim(),
            &crate::engine::diff::DiffAnalysis::new(&diff).unwrap(),
            index_snapshot::SnapshotBudget {
                files: 1,
                bytes: u64::MAX,
            },
        );
        let error = result
            .err()
            .expect("Swift must not use a mixed staged/worktree fallback");
        assert!(
            error.to_string().contains("staged Swift review snapshot"),
            "{error:#}"
        );
    }

    #[test]
    fn changed_worktree_or_index_invalidates_review_result() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(repo)
                    .status()
                    .expect("git")
                    .success(),
                "git {args:?}"
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "test"]);
        git(&["config", "user.email", "test@example.com"]);
        fs::write(repo.join("sample.rs"), "pub fn sample() -> i32 { 1 }\n").expect("write");
        git(&["add", "sample.rs"]);
        git(&["commit", "-qm", "initial"]);
        let dir = repo.to_str().expect("utf-8");

        let worktree_diff = run_git_diff(dir, "HEAD", false).expect("initial diff");
        fs::write(repo.join("sample.rs"), "pub fn sample() -> i32 { 2 }\n").expect("write");
        assert!(
            ensure_review_diff_unchanged(dir, Some("HEAD"), false, &worktree_diff, None).is_err()
        );

        git(&["add", "sample.rs"]);
        let staged_diff = run_git_diff(dir, "HEAD", true).expect("staged diff");
        fs::write(repo.join("sample.rs"), "pub fn sample() -> i32 { 3 }\n").expect("write");
        git(&["add", "sample.rs"]);
        assert!(ensure_review_diff_unchanged(dir, Some("HEAD"), true, &staged_diff, None).is_err());

        let staged_diff = run_git_diff(dir, "HEAD", true).expect("updated staged diff");
        let worktree_diff = run_git_diff(dir, "HEAD", false).expect("worktree snapshot");
        fs::write(repo.join("sample.rs"), "pub fn sample() -> i32 { 4 }\n").expect("write");
        assert!(
            ensure_review_diff_unchanged(
                dir,
                Some("HEAD"),
                true,
                &staged_diff,
                Some(&worktree_diff)
            )
            .is_err(),
            "staged が同じでも作業ツリー側の変化は破棄する"
        );
    }

    /// 上限を超えた staged tree はエラーにせず縮退し、申告を出す。作業ツリーの追跡ファイルが
    /// index と同じときだけ、作業ツリーの参照を根拠にした降格をそのまま使う。
    #[test]
    fn staged_snapshot_fallback_keeps_js_signature_sites_blocking() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(repo)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "test"]);
        git(&["config", "user.email", "test@example.com"]);
        let api = "export function isOpen(day: string) { return true; }\nexport function dayLabel(day) { return day; }\n";
        fs::write(repo.join("days.ts"), api).unwrap();
        fs::write(repo.join("badge.ts"), "import { dayLabel } from './days'; dayLabel('mon');\nexport function badge({isOpen}) { return isOpen('mon'); }\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "initial"]);
        let base = git(&["rev-parse", "HEAD"]);
        fs::write(
            repo.join("days.ts"),
            api.replace("day: string)", "day: string, days: string[])"),
        )
        .unwrap();
        git(&["add", "days.ts"]);
        fs::write(repo.join("badge.ts"), "import { dayLabel } from './days'; dayLabel('mon');\nexport function badge({isOpen}) { return !!isOpen; }\n").unwrap();
        let dir = repo.to_str().unwrap();
        let diff = run_git_diff(dir, &base, true).unwrap();
        let prepared = prepare_staged_source(
            dir,
            &base,
            &crate::engine::diff::DiffAnalysis::new(&diff).unwrap(),
            index_snapshot::SnapshotBudget {
                files: 1,
                bytes: u64::MAX,
            },
        )
        .unwrap();
        assert!(prepared.snapshot.is_none());
        assert!(prepared.keep_reference_downgrades_blocking);
        let context = AppService::new()
            .analyze_context(
                &diff,
                dir,
                &crate::models::impact::ContextAnalysisOptions {
                    new_side: crate::models::impact::DiffNewSide::Index,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(
            context
                .changes
                .iter()
                .filter(|change| change.path == "days.ts")
                .flat_map(|change| &change.impacted_callers)
                .any(|caller| caller.path == "badge.ts"),
            "{context:?}"
        );
    }

    #[test]
    fn over_budget_staged_tree_falls_back_and_keeps_downgrades_only_when_clean() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(repo)
                    .status()
                    .expect("git")
                    .success(),
                "git {args:?}"
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "test"]);
        git(&["config", "user.email", "test@example.com"]);
        fs::write(repo.join("a.py"), "def a():\n    return 1\n").expect("write");
        fs::write(repo.join("b.py"), "def b():\n    return 1\n").expect("write");
        git(&["add", "-A"]);
        git(&["commit", "-qm", "initial"]);
        fs::write(repo.join("a.py"), "def a():\n    return 2\n").expect("write");
        git(&["add", "a.py"]);
        let dir = repo.to_str().expect("utf-8");
        // review は解決済みのコミット ID を渡す。
        let base = String::from_utf8(
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(repo)
                .output()
                .expect("rev-parse")
                .stdout,
        )
        .expect("utf-8");
        let base = base.trim();
        let diff = run_git_diff(dir, base, true).expect("staged diff");
        let tiny = index_snapshot::SnapshotBudget {
            files: 1,
            bytes: u64::MAX,
        };

        let clean = prepare_staged_source(
            dir,
            base,
            &crate::engine::diff::DiffAnalysis::new(&diff).unwrap(),
            tiny,
        )
        .expect("no hard error");
        assert!(clean.snapshot.is_none());
        assert!(!clean.keep_reference_downgrades_blocking);
        let notice = clean.notice.expect("fallback must be declared");
        assert_eq!(
            notice.reason,
            crate::models::truncation::TruncationReason::StagedSnapshotUnavailable
        );
        assert!(notice.message.contains("2 files"), "{}", notice.message);
        assert!(
            notice.message.contains("matched the index"),
            "{}",
            notice.message
        );

        // 未ステージの変更があると、作業ツリーの参照は commit される内容と一致しない。
        fs::write(repo.join("b.py"), "def b():\n    return 3\n").expect("write");
        let dirty = prepare_staged_source(
            dir,
            base,
            &crate::engine::diff::DiffAnalysis::new(&diff).unwrap(),
            tiny,
        )
        .expect("no hard error");
        assert!(dirty.snapshot.is_none());
        assert!(dirty.keep_reference_downgrades_blocking);
        assert!(
            dirty
                .notice
                .expect("fallback must be declared")
                .message
                .contains("kept blocking")
        );

        // 対照: 上限内ならスナップショットを作り、申告も降格の取り消しもしない。
        let ready = prepare_staged_source(
            dir,
            base,
            &crate::engine::diff::DiffAnalysis::new(&diff).unwrap(),
            index_snapshot::SnapshotBudget::DEFAULT,
        )
        .expect("snapshot");
        assert!(ready.snapshot.is_some());
        assert!(ready.notice.is_none());
        assert!(!ready.keep_reference_downgrades_blocking);
    }

    #[test]
    fn working_tree_matches_index_counts_submodules_hidden_by_ignore_settings() {
        let upstream = tempfile::tempdir().expect("tempdir");
        let parent = tempfile::tempdir().expect("tempdir");
        let git = |repo: &std::path::Path, args: &[&str]| {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(repo)
                    .status()
                    .expect("git")
                    .success(),
                "git {args:?}"
            );
        };
        for repo in [upstream.path(), parent.path()] {
            git(repo, &["init", "-q"]);
            git(repo, &["config", "user.name", "test"]);
            git(repo, &["config", "user.email", "test@example.com"]);
        }
        fs::write(upstream.path().join("lib.rs"), "pub fn a() {}\n").expect("write");
        git(upstream.path(), &["add", "-A"]);
        git(upstream.path(), &["commit", "-qm", "sub"]);
        git(
            parent.path(),
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                upstream.path().to_str().expect("utf-8"),
                "sub",
            ],
        );
        git(parent.path(), &["commit", "-qm", "initial"]);
        git(parent.path(), &["config", "diff.ignoreSubmodules", "all"]);
        let dir = parent.path().to_str().expect("utf-8");
        // 対照: submodule の中も変えていなければ一致する。
        assert!(working_tree_matches_index(dir));
        // submodule の中だけの変更は、利用者の ignore の設定で隠さない (Issue #377)。
        fs::write(parent.path().join("sub/lib.rs"), "pub fn b() {}\n").expect("write");
        assert!(!working_tree_matches_index(dir));
    }

    #[test]
    fn reference_evidence_staged_fallback_clears_worktree_facts_without_changing_blocking() {
        use std::process::Command;
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(repo)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "test"]);
        git(&["config", "user.email", "test@example.com"]);
        std::fs::create_dir_all(repo.join("pkg")).unwrap();
        std::fs::create_dir_all(repo.join("tests")).unwrap();
        std::fs::write(repo.join("pkg/__init__.py"), "").unwrap();
        std::fs::write(
            repo.join("pkg/api.py"),
            "def entry(value):\n    return value\ndef unused():\n    return 0\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("tests/test_api.py"),
            "from pkg.api import entry\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("pyproject.toml"),
            "[project.scripts]\ndemo = 'pkg.api:entry'\n",
        )
        .unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "initial"]);
        let base = git(&["rev-parse", "HEAD"]);
        std::fs::write(
            repo.join("pkg/api.py"),
            "def entry(value) -> int:\n    return value\ndef unused():\n    return 0\n",
        )
        .unwrap();
        git(&["add", "pkg/api.py"]);
        std::fs::write(
            repo.join("pyproject.toml"),
            "[project.scripts]\ndemo = 'pkg.api:other'\n",
        )
        .unwrap();
        let dir = repo.to_str().unwrap();
        let diff = run_git_diff(dir, &base, true).unwrap();
        let fallback = prepare_staged_source(
            dir,
            &base,
            &crate::engine::diff::DiffAnalysis::new(&diff).unwrap(),
            index_snapshot::SnapshotBudget {
                files: 1,
                bytes: u64::MAX,
            },
        )
        .unwrap();
        assert!(fallback.snapshot.is_none());
        let diff_files = crate::engine::diff::parse_unified_diff(&diff);
        let api = crate::commands::api_changes::detect_api_changes(dir, &base, &diff_files);
        let detection = detect_dead_symbols_with_swift_protocols(
            dir,
            &[repo.join("pkg/api.py")],
            false,
            &SwiftProtocolMethods::default(),
        )
        .unwrap();
        let mut result = ReviewResult {
            api_changes: api,
            dead_symbols: detection.dead,
            test_only_symbols: detection.test_only,
            truncations: vec![fallback.notice.unwrap()],
            ..Default::default()
        };
        assert!(
            result
                .api_changes
                .modified
                .iter()
                .any(|change| change.reference_evidence.is_some())
        );
        assert!(
            result
                .dead_symbols
                .iter()
                .any(|symbol| symbol.reference_evidence.is_some())
        );
        assert!(
            result
                .test_only_symbols
                .iter()
                .any(|symbol| symbol.reference_evidence.is_some())
        );
        let blocking = hook::build_review_hook_json(&result, dir, false)
            .value
            .unwrap()["blocking_categories"]
            .clone();
        let counts = (
            result.api_changes.modified.len(),
            result.dead_symbols.len(),
            result.test_only_symbols.len(),
        );
        let original = result.clone();
        let ready = prepare_staged_source(
            dir,
            &base,
            &crate::engine::diff::DiffAnalysis::new(&diff).unwrap(),
            index_snapshot::SnapshotBudget::DEFAULT,
        )
        .unwrap();
        assert!(ready.snapshot.is_some());
        super::super::reference_evidence::clear_staged_fallback(
            &mut result,
            crate::models::impact::DiffNewSide::Index,
            ready.snapshot.is_some(),
        );
        assert!(
            result
                .api_changes
                .modified
                .iter()
                .any(|change| change.reference_evidence.is_some())
        );
        super::super::reference_evidence::clear_staged_fallback(
            &mut result,
            crate::models::impact::DiffNewSide::WorkingTree,
            false,
        );
        assert!(
            result
                .dead_symbols
                .iter()
                .any(|symbol| symbol.reference_evidence.is_some())
        );
        super::super::reference_evidence::clear_staged_fallback(
            &mut result,
            crate::models::impact::DiffNewSide::Index,
            false,
        );
        assert!(
            result
                .api_changes
                .modified
                .iter()
                .all(|change| change.reference_evidence.is_none())
        );
        assert!(
            result
                .dead_symbols
                .iter()
                .chain(&result.test_only_symbols)
                .all(|symbol| symbol.reference_evidence.is_none())
        );
        assert_eq!(
            counts,
            (
                result.api_changes.modified.len(),
                result.dead_symbols.len(),
                result.test_only_symbols.len()
            )
        );
        assert_eq!(
            result.api_changes.modified[0].no_resolved_internal_callers,
            original.api_changes.modified[0].no_resolved_internal_callers
        );
        assert_eq!(
            hook::build_review_hook_json(&result, dir, false)
                .value
                .unwrap()["blocking_categories"],
            blocking
        );
    }

    /// 縮退時は、参照の状況を根拠にした降格 (mod_closed / mod_compat / rm_dead) を
    /// blocking のバケットへ戻す。それ以外のバケットは動かさない。
    #[test]
    fn reference_based_downgrades_return_to_blocking_buckets() {
        use crate::models::review::{
            CompatibleApiModification, UncertainApiRemoval, UnresolvedApiRemoval,
            UnresolvedRemovalConfidence, UnresolvedRemovalReason,
        };
        let symbol = |name: &str| ApiSymbol {
            inline_module: None,
            name: name.into(),
            kind: "function".into(),
            file: "a.ts".into(),
            refs_internal: 0,
            cfg_availability: None,
            name_lookups: None,
            stale_imports: None,
        };
        let change = |name: &str| ApiSymbolChange {
            change_evidence: None,
            inline_module: None,
            unverified: None,
            name: name.into(),
            kind: "function".into(),
            file: "a.ts".into(),
            old_signature: Some(format!("{name}(a)")),
            new_signature: Some(format!("{name}(a, b)")),
            reference_evidence: None,
            no_resolved_internal_callers: false,
            contract_change: None,
        };
        let mut api = ApiChanges {
            modified: vec![change("modified")],
            modified_closed_in_diff: vec![change("closed")],
            compatible_modified: vec![CompatibleApiModification {
                change_evidence: None,
                inline_module: None,
                name: "compatible".into(),
                kind: "function".into(),
                file: "a.ts".into(),
                old_signature: Some("compatible(a, b?)".into()),
                new_signature: Some("compatible(a)".into()),
                reason: "trailing_optional_params_removed".into(),
            }],
            removed: vec![symbol("removed")],
            removed_dead: vec![symbol("dead")],
            removed_unresolved: vec![UnresolvedApiRemoval {
                symbol: symbol("unresolved"),
                reason: UnresolvedRemovalReason::UnresolvedReceiverTypeDemand,
                confidence: UnresolvedRemovalConfidence::Low,
                references: Vec::new(),
                field_owners: Vec::new(),
            }],
            uncertain_removals: vec![UncertainApiRemoval {
                name: "unverified".into(),
                kind: "function".into(),
                file: "lib.sh".into(),
                line: 0,
                old_signature: "unverified()".into(),
                reason: crate::models::truncation::TruncationReason::ParseErrorRegion,
            }],
            const_value_changes: vec![change("value")],
            ..ApiChanges::default()
        };
        api.removed[0].name_lookups = Some(crate::models::review::NameLookups {
            observed: 1,
            complete: true,
            omitted: 0,
            sites: vec![crate::models::review::NameLookupSite {
                file: "unstaged.py".to_owned(),
                line: 42,
                kind: crate::models::review::NameLookupKind::Dynamic,
            }],
        });
        api.modified[0].kind = "trait".to_owned();
        api.modified[0].unverified = Some(crate::models::review::ApiModificationUnverified {
            reason: crate::models::review::ApiModificationUnverifiedReason::TypeMemberProofFailed,
            first_unproven: Some(crate::models::review::ApiUnprovenSite {
                file: "unstaged.ts".to_owned(),
                line: 42,
                symbol: Some("workingTreeOnly".to_owned()),
            }),
        });
        keep_reference_based_downgrades_blocking(&mut api);
        assert_eq!(
            api.modified[0].unverified.as_ref().unwrap().reason,
            crate::models::review::ApiModificationUnverifiedReason::CompatibilityUnverified
        );
        assert!(
            api.modified[0]
                .unverified
                .as_ref()
                .unwrap()
                .first_unproven
                .is_none()
        );

        let names =
            |items: &[ApiSymbolChange]| items.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&api.modified), ["modified", "closed", "compatible"]);
        assert_eq!(
            api.modified[2].new_signature.as_deref(),
            Some("compatible(a)")
        );
        assert!(api.modified_closed_in_diff.is_empty());
        assert!(api.compatible_modified.is_empty());
        assert_eq!(
            api.removed
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            ["removed", "dead", "unresolved"]
        );
        assert!(api.removed.iter().all(|s| s.name_lookups.is_none()));
        assert!(api.removed_dead.is_empty());
        assert!(api.removed_unresolved.is_empty());
        assert_eq!(api.uncertain_removals.len(), 1);
        assert_eq!(
            names(&api.const_value_changes),
            ["value"],
            "値だけの変更は動かさない"
        );
    }
}

/// 解析へ進まず空結果で打ち切る共通処理 (git 管理外 / 空 diff / CI 言語のみ の 3 経路)。
///
/// `--hook` は通常経路と同じ `review_hook_output` へ通す。`truncations` が空なら
/// `build_review_hook_json` が `None` を返すため従来どおり完全 silent、打ち切りが
/// あったときだけ `trunc` を申告する (informational なので blocking にはならない)。
/// 通常時は `skipped` / `truncations` 以外すべて既定値の `ReviewResult` を 1 行出力する。
///
/// **`--hook` で早期 return して truncations を捨ててはいけない**: 未追跡の巨大ファイルを
/// 除外した結果 diff が空になった場合に「全部見た」と読める沈黙になる。同じ入力で
/// `impact --hook` は `note:` 行で申告するので非対称でもあった。
fn emit_review_short_circuit(
    hook: bool,
    output: OutputOptions,
    dir: &str,
    strict_const_values: bool,
    strict_type_annotations: bool,
    result: ReviewResult,
) -> Result<()> {
    if hook {
        // 解析へ進まない経路なので impact も空 = diff 内の解決判定も要らない。
        if review_hook_output(
            &result,
            dir,
            strict_const_values,
            strict_type_annotations,
            &crate::engine::diff::FileSections::split(""),
            &[],
            &Default::default(),
        )? {
            std::process::exit(1);
        }
        return Ok(());
    }

    let text = serialize_cli_document(&result, output)?;
    write_cli_output(text)
}

/// dead symbol 検出フェーズの入力。引数が多いため `CmdAstOpts` と同じく struct にまとめる。
struct ReviewDeadSymbolsOpts<'a, 'diff> {
    dir: &'a str,
    analysis: &'a crate::engine::diff::DiffAnalysis<'diff>,
    framework_globs: &'a [String],
    extra_exclude_dirs: &'a [String],
    extra_exclude_globs: &'a [String],
    dead_scope: crate::cli::DeadScope,
    hook: bool,
    include_wip_dead: bool,
    /// 同一 diff で新規 export されたシンボル (WIP dead 抑止の判定材料)。
    api_added: &'a [ApiSymbol],
    swift_protocols: &'a SwiftProtocolMethods,
}

/// dead symbol 検出 (framework プリセット + ユーザ指定 exclude を適用)。
/// review では vendor / tests / build を常に除外する固定挙動。
/// 必要になった段階で dead-code と同様の --include-* オプションを追加する。
///
/// `dir` を canonicalize できない場合は空結果 (エラーにしない)。
/// `review` の dead-symbol フェーズの結果。
struct ReviewDeadSymbols {
    dead: Vec<DeadSymbol>,
    test_only: Vec<DeadSymbol>,
    external_entry: Vec<DeadSymbol>,
    unverified: Vec<DeadSymbol>,
    /// 参照カウントの走査対象から外れた「解析できないソース」の申告。
    /// dead が 1 件も無ければ誤検出のしようが無いので空 (走査自体を行わない)。
    truncations: Vec<crate::models::truncation::TruncationInfo>,
}

fn review_dead_symbols(opts: &ReviewDeadSymbolsOpts<'_, '_>) -> Result<ReviewDeadSymbols> {
    let Ok(canonical_dir) = std::fs::canonicalize(opts.dir) else {
        return Ok(ReviewDeadSymbols {
            dead: Vec::new(),
            test_only: Vec::new(),
            external_entry: Vec::new(),
            unverified: Vec::new(),
            truncations: Vec::new(),
        });
    };

    let default_excludes = resolve_dead_code_excludes(false, false, false);
    let mut excludes: Vec<&str> = default_excludes.to_vec();
    for name in opts.extra_exclude_dirs {
        excludes.push(name.as_str());
    }
    let mut combined_globs: Vec<&str> = opts.framework_globs.iter().map(String::as_str).collect();
    for pat in opts.extra_exclude_globs {
        combined_globs.push(pat.as_str());
    }
    let files = filter_diff_files_for_dead_code(
        &canonical_dir,
        opts.analysis.files(),
        &excludes,
        &combined_globs,
        None,
    )?;
    let detection =
        detect_dead_symbols_with_swift_protocols(opts.dir, &files, false, opts.swift_protocols)?;
    let (dead_symbols, test_only_symbols) = (detection.dead, detection.test_only);
    // dead-scope=touched-symbols: 宣言行が diff の `+` 行と重ならない dead を除外。
    // `--hook` のデフォルトで「changed file 内の元から存在した dead」の
    // ノイズを抑える (Issue: zod-inferred-types-pre-existing-dead)。
    let dead_symbols = if matches!(opts.dead_scope, crate::cli::DeadScope::TouchedSymbols) {
        filter_dead_by_touched_symbols(opts.dir, dead_symbols, opts.analysis)
    } else {
        dead_symbols
    };
    // WIP dead 抑止: 同一 diff で新規 export された (= api_changes.added に挙がる)
    // シンボルは「多段実装中に consumer 結線が後続コミット予定」の純粋ヘルパー追加
    // 等に該当しうるため、`review --hook` のデフォルトで dead 警告から外す。
    // `--include-wip-dead` で旧挙動 (全 dead を返す) に戻せる。`--hook` 無しの通常
    // `review` JSON では従来通り全 dead を残す ― レビュアーが api.added と dead の
    // 両者を見て総合判断する想定で、自動 hook ノイズ抑止のスコープを外している
    // (Issue 2026-06-25-wip-dead-symbol-during-incremental-impl)。
    let dead_symbols = if opts.hook && !opts.include_wip_dead {
        filter_dead_by_wip_added(dead_symbols, opts.api_added)
    } else {
        dead_symbols
    };

    // 解析できないソース (`.vue` / `.svelte` 等) があると、その中の参照を数えられないまま
    // dead と断定してしまう (生きているシンボルを dead と報告する最悪方向の誤り)。
    // ただし dead が 1 件も無ければ誤検出のしようが無いので、その場合は
    // 追加のディレクトリ走査を行わない (`--hook` のホットパスにコストを足さない)。
    let mut truncations = if dead_symbols.is_empty() && test_only_symbols.is_empty() {
        Vec::new()
    } else {
        crate::engine::refs::collect_files_scan_with_excludes(
            &canonical_dir,
            None,
            &excludes,
            &combined_globs,
            crate::engine::refs::FileScanOptions::default(),
        )
        .map(|collection| collection.unanalyzable_truncations(&canonical_dir))
        .unwrap_or_default()
    };
    // 参照を数えられなかったファイル (読み込み・構文解析の失敗) は、dead を保留した結果
    // dead が 0 件でも申告する (「全部数えた」と読めないように)。
    truncations.extend(detection.generated_undetermined);
    truncations.extend(detection.uncounted);

    Ok(ReviewDeadSymbols {
        dead: dead_symbols,
        test_only: test_only_symbols,
        external_entry: detection.external_entry,
        unverified: detection.unverified,
        truncations,
    })
}

#[cfg(test)]
mod review_command_tests {
    use super::*;

    /// `--hook` の短絡は 3 経路 (git 管理外 / 空 diff / CI 言語のみ) すべてで無出力 Ok。
    #[test]
    fn short_circuit_is_silent_under_hook() {
        emit_review_short_circuit(
            true,
            OutputOptions::default(),
            ".",
            false,
            false,
            ReviewResult::default(),
        )
        .expect("hook short-circuit must succeed");
        emit_review_short_circuit(
            true,
            OutputOptions::default(),
            ".",
            false,
            false,
            ReviewResult {
                skipped: Some(crate::models::skip::SkipInfo::not_git_repository()),
                ..Default::default()
            },
        )
        .expect("hook short-circuit must succeed");
    }

    /// dir を canonicalize できない場合、dead 検出はエラーではなく空結果で返す。
    #[test]
    fn dead_symbols_are_empty_when_dir_cannot_be_canonicalized() {
        let opts = ReviewDeadSymbolsOpts {
            dir: "/nonexistent/astro-sight/review/dir",
            analysis: &crate::engine::diff::DiffAnalysis::new("").unwrap(),
            framework_globs: &[],
            extra_exclude_dirs: &[],
            extra_exclude_globs: &[],
            dead_scope: crate::cli::DeadScope::All,
            hook: false,
            include_wip_dead: false,
            api_added: &[],
            swift_protocols: &SwiftProtocolMethods::default(),
        };

        let phase = review_dead_symbols(&opts).expect("missing dir must not be an error");
        assert!(phase.dead.is_empty());
        assert!(phase.test_only.is_empty());
        // dir が存在しない = 走査もできないので申告も空
        assert!(phase.truncations.is_empty());
    }
}
