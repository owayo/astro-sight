use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Result;

use crate::engine::{parser, refs, symbols};
use crate::git_support::normalize_workspace_separators;
use crate::models::metrics::*;

pub(crate) mod comparison;
mod graph;
mod js_config;
mod resolve;
mod rust_modules;

fn parse_source(source: &[u8], lang: crate::language::LangId) -> Result<tree_sitter::Tree> {
    #[cfg(test)]
    tests::PARSES.set(tests::PARSES.get() + 1);
    parser::parse_source(source, lang)
}

struct RustAnalysis {
    functions: Vec<FunctionComplexity>,
    declarations: Vec<resolve::RustDeclaration>,
}

fn functions(
    root: tree_sitter::Node<'_>,
    source: &[u8],
    lang: crate::language::LangId,
) -> Result<Vec<FunctionComplexity>> {
    let extracted = symbols::list_symbols(root, source, lang)?;
    let mut functions = Vec::new();
    let mut pending: Vec<_> = extracted.iter().rev().collect();
    while let Some(symbol) = pending.pop() {
        if let Some(complexity) = symbol.complexity {
            functions.push(FunctionComplexity {
                name: symbol.name.clone(),
                line: symbol.name_line(),
                container: symbol.container.clone(),
                complexity,
            });
        }
        pending.extend(symbol.children.iter().rev());
    }
    functions.sort_by(|a, b| {
        a.line
            .cmp(&b.line)
            .then(a.name.cmp(&b.name))
            .then(a.container.cmp(&b.container))
            .then(a.complexity.cmp(&b.complexity))
    });
    Ok(functions)
}

pub(crate) trait EdgeStorage:
    AsRef<[DependencyEdge]> + From<Vec<DependencyEdge>> + Clone
{
}
impl EdgeStorage for Vec<DependencyEdge> {}
impl EdgeStorage for std::sync::Arc<[DependencyEdge]> {}

