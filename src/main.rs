use anyhow::Result;
use clap::Parser;
use std::any::Any;
use std::io::{self, Write};
use tracing::info;

use astro_sight::cli::{Cli, Commands};
use astro_sight::commands::{
    self, BatchSymbolsOpts, CmdAstOpts, CmdContextOpts, CmdDeadCodeOpts, CmdImpactOpts,
    CmdReviewOpts, CmdSymbolsDirOpts, batch_ast, batch_calls, batch_imports, batch_lint,
    batch_sequence, batch_symbols, cmd_ast, cmd_calls, cmd_cochange, cmd_context,
    cmd_dead_code_with_swift_protocols, cmd_doctor, cmd_impact, cmd_imports, cmd_lint, cmd_mcp,
    cmd_refs, cmd_refs_batch, cmd_review_with_swift_protocols, cmd_sequence, cmd_session,
    cmd_symbols, cmd_symbols_dir,
};
use astro_sight::config::ConfigService;
use astro_sight::error::{AstroError, ErrorCode};
use astro_sight::models::result_summary::{MIN_TOKEN_BUDGET, ResultLimits, parse_limit_arg};
use astro_sight::output::OutputOptions;
use astro_sight::service::AppService;

// dhat-heap feature 有効時のみヒーププロファイラを差し込む。
// 実行後に `dhat-heap.json` が書き出されるので dh_view.html で可視化する。
#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

// それ以外では mimalloc を採用する。macOS の libmalloc は短命 heap の断片化が
// 激しく、大規模リポジトリの impact 解析で RSS が数 GB に膨らむ主要因になるため。
// mimalloc は thread-local caching と小オブジェクト合体でフットプリントを大きく抑える。
#[cfg(not(feature = "dhat-heap"))]
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

// ---------------------------------------------------------------------------
// エントリーポイント
// ---------------------------------------------------------------------------

fn main() {
    // mimalloc に idle ページを即 OS へ返却させる。短命 allocation を大量に行う
    // impact streaming Pass で、chunk 完了後の free が RSS に即反映されるようにする。
    // SAFETY: clap parse よりも前、シングルスレッド状態で設定しているため環境変数
    // の更新は他スレッドと競合しない。
    #[cfg(not(feature = "dhat-heap"))]
    unsafe {
        if std::env::var_os("MI_PURGE_DELAY").is_none() {
            std::env::set_var("MI_PURGE_DELAY", "0");
        }
        if std::env::var_os("MI_ABANDONED_PAGE_PURGE").is_none() {
            std::env::set_var("MI_ABANDONED_PAGE_PURGE", "1");
        }
    }

    install_broken_pipe_panic_hook();

    // rayon のグローバルプール (dead-code の member liveness などが使う) のスタックも、
    // アプリが作るほかのワーカーと同じ 8 MiB にそろえる。スレッド数は既定のまま。
    let _ = rayon::ThreadPoolBuilder::new()
        .stack_size(astro_sight::engine::WORKER_STACK_SIZE)
        .build_global();

    let cli = Cli::parse();

    #[cfg(feature = "dhat-heap")]
    let _profiler = should_start_dhat_heap(&cli.command).then(dhat::Profiler::new_heap);

    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(cli))) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            let (code, message) = commands::classify_error(&e);
            let exit_code = if code == "REVIEW_INPUT_CHANGED" { 2 } else { 1 };
            let error = serde_json::json!({
                "error": { "code": code, "message": message }
            });
            if let Err(write_error) = write_json_error(&error) {
                if write_error.kind() == io::ErrorKind::BrokenPipe {
                    std::process::exit(0);
                }
                eprintln!("failed to write error output: {write_error}");
            }
            std::process::exit(exit_code);
        }
        Err(payload) => {
            if is_broken_pipe_panic_payload(payload.as_ref()) {
                std::process::exit(0);
            }
            std::panic::resume_unwind(payload);
        }
    }
}

fn install_broken_pipe_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if is_broken_pipe_panic_payload(info.payload()) {
            return;
        }
        default_hook(info);
    }));
}

fn write_json_error(error: &serde_json::Value) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    let line = serde_json::to_string(error).unwrap_or_else(|_| {
        r#"{"error":{"code":"INTERNAL_ERROR","message":"failed to serialize error"}}"#.to_string()
    });
    writeln!(stdout, "{line}")
}

