use anyhow::{Result, bail};

use crate::doctor;
use crate::error::{AstroError, ErrorCode};
use crate::models::cochange::CoChangeOptions;
use crate::service::{AppService, AstParams};

/// session リクエストの `max_results` / `token_budget` を解決する。
/// 不正値は他の入力検証と同じ `INVALID_REQUEST` にする。
fn resolve_refs_limits(
    req: &crate::models::request::AstgenRequest,
) -> Result<crate::models::result_summary::ResultLimits> {
    crate::models::result_summary::resolve_limits(
        req.max_results.as_ref(),
        req.token_budget.as_ref(),
    )
    .map_err(|m| AstroError::new(ErrorCode::InvalidRequest, m).into())
}

pub fn handle_request(
    service: &AppService,
    req: crate::models::request::AstgenRequest,
) -> Result<serde_json::Value> {
    use crate::models::request::Command;

    let include_generated = req.include_generated.unwrap_or_default();
    match req.command {
        Command::ScanSymbols => Ok(serde_json::to_value(service.scan_symbols(
            req.dir.as_deref().unwrap_or("."),
            req.source_files.as_deref(),
        )?)?),
        Command::SplitIdentifier => {
            let names = req
                .names
                .or_else(|| req.name.map(|n| vec![n]))
                .ok_or_else(|| {
                    AstroError::new(ErrorCode::InvalidRequest, "name or names is required")
                })?;
            if names.len() > 10_000 || names.iter().any(|n| n.len() > 1024) {
                return Err(AstroError::new(
                    ErrorCode::InvalidRequest,
                    "identifier input exceeds limits",
                )
                .into());
            }
            Ok(
                serde_json::json!({"parts":names.iter().map(|s|crate::vocabulary::split_identifier(s)).collect::<Vec<_>>()}),
            )
        }
        Command::Metrics => Ok(serde_json::to_value(service.analyze_metrics_for_output(
            &crate::models::metrics::MetricsOptions {
                dir: req.dir.unwrap_or_else(|| ".".into()),
                glob: req.glob,
                component: req.component,
                component_depth: req.component_depth.unwrap_or(1),
                include_generated,
                base: req.base,
            },
        )?)?),
        Command::Ast => {
            let params = AstParams {
                path: &req.path,
                line: req.line,
                col: req.column,
                end_line: req.end_line,
                end_col: req.end_column,
                depth: req.depth.unwrap_or(3),
                context_lines: req.context_lines.unwrap_or(3),
            };
            let response = service.extract_ast(&params)?;
            Ok(serde_json::to_value(response)?)
        }
        Command::Symbols => {
            let response = service.extract_symbols_with_query(&req.path, req.query.as_deref())?;
            let compact = response.to_compact_symbols(false);
            Ok(serde_json::to_value(compact)?)
        }
        Command::Doctor => {
            let report = doctor::run_doctor();
            Ok(serde_json::to_value(report)?)
        }
        Command::Calls => {
            let result = service.extract_calls(&req.path, req.function.as_deref())?;
            Ok(serde_json::to_value(result.to_compact())?)
        }
        Command::Refs => {
            let dir = req.dir.as_deref().unwrap_or(".");
            if let Some(names) = &req.names {
                let filtered: Vec<String> = names
                    .iter()
                    .map(|name| name.trim().to_string())
                    .filter(|name| !name.is_empty())
                    .collect();
                if filtered.is_empty() {
                    return Err(AstroError::new(
                        ErrorCode::InvalidRequest,
                        "One of name or names is required",
                    )
                    .into());
                }
                let limits = resolve_refs_limits(&req)?;
                let mut results = service.find_references_batch_with_generated(
                    &filtered,
                    dir,
                    req.glob.as_deref(),
                    include_generated,
                )?;
                // 出力件数の上限は表現層の責務。session も CLI と同じ既定値を適用する
                // (エージェントが消費する面なので、ここだけ無制限だと同じ爆発が起きる)。
                crate::output::limit::apply_refs_batch_limits_json(&mut results, limits)?;
                Ok(serde_json::to_value(results)?)
            } else if let Some(name) = req.name.as_deref().map(str::trim).filter(|n| !n.is_empty())
            {
                let limits = resolve_refs_limits(&req)?;
                let mut result = service.find_references_with_generated(
                    name,
                    dir,
                    req.glob.as_deref(),
                    include_generated,
                )?;
                crate::output::limit::apply_refs_limits_json(&mut result, limits)?;
                Ok(serde_json::to_value(result)?)
            } else {
                Err(AstroError::new(
                    ErrorCode::InvalidRequest,
                    "One of name or names is required",
                )
                .into())
            }
        }
        Command::Context => {
            let dir = req.dir.as_deref().unwrap_or(".");
            let diff_input = req.diff.as_deref().unwrap_or("");
            let options = crate::models::impact::ContextAnalysisOptions {
                exclude_dirs: req.exclude_dirs.clone(),
                exclude_globs: req.exclude_globs.clone(),
                ..Default::default()
            };
            let result = service.analyze_context(diff_input, dir, &options)?;
            Ok(serde_json::to_value(result)?)
        }
        Command::Imports => {
            let result = service.extract_imports(&req.path)?;
            Ok(serde_json::to_value(result)?)
        }
        Command::Lint => {
            let rules = req.rules.as_deref().unwrap_or(&[]);
            let result = service.lint_file(&req.path, rules)?;
            Ok(serde_json::to_value(result)?)
        }
        Command::Sequence => {
            let result = service.generate_sequence(&req.path, req.function.as_deref())?;
            Ok(serde_json::to_value(result)?)
        }
        Command::Cochange => {
            let dir = req.dir.as_deref().unwrap_or(".");
            let defaults = CoChangeOptions::default();
            let source_files = req.source_files.clone().unwrap_or_default();
            if source_files.is_empty() {
                bail!(crate::error::AstroError::new(
                    crate::error::ErrorCode::InvalidRequest,
                    "cochange (blame mode) requires source_files".to_string(),
                ));
            }
            let opts = CoChangeOptions {
                source_files,
                base: req.base.clone(),
                min_confidence: req.min_confidence.unwrap_or(defaults.min_confidence),
                min_samples: req.min_samples.unwrap_or(defaults.min_samples),
                max_files_per_commit: req
                    .max_files_per_commit
                    .unwrap_or(defaults.max_files_per_commit),
                // refs / dead-code と同じ opt-out フラグを共有する。除外の対象と判定は
                // 独立だが、「generated を特別扱いしない」という利用者の意図は共通。
                include_generated,
                ..defaults
            };
            let result = service.analyze_cochange(dir, &opts)?;
            Ok(serde_json::to_value(result)?)
        }
    }
}