pub(crate) fn analyze<E: EdgeStorage>(
    dir: &Path,
    opts: &MetricsOptions,
    validate_path: impl Fn(&Path) -> Result<()>,
) -> Result<MetricsResult<E>> {
    let mut collection = refs::collect_files_scan(
        dir,
        opts.glob.as_deref(),
        refs::FileScanOptions {
            include_generated: opts.include_generated,
        },
    )?;
    // ファイルとコンポーネントで同じ ID を使えるよう、出力パスの文字列順にそろえる。
    collection
        .files
        .sort_by_cached_key(|path| relative(dir, path));
    let mut truncations = collection.generated_undetermined_truncations(dir);
    truncations.extend(collection.unanalyzable_truncations(dir));
    let paths: BTreeMap<String, usize> = collection
        .files
        .iter()
        .enumerate()
        .map(|(id, path)| (relative(dir, path), id))
        .collect();
    let mut components = Vec::new();
    let mut resolution = resolve::ResolutionIndex {
        rust: rust_modules::RustModules::build(dir, &paths, &validate_path)?,
        javascript: js_config::JsConfigs::build(dir, &paths, &validate_path)?,
    };
    let mut edges = BTreeSet::new();
    let mut evidence: BTreeMap<(usize, usize), BTreeSet<DependencyEvidence>> = BTreeMap::new();
    let mut summary = ResolutionSummary::default();
    let mut external = Vec::new();
    let mut unresolved = Vec::new();
    let mut diagnostics = resolution.javascript.diagnostics.clone();
    let mut total = ComplexityStats::default();
    // 逐次解析し、ファイルの処理が済んだら Tree を解放する。
    for (from, path) in collection.files.iter().enumerate() {
        let name = relative(dir, path);
        let mut component = FileMetrics {
            path: name.clone(),
            language: "unknown".into(),
            complexity: ComplexityStats::default(),
            functions: Vec::new(),
            fan_in: 0,
            fan_out: 0,
            depends_on: 1,
            used_by: 1,
            instability: 0.0,
        };
        let analyzed = (|| -> Result<_> {
            validate_path(path)?;
            let utf8 = camino::Utf8Path::from_path(path)
                .ok_or_else(|| anyhow::anyhow!("Non-UTF-8 source path"))?;
            let source = parser::read_file(utf8)?;
            if !resolution.rust.matches_source(&name, &source) {
                return Err(crate::error::AstroError::new(
                    crate::error::ErrorCode::ReviewInputChanged,
                    "Source changed while building the metrics module index; rerun metrics",
                )
                .into());
            }
            let lang = parser::detect_lang(utf8, &source)?;
            component.language = lang.to_string();
            if lang.is_lexer_only() {
                diagnostics.push(resolve::diagnostic(
                    &name,
                    None,
                    "unsupported_language",
                    "Complexity and dependencies are unavailable for lexer-only sources".into(),
                ));
                return Ok(Vec::new());
            }
            // 索引に使った内容と一致することを確認してから、保存した位置を参照する。
            if lang == crate::language::LangId::Rust
                && let Some(analysis) = resolution.rust.take_analysis(&name)
            {
                let analysis = analysis?;
                component.functions = analysis.functions;
                return Ok(resolve::rust_dependencies(
                    analysis.declarations,
                    &source,
                    &name,
                    &resolution.rust,
                    &mut diagnostics,
                ));
            }
            let tree = parse_source(&source, lang)?;
            let root = tree.root_node();
            if root.has_error() {
                diagnostics.push(resolve::diagnostic(
                    &name,
                    None,
                    "parse_error",
                    "Syntax errors may make complexity and dependencies incomplete".into(),
                ));
            }
            component.functions = functions(root, &source, lang)?;
            resolve::extract(
                root,
                &source,
                lang,
                &name,
                &paths,
                &resolution,
                &mut diagnostics,
            )
        })();
        let imports = match analyzed {
            Ok(imports) => imports,
            Err(error) => {
                if error
                    .downcast_ref::<crate::error::AstroError>()
                    .is_some_and(|e| e.code == crate::error::ErrorCode::ReviewInputChanged)
                {
                    return Err(error);
                }
                diagnostics.push(resolve::diagnostic(
                    &name,
                    None,
                    "analysis_failed",
                    error.to_string(),
                ));
                Vec::new()
            }
        };
        for function in &component.functions {
            component.complexity.add(function.complexity);
            total.add(function.complexity);
        }
        // 全ファイルの ID は確定済み。解析に失敗したファイルも ID に対応する位置へ置く。
        components.push(component);
        // 同じ use 宣言の項目は連続する。件数は各項目、重複する根拠は出力する分だけ数える。
        for group in imports.chunk_by(|a, b| std::rc::Rc::ptr_eq(&a.source, &b.source)) {
            let mut emitted = BTreeSet::new();
            for import in group {
                #[cfg(test)]
                RESOLVED_IMPORTS.set(RESOLVED_IMPORTS.get() + 1);
                summary.static_imports += 1;
                match import.resolve(&paths) {
                    Ok(to) if from != to => {
                        summary.resolved_local_imports += 1;
                        if group.len() > 1 && !emitted.insert(Ok((to, import.rule))) {
                            continue;
                        }
                        edges.insert((from, to));
                        evidence
                            .entry((from, to))
                            .or_default()
                            .insert(DependencyEvidence {
                                path: name.clone(),
                                line: import.line,
                                source: import.source.to_string(),
                                target: relative(dir, &collection.files[to]),
                                kind: import.kind.clone(),
                                resolution: import.rule.into(),
                            });
                    }
                    Ok(_) => {
                        summary.resolved_local_imports += 1;
                    }
                    Err(reason @ "external") => {
                        summary.external_imports += 1;
                        if group.len() > 1 && !emitted.insert(Err(reason)) {
                            continue;
                        }
                        external.push(UnresolvedDependency {
                            path: name.clone(),
                            line: import.line,
                            source: import.source.to_string(),
                            reason: "declared_external".into(),
                        });
                    }
                    Err(reason) => {
                        summary.unresolved_imports += 1;
                        summary.ambiguous_imports +=
                            usize::from(matches!(reason, "ambiguous" | "ambiguous_path_mapping"));
                        if group.len() > 1 && !emitted.insert(Err(reason)) {
                            continue;
                        }
                        unresolved.push(UnresolvedDependency {
                            path: name.clone(),
                            line: import.line,
                            source: import.source.to_string(),
                            reason: reason.into(),
                        });
                    }
                }
            }
        }
    }
    unresolved.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then(a.line.cmp(&b.line))
            .then(a.source.cmp(&b.source))
            .then(a.reason.cmp(&b.reason))
    });
    unresolved.dedup_by(|a, b| {
        a.path == b.path && a.line == b.line && a.source == b.source && a.reason == b.reason
    });
    diagnostics.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then(a.line.cmp(&b.line))
            .then(a.reason.cmp(&b.reason))
            .then(a.message.cmp(&b.message))
    });
    let graph = graph::analyze(components.len(), &edges);
    for (id, component) in components.iter_mut().enumerate() {
        component.fan_in = graph.fan_in[id];
        component.fan_out = graph.fan_out[id];
        component.depends_on = graph.depends_on[id];
        component.used_by = graph.used_by[id];
        let degree = component.fan_in + component.fan_out;
        component.instability = if degree == 0 {
            0.0
        } else {
            component.fan_out as f64 / degree as f64
        };
    }
    let files = components;
    let (mut components, component_edges, grouped, grouped_evidence) = if opts.component
        == ComponentUnit::File
    {
        // ファイル ID はすでにパス順。ディレクトリへのまとめ直しは不要。
        let components = files
            .iter()
            .map(|file| ComponentMetrics {
                path: file.path.clone(),
                files: vec![file.path.clone()],
                complexity: file.complexity.clone(),
                fan_in: file.fan_in,
                fan_out: file.fan_out,
                depends_on: file.depends_on,
                used_by: file.used_by,
                instability: file.instability,
            })
            .collect();
        (components, edges, graph, None)
    } else {
        let (components, owners) = group_components(&files, opts);
        let mut grouped: BTreeMap<(usize, usize), BTreeSet<DependencyEvidence>> = BTreeMap::new();
        for (&(a, b), proof) in &evidence {
            if owners[a] != owners[b] {
                grouped
                    .entry((owners[a], owners[b]))
                    .or_default()
                    .extend(proof.iter().cloned());
            }
        }
        let edges = grouped.keys().copied().collect();
        let graph = graph::analyze(components.len(), &edges);
        (components, edges, graph, Some(grouped))
    };
    for (id, component) in components.iter_mut().enumerate() {
        component.fan_in = grouped.fan_in[id];
        component.fan_out = grouped.fan_out[id];
        component.depends_on = grouped.depends_on[id];
        component.used_by = grouped.used_by[id];
        let degree = component.fan_in + component.fan_out;
        component.instability = if degree == 0 {
            0.0
        } else {
            component.fan_out as f64 / degree as f64
        };
    }
    let count = components.len();
    let ccd = grouped.depends_on.iter().map(|&n| n as u64).sum();
    let acd = if count == 0 {
        0.0
    } else {
        ccd as f64 / count as f64
    };
    let pc = if count == 0 { 0.0 } else { acd / count as f64 };
    let component_edge = |(a, b): (usize, usize)| DependencyEdge {
        from: components[a].path.clone(),
        to: components[b].path.clone(),
        evidence: grouped_evidence.as_ref().unwrap_or(&evidence)[&(a, b)]
            .iter()
            .cloned()
            .collect(),
    };
    let cycle_paths = graph::representative_cycles(count, &grouped.cycles, &component_edges)?;
    let cycle_evidence = grouped
        .cycles
        .iter()
        .zip(cycle_paths)
        .map(|(group, path)| CycleEvidence {
            components: group
                .iter()
                .map(|&id| components[id].path.clone())
                .collect(),
            steps: path.into_iter().map(component_edge).collect(),
        })
        .collect();
    let file_edges = E::from(
        evidence
            .into_iter()
            .map(|((a, b), proof)| DependencyEdge {
                from: files[a].path.clone(),
                to: files[b].path.clone(),
                evidence: proof.into_iter().collect(),
            })
            .collect::<Vec<_>>(),
    );
    let edge_output = match grouped_evidence {
        None => file_edges.clone(),
        Some(grouped) => E::from(
            grouped
                .into_iter()
                .map(|((a, b), proof)| DependencyEdge {
                    from: components[a].path.clone(),
                    to: components[b].path.clone(),
                    evidence: proof.into_iter().collect(),
                })
                .collect::<Vec<_>>(),
        ),
    };
    summary.dynamic_imports = diagnostics
        .iter()
        .filter(|d| d.reason == "dynamic_import")
        .count();
    summary.unsupported_files = diagnostics
        .iter()
        .filter(|d| {
            matches!(
                d.reason.as_str(),
                "unsupported_language" | "dependency_resolution_unsupported"
            )
        })
        .map(|d| &d.path)
        .collect::<BTreeSet<_>>()
        .len();
    summary.failed_files = diagnostics
        .iter()
        .filter(|d| matches!(d.reason.as_str(), "analysis_failed" | "parse_error"))
        .map(|d| &d.path)
        .collect::<BTreeSet<_>>()
        .len();
    summary.all_static_imports_resolved =
        summary.unresolved_imports == 0 && diagnostics.is_empty() && truncations.is_empty();
    Ok(MetricsResult {
        component_unit: opts.component,
        component_depth: (opts.component == ComponentUnit::Directory)
            .then_some(opts.component_depth),
        dependency_basis: "static_local_imports",
        glob: opts.glob.clone(),
        include_generated: opts.include_generated,
        limitations: vec![
            "Metrics describe the selected files and resolved static imports, not a compiler-verified dependency graph.",
            "Rust declared modules and selected TypeScript configuration rules are resolved; runtime loading, arbitrary build-system rules, fully-qualified uses without imports and active cfg conditions are not evaluated.",
            "Unresolved imports and diagnostics can omit local edges; declared external packages are counted separately. Empty cycles do not prove the full project acyclic.",
        ],
        complexity: total,
        dependencies: DependencyMetrics {
            component_count: count,
            edge_count: component_edges.len(),
            cyclic_component_count: grouped.cycles.iter().map(Vec::len).sum(),
            ccd,
            acd,
            propagation_cost: pc,
            propagation_cost_percent: pc * 100.0,
        },
        edges: edge_output,
        cycle_evidence_mode: "one_representative_per_scc",
        cycle_evidence,
        resolution_summary: summary,
        external_dependencies: external,
        cycles: grouped
            .cycles
            .into_iter()
            .map(|group| {
                group
                    .into_iter()
                    .map(|id| components[id].path.clone())
                    .collect()
            })
            .collect(),
        components,
        file_edges,
        files,
        unresolved_dependencies: unresolved,
        diagnostics,
        skipped: collection.skipped(dir),
        truncations,
        comparison: None,
    })
}