fn panic_payload_message(payload: &(dyn Any + Send)) -> Option<&str> {
    if let Some(message) = payload.downcast_ref::<&str>() {
        Some(message)
    } else {
        payload.downcast_ref::<String>().map(String::as_str)
    }
}

fn is_broken_pipe_panic_payload(payload: &(dyn Any + Send)) -> bool {
    panic_payload_message(payload).is_some_and(|message| {
        message.contains("failed printing to stdout") && message.contains("Broken pipe")
    })
}

#[cfg(feature = "dhat-heap")]
fn should_start_dhat_heap(command: &Commands) -> bool {
    // hook モードは stop hook の出力契約を優先し、DHAT の stderr 要約を混ぜない。
    !matches!(
        command,
        Commands::Impact { hook: true, .. } | Commands::Review { hook: true, .. }
    )
}

// ---------------------------------------------------------------------------
// 入力解決ヘルパー
// ---------------------------------------------------------------------------

enum PathInput {
    Single(String),
    Batch(Vec<String>),
}

enum NameInput {
    Single(String),
    Batch(Vec<String>),
}

fn resolve_names(name: Option<&str>, names: Option<&str>) -> Result<NameInput> {
    if let Some(n) = name {
        let trimmed = n.trim();
        if trimmed.is_empty() {
            return Err(
                AstroError::new(ErrorCode::InvalidRequest, "--name must not be empty").into(),
            );
        }
        Ok(NameInput::Single(trimmed.to_string()))
    } else if let Some(ns) = names {
        let list: Vec<String> = ns
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if list.is_empty() {
            return Err(AstroError::new(
                ErrorCode::InvalidRequest,
                "--names must contain at least one symbol name",
            )
            .into());
        }
        Ok(NameInput::Batch(list))
    } else {
        Err(AstroError::new(
            ErrorCode::InvalidRequest,
            "One of --name or --names is required",
        )
        .into())
    }
}

/// `--max-results` / `--token-budget` を解決する。
///
/// 不正値は `InvalidRequest` にする (clap の型エラーだと機械可読なエラーコードにならず、
/// 他の入力検証エラーと扱いが揃わないため)。
fn resolve_result_limits(max_results: &str, token_budget: &str) -> Result<ResultLimits> {
    let max_results = parse_limit_arg(max_results, "--max-results", 0)
        .map_err(|m| AstroError::new(ErrorCode::InvalidRequest, m))?;
    let token_budget = parse_limit_arg(token_budget, "--token-budget", MIN_TOKEN_BUDGET)
        .map_err(|m| AstroError::new(ErrorCode::InvalidRequest, m))?;
    Ok(ResultLimits {
        max_results,
        token_budget,
    })
}

fn resolve_paths(
    path: Option<&str>,
    paths: Option<&str>,
    paths_file: Option<&str>,
) -> Result<PathInput> {
    if let Some(p) = path {
        Ok(PathInput::Single(p.to_string()))
    } else if let Some(ps) = paths {
        let list: Vec<String> = ps
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if list.is_empty() {
            return Err(AstroError::new(
                ErrorCode::InvalidRequest,
                "--paths must contain at least one path",
            )
            .into());
        }
        Ok(PathInput::Batch(list))
    } else if let Some(pf) = paths_file {
        let list = commands::read_paths_file_limited(pf, commands::MAX_INPUT_SIZE)?;
        if list.is_empty() {
            return Err(AstroError::new(
                ErrorCode::InvalidRequest,
                "--paths-file must contain at least one path",
            )
            .into());
        }
        Ok(PathInput::Batch(list))
    } else {
        Err(AstroError::new(
            ErrorCode::InvalidRequest,
            "One of --path, --paths, or --paths-file is required",
        )
        .into())
    }
}