#[cfg(test)]
thread_local! {
    static RESOLVED_IMPORTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn resolves_dependencies_before_reading_the_next_file() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("a.ts"), "import './b';").unwrap();
    std::fs::write(repo.path().join("b.ts"), "import './a';").unwrap();
    let advanced = std::cell::Cell::new(false);
    RESOLVED_IMPORTS.set(0);
    let result: MetricsResult = analyze(repo.path(), &MetricsOptions::default(), |path| {
        if path.ends_with("b.ts") && RESOLVED_IMPORTS.get() == 1 {
            advanced.set(true);
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(result.resolution_summary.resolved_local_imports, 2);
    assert_eq!(result.edges.len(), 2);
    assert!(advanced.get());
}

fn group_components(
    files: &[FileMetrics],
    opts: &MetricsOptions,
) -> (Vec<ComponentMetrics>, Vec<usize>) {
    let names: Vec<String> = files
        .iter()
        .map(|file| {
            let parent = file.path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
            let group = parent
                .split('/')
                .take(opts.component_depth)
                .collect::<Vec<_>>()
                .join("/");
            if group.is_empty() { ".".into() } else { group }
        })
        .collect();
    let index: BTreeMap<_, _> = names
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .enumerate()
        .map(|(id, path)| (path, id))
        .collect();
    let mut components: Vec<_> = index
        .keys()
        .map(|path| ComponentMetrics {
            path: path.clone(),
            files: Vec::new(),
            complexity: ComplexityStats::default(),
            fan_in: 0,
            fan_out: 0,
            depends_on: 1,
            used_by: 1,
            instability: 0.0,
        })
        .collect();
    let mut owners = Vec::new();
    for (file, name) in files.iter().zip(names) {
        let id = index[&name];
        owners.push(id);
        let component = &mut components[id];
        component.files.push(file.path.clone());
        for function in &file.functions {
            component.complexity.add(function.complexity);
        }
    }
    (components, owners)
}

fn relative(dir: &Path, path: &Path) -> String {
    normalize_workspace_separators(&path.strip_prefix(dir).unwrap_or(path).to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        pub(super) static PARSES: Cell<usize> = const { Cell::new(0) };
    }

    #[test]
    fn metrics_rust_parses_once_and_preserves_module_scope() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("lib.rs"), "mod a; mod b;").unwrap();
        std::fs::write(
            dir.path().join("a.rs"),
            "mod inner { use super::super::b::{self, T as Alias}; }
             fn f(flag: bool) { use crate::b::T; if flag {} }",
        )
        .unwrap();
        std::fs::write(dir.path().join("b.rs"), "pub struct T;").unwrap();

        PARSES.set(0);
        let result =
            analyze::<Vec<DependencyEdge>>(dir.path(), &MetricsOptions::default(), |_| Ok(()))
                .unwrap();
        assert_eq!(result.files.len(), 3);
        assert_eq!(result.complexity.count, 1);
        assert_eq!(result.complexity.total, 2);
        assert!(result.diagnostics.is_empty());
        assert_eq!(result.resolution_summary.resolved_local_imports, 4);
        assert!(
            result
                .file_edges
                .iter()
                .any(|edge| edge.from == "a.rs" && edge.to == "b.rs")
        );
        assert_eq!(result.unresolved_dependencies.len(), 1);
        assert_eq!(
            result.unresolved_dependencies[0].reason,
            "rust_lexical_scope_unverified"
        );
        assert_eq!(PARSES.get(), 3);
    }

    #[test]
    fn metrics_rust_rejects_changes_after_indexing() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("lib.rs");
        std::fs::write(&source, "pub fn old() {}").unwrap();
        let validated = Cell::new(false);
        let error =
            analyze::<Vec<DependencyEdge>>(dir.path(), &MetricsOptions::default(), |path| {
                if path.ends_with("lib.rs") && validated.replace(true) {
                    std::fs::write(path, "pub fn new() {}")?;
                }
                Ok(())
            })
            .unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<crate::error::AstroError>()
                .unwrap()
                .code,
            crate::error::ErrorCode::ReviewInputChanged
        );
    }

    #[test]
    fn output_shares_only_identical_edge_lists() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir(repo.path().join("lib")).unwrap();
        std::fs::write(repo.path().join("main.ts"), "import './lib/a';").unwrap();
        std::fs::write(repo.path().join("lib/a.ts"), "import './b';").unwrap();
        std::fs::write(repo.path().join("lib/b.ts"), "import './a';").unwrap();
        let service = crate::service::AppService::new();
        for component in [ComponentUnit::File, ComponentUnit::Directory] {
            let opts = MetricsOptions {
                dir: repo.path().to_str().unwrap().into(),
                component,
                ..Default::default()
            };
            let output = service.analyze_metrics_for_output(&opts).unwrap();
            let owned = service.analyze_metrics(&opts).unwrap();
            assert_eq!(output.file_edges.len(), 3);
            assert_eq!(
                output.edges.len(),
                if component == ComponentUnit::File {
                    3
                } else {
                    1
                }
            );
            assert_eq!(
                std::sync::Arc::ptr_eq(&output.edges, &output.file_edges),
                component == ComponentUnit::File
            );
            assert_eq!(
                serde_json::to_vec(&output).unwrap(),
                serde_json::to_vec(&owned).unwrap()
            );
        }
    }
}