// ---------------------------------------------------------------------------
// コマンドディスパッチ
// ---------------------------------------------------------------------------
fn handle_early_command(command: &Commands) -> Result<bool> {
    match command {
        Commands::Init { path } => {
            let config_path = if let Some(path) = path {
                ConfigService::generate_at(path)?;
                path.clone()
            } else {
                ConfigService::generate_default()?;
                ConfigService::default_path()
            };
            eprintln!("Configuration file created at: {}", config_path.display());
            Ok(true)
        }
        Commands::SkillInstall { target } => {
            astro_sight::skill::install(target)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn initialize_logging(cli: &Cli, config: &astro_sight::config::Config) -> Result<()> {
    if (cli.debug || config.debug)
        && let Err(error) = astro_sight::logger::init(config)
    {
        eprintln!("warning: failed to initialize logging (continuing without it): {error}");
    }
    Ok(())
}

fn run(cli: Cli) -> Result<()> {
    if handle_early_command(&cli.command)? {
        return Ok(());
    }

    // 設定は 1 度だけ読み、ログ初期化と出力フォーマット解決の両方に使う。
    let config = ConfigService::load(cli.config.as_deref())?;
    initialize_logging(&cli, &config)?;
    // 優先順位: CLI `--format` > config.toml の `format` > json。
    let output = OutputOptions::resolve(cli.format, config.format, cli.pretty);
    // CLI opt-in wins over the config default. The legacy environment opt-out is
    // still honoured inside the file collector for backward compatibility.
    let include_generated = cli.include_generated || !config.skip_generated;

    // カレントディレクトリと入力パラメータを含めてコマンド実行を記録する
    let cwd = std::env::current_dir().unwrap_or_default();
    info!(
        command = ?cli.command,
        cwd = %cwd.display(),
        "🚀 command invoked"
    );

    let service = AppService::new();
    let start = std::time::Instant::now();

    let result = dispatch_command(
        &service,
        cli.command,
        output,
        include_generated,
        &config.swift_protocol_methods,
    );

    let elapsed = start.elapsed();
    info!(
        elapsed_ms = elapsed.as_millis() as u64,
        "⏱️ command finished"
    );

    result
}

fn dispatch_command(
    service: &AppService,
    command: Commands,
    output: OutputOptions,
    include_generated: bool,
    swift_protocols: &astro_sight::config::SwiftProtocolMethods,
) -> Result<()> {
    match command {
        Commands::Metrics {
            dir,
            glob,
            component,
            component_depth,
            base,
        } => {
            let result =
                service.analyze_metrics(&astro_sight::models::metrics::MetricsOptions {
                    dir,
                    glob,
                    component,
                    component_depth,
                    include_generated,
                    base,
                })?;
            print!("{}", commands::serialize_cli_document(&result, output)?);
            Ok(())
        }
        Commands::Ast {
            path,
            paths,
            paths_file,
            line,
            col,
            end_line,
            end_col,
            depth,
            context,
            full,
            no_cache,
        } => {
            let input = resolve_paths(path.as_deref(), paths.as_deref(), paths_file.as_deref())?;
            match input {
                PathInput::Single(p) => {
                    let opts = CmdAstOpts {
                        path: &p,
                        line,
                        col,
                        end_line,
                        end_col,
                        depth,
                        context_lines: context,
                        full,
                        no_cache,
                        output,
                    };
                    cmd_ast(service, &opts)
                }
                PathInput::Batch(ps) => batch_ast(service, &ps, depth, context, full, output),
            }
        }
        Commands::Symbols {
            path,
            paths,
            paths_file,
            dir,
            glob,
            query,
            doc,
            full,
            no_cache,
        } => {
            if let Some(d) = &dir {
                let opts = CmdSymbolsDirOpts {
                    dir: d,
                    glob: glob.as_deref(),
                    include_generated,
                    doc,
                    full,
                    query: query.as_deref(),
                    output,
                };
                cmd_symbols_dir(service, &opts)
            } else {
                let input =
                    resolve_paths(path.as_deref(), paths.as_deref(), paths_file.as_deref())?;
                match input {
                    PathInput::Single(p) => {
                        cmd_symbols(service, &p, no_cache, output, doc, full, query.as_deref())
                    }
                    PathInput::Batch(ps) => batch_symbols(
                        service,
                        &ps,
                        BatchSymbolsOpts {
                            doc,
                            full,
                            dir: None,
                            skipped: None,
                            truncations: Vec::new(),
                            query: query.as_deref(),
                            output,
                        },
                    ),
                }
            }
        }
        Commands::Calls {
            path,
            paths,
            paths_file,
            function,
        } => {
            let input = resolve_paths(path.as_deref(), paths.as_deref(), paths_file.as_deref())?;
            match input {
                PathInput::Single(p) => cmd_calls(service, &p, function.as_deref(), output),
                PathInput::Batch(ps) => batch_calls(service, &ps, function.as_deref(), output),
            }
        }
        Commands::Imports {
            path,
            paths,
            paths_file,
        } => {
            let input = resolve_paths(path.as_deref(), paths.as_deref(), paths_file.as_deref())?;
            match input {
                PathInput::Single(p) => cmd_imports(service, &p, output),
                PathInput::Batch(ps) => batch_imports(service, &ps, output),
            }
        }
        Commands::Lint {
            path,
            paths,
            paths_file,
            rules,
            rules_dir,
        } => {
            let loaded_rules = if let Some(rules_path) = &rules {
                astro_sight::engine::lint::load_rules_from_file(rules_path)?
            } else if let Some(dir) = &rules_dir {
                astro_sight::engine::lint::load_rules_from_dir(dir)?
            } else {
                return Err(AstroError::new(
                    ErrorCode::InvalidRequest,
                    "One of --rules or --rules-dir is required",
                )
                .into());
            };

            let input = resolve_paths(path.as_deref(), paths.as_deref(), paths_file.as_deref())?;
            match input {
                PathInput::Single(p) => cmd_lint(service, &p, &loaded_rules, output),
                PathInput::Batch(ps) => batch_lint(service, &ps, &loaded_rules, output),
            }
        }
        Commands::Sequence {
            path,
            paths,
            paths_file,
            function,
        } => {
            let input = resolve_paths(path.as_deref(), paths.as_deref(), paths_file.as_deref())?;
            match input {
                PathInput::Single(p) => cmd_sequence(service, &p, function.as_deref(), output),
                PathInput::Batch(ps) => batch_sequence(service, &ps, function.as_deref(), output),
            }
        }
        Commands::Refs {
            name,
            names,
            dir,
            glob,
            max_results,
            token_budget,
        } => {
            let limits = resolve_result_limits(&max_results, &token_budget)?;
            match resolve_names(name.as_deref(), names.as_deref())? {
                NameInput::Single(n) => cmd_refs(
                    service,
                    &n,
                    &dir,
                    glob.as_deref(),
                    include_generated,
                    limits,
                    output,
                ),
                NameInput::Batch(ns) => cmd_refs_batch(
                    service,
                    &ns,
                    &dir,
                    glob.as_deref(),
                    include_generated,
                    limits,
                    output,
                ),
            }
        }
        Commands::Review {
            dir,
            diff,
            diff_file,
            git,
            base,
            staged,
            rust_type_evidence,
            min_confidence,
            cochange_min_samples,
            hook,
            framework,
            exclude_dirs,
            exclude_globs,
            dead_scope,
            strict_public_const_values,
            strict_public_type_annotations,
            include_wip_dead,
        } => {
            // --hook 指定時、未指定なら touched-symbols に降格して
            // 「changed file 内の元から存在した dead」のノイズを抑える。
            let resolved_dead_scope = dead_scope.unwrap_or(if hook {
                astro_sight::cli::DeadScope::TouchedSymbols
            } else {
                astro_sight::cli::DeadScope::All
            });
            let opts = CmdReviewOpts {
                dir: &dir,
                diff: diff.as_deref(),
                diff_file: diff_file.as_deref(),
                git,
                base: base.as_deref(),
                staged,
                rust_type_evidence: rust_type_evidence.as_deref(),
                min_confidence,
                cochange_min_samples,
                output,
                hook,
                framework: framework.as_deref(),
                extra_exclude_dirs: &exclude_dirs,
                extra_exclude_globs: &exclude_globs,
                dead_scope: resolved_dead_scope,
                strict_public_const_values,
                strict_public_type_annotations,
                include_wip_dead,
                include_generated,
            };
            cmd_review_with_swift_protocols(service, &opts, swift_protocols)
        }
        cmd @ Commands::Cochange { .. } => {
            dispatch_cochange(service, cmd, output, include_generated)
        }
        Commands::Context {
            dir,
            diff,
            diff_file,
            git,
            base,
            staged,
            rust_type_evidence,
            exclude_dirs,
            exclude_globs,
        } => cmd_context(
            service,
            &CmdContextOpts {
                dir: &dir,
                diff: diff.as_deref(),
                diff_file: diff_file.as_deref(),
                git,
                base: base.as_deref(),
                staged,
                rust_type_evidence: rust_type_evidence.as_deref(),
                output,
                exclude_dirs: &exclude_dirs,
                exclude_globs: &exclude_globs,
            },
        ),
        Commands::Impact {
            dir,
            git,
            base,
            staged,
            rust_type_evidence,
            hook,
            exclude_dirs,
            exclude_globs,
        } => cmd_impact(
            service,
            &CmdImpactOpts {
                dir: &dir,
                git,
                base: base.as_deref(),
                staged,
                rust_type_evidence: rust_type_evidence.as_deref(),
                hook,
                output,
                exclude_dirs: &exclude_dirs,
                exclude_globs: &exclude_globs,
            },
        ),
        Commands::DeadCode {
            dir,
            glob,
            diff,
            diff_file,
            git,
            base,
            staged,
            include_vendor,
            include_tests,
            include_build,
            framework,
            exclude_dirs,
            exclude_globs,
            dead_scope,
        } => cmd_dead_code_with_swift_protocols(
            &CmdDeadCodeOpts {
                dir: &dir,
                glob: glob.as_deref(),
                diff: diff.as_deref(),
                diff_file: diff_file.as_deref(),
                git,
                base: base.as_deref(),
                staged,
                include_vendor,
                include_tests,
                include_build,
                framework: framework.as_deref(),
                extra_exclude_dirs: &exclude_dirs,
                extra_exclude_globs: &exclude_globs,
                output,
                dead_scope,
                include_generated,
            },
            swift_protocols,
        ),
        Commands::Doctor => cmd_doctor(output),
        Commands::Session => cmd_session(output),
        Commands::Mcp => cmd_mcp(output),
        Commands::Init { .. } | Commands::SkillInstall { .. } => unreachable!("handled above"),
    }
}

/// `cochange` サブコマンドの処理。`BlameSourceResolution` の解決、`ignore_merges` の等価簡約、
/// 24 フィールドの `CoChangeOptions` 構築を担う。`dispatch_command` の 1 arm が肥大化するのを
/// 避けるため variant ごと受け取り内部で destructure する。
fn dispatch_cochange(
    service: &AppService,
    command: Commands,
    output: OutputOptions,
    include_generated: bool,
) -> Result<()> {
    let Commands::Cochange {
        dir,
        git,
        base,
        paths,
        paths_file,
        min_confidence,
        min_score,
        min_samples,
        max_files_per_commit,
        commit_size_pivot,
        exclude_globs,
        max_source_files,
        rename,
        copy,
        // `--ignore-merges` は `--include-merges` と conflicts_with で排他、かつ
        // `CoChangeOptions::default().ignore_merges == true` のため、下の `resolved_ignore_merges`
        // は `!include_merges` に等価簡約できる。フラグ値自体は使わない。
        ignore_merges: _,
        include_merges,
        max_blame_commits,
        timeout_secs,
        no_smoothing,
        smoothing_alpha,
        smoothing_beta,
        min_denominator,
        history_limit,
        per_source_limit,
        author_unit_window_days,
    } = command
    else {
        unreachable!("dispatch_cochange must be called with Commands::Cochange");
    };

    let (source_files, cochange_skip) = match astro_sight::commands::resolve_blame_source_files(
        &dir,
        git,
        base.as_deref(),
        paths.as_deref(),
        paths_file.as_deref(),
        &exclude_globs,
    )? {
        astro_sight::commands::BlameSourceResolution::Files(f) => (f, None),
        astro_sight::commands::BlameSourceResolution::Skipped(s) => (Vec::new(), Some(s)),
    };
    // 既定 true。`--include-merges` で旧挙動 (false) に戻す。`--ignore-merges` は既定値と同値の
    // no-op かつ `--include-merges` と排他なので、resolved 値は `!include_merges` で表現できる。
    let resolved_ignore_merges = !include_merges;
    let opts = astro_sight::models::cochange::CoChangeOptions {
        source_files,
        base,
        min_confidence,
        min_score,
        min_samples,
        max_files_per_commit,
        commit_size_pivot,
        exclude_globs,
        include_generated,
        max_source_files,
        rename,
        copy,
        ignore_merges: resolved_ignore_merges,
        max_blame_commits,
        timeout_secs,
        smoothing_alpha,
        smoothing_beta,
        disable_smoothing: no_smoothing,
        min_denominator,
        history_limit,
        per_source_limit,
        author_unit_window_days,
        // standalone の cochange は作業ツリーとの差分で起点を選ぶ (`--staged` は持たない)。
        changed_lines_from_index: false,
    };
    cmd_cochange(service, &dir, &opts, output, cochange_skip)
}
