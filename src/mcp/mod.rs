use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::*;
use rmcp::schemars;
use rmcp::{ErrorData as McpError, ServerHandler, tool, tool_router};

use schemars::JsonSchema;
use serde::Deserialize;

use crate::doctor;
use crate::models::result_summary::{LimitValue, resolve_limits};
use crate::output::{OutputOptions, serialize_document};
use crate::service::{AppService, AstParams};

// ---------------------------------------------------------------------------
// Tool parameter structs
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AstExtractParams {
    /// Path to the source file
    pub path: String,
    /// Line number (0-indexed)
    #[serde(default)]
    pub line: Option<usize>,
    /// Column number (0-indexed)
    #[serde(default)]
    pub col: Option<usize>,
    /// End line (for range extraction)
    #[serde(default)]
    pub end_line: Option<usize>,
    /// End column (for range extraction)
    #[serde(default)]
    pub end_col: Option<usize>,
    /// Max depth of AST traversal (default: 3)
    #[serde(default = "default_depth")]
    pub depth: usize,
    /// Number of context lines in snippet (default: 3)
    #[serde(default = "default_context_lines")]
    pub context_lines: usize,
}

fn default_depth() -> usize {
    3
}

fn default_context_lines() -> usize {
    3
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SymbolsExtractParams {
    /// Path to the source file
    pub path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CallsExtractParams {
    /// Path to the source file
    pub path: String,
    /// Only show calls made from inside this function (its callees).
    /// To find who calls a function, use refs_search
    #[serde(default)]
    pub function: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RefsSearchParams {
    /// Symbol name to search for
    pub name: String,
    /// Directory to search in
    pub dir: String,
    /// Glob pattern to filter files (e.g. "**/*.rs")
    #[serde(default)]
    pub glob: Option<String>,
    /// Include files detected as generated
    #[serde(default)]
    pub include_generated: Option<bool>,
    /// Max references to return (number, or "unlimited"). Default 100.
    /// When results are omitted, `result_summary` reports the exact total and
    /// which files hold the omitted references.
    #[serde(default)]
    pub max_results: Option<LimitValue>,
    /// Estimated token budget for the whole response (number, or "unlimited"). Default 3000.
    #[serde(default)]
    pub token_budget: Option<LimitValue>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RefsBatchSearchParams {
    /// Symbol names to search for
    pub names: Vec<String>,
    /// Directory to search in
    pub dir: String,
    /// Glob pattern to filter files (e.g. "**/*.rs")
    #[serde(default)]
    pub glob: Option<String>,
    /// Include files detected as generated
    #[serde(default)]
    pub include_generated: Option<bool>,
    /// Max references to return across the whole call (number, or "unlimited"). Default 100.
    /// The budget is shared by all names and allocated round-robin so one hot name
    /// cannot starve the others.
    #[serde(default)]
    pub max_results: Option<LimitValue>,
    /// Estimated token budget for the whole response (number, or "unlimited"). Default 3000.
    #[serde(default)]
    pub token_budget: Option<LimitValue>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ContextAnalyzeParams {
    /// Unified diff text
    pub diff: String,
    /// Workspace directory
    pub dir: String,
    /// 追加で除外するディレクトリ名 (固定の vendor/build artifact 除外にマージされる)
    #[serde(default)]
    pub exclude_dirs: Vec<String>,
    /// 追加で除外する glob パターン (workspace 相対、negative override 扱い)
    #[serde(default)]
    pub exclude_globs: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ImportsExtractParams {
    /// Path to the source file
    pub path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LintParams {
    /// Path to the source file
    pub path: String,
    /// Lint rules as JSON array
    pub rules: Vec<LintRuleParam>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct LintRuleParam {
    /// Unique rule identifier
    pub id: String,
    /// Target language (e.g. "rust", "javascript")
    pub language: String,
    /// Severity: "error", "warning", or "info"
    pub severity: String,
    /// Human-readable message
    pub message: String,
    /// tree-sitter query (optional)
    #[serde(default)]
    pub query: Option<String>,
    /// Text pattern (optional)
    #[serde(default)]
    pub pattern: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SequenceDiagramParams {
    /// Path to the source file
    pub path: String,
    /// Only draw calls made from inside this function (its callees)
    #[serde(default)]
    pub function: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CochangeAnalyzeParams {
    /// Git repository directory
    pub dir: String,
    /// Source files for blame-based co-change analysis (relative to repo root)
    pub source_files: Vec<String>,
    /// Base revision for diff/blame (default: HEAD = uncommitted working-tree changes)
    #[serde(default)]
    pub base: Option<String>,
    /// Minimum confidence threshold (default: 0.3)
    #[serde(default = "default_min_confidence")]
    pub min_confidence: f64,
    /// Minimum shared commit count per pair (default: 2)
    #[serde(default = "default_min_samples")]
    pub min_samples: usize,
    /// Commits touching more files than this threshold are skipped (default: 100)
    #[serde(default = "default_max_files_per_commit")]
    pub max_files_per_commit: usize,
    /// Keep generated files (declared via `.gitattributes` `linguist-generated` or a
    /// header marker) as co-change sources and candidates. Default false = exclude them.
    #[serde(default)]
    pub include_generated: bool,
}

// 既定値は CLI / session と同じ `CoChangeOptions::default()` から取る。
// MCP だけ数値を書き写していたため、CLI 側で上限を 30 → 100 に上げた際に
// MCP が 30 のまま残り、31〜100 ファイルのコミットを丸ごと捨てていた。
fn default_min_confidence() -> f64 {
    crate::models::cochange::CoChangeOptions::default().min_confidence
}

fn default_min_samples() -> usize {
    crate::models::cochange::CoChangeOptions::default().min_samples
}

fn default_max_files_per_commit() -> usize {
    crate::models::cochange::CoChangeOptions::default().max_files_per_commit
}

// ---------------------------------------------------------------------------
// MCP Server
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct AstroSightServer {
    service: std::sync::Arc<AppService>,
    /// ツール結果の text content をどの形式で返すか。JSON-RPC transport 自体は
    /// 常に JSON で、ここは payload の表現だけを決める。
    output: OutputOptions,
    refs_include_generated: bool,
}

impl Default for AstroSightServer {
    fn default() -> Self {
        Self::new(OutputOptions::default())
    }
}

#[tool_router]
impl AstroSightServer {
    #[tool(
        name = "metrics_analyze",
        description = "Measure cyclomatic complexity, static local file dependencies, cycles, CCD, ACD and propagation cost. Unresolved imports and diagnostics limit coverage."
    )]
    async fn metrics_analyze(
        &self,
        params: Parameters<crate::models::metrics::MetricsOptions>,
    ) -> Result<CallToolResult, McpError> {
        self.to_tool_result(self.service.analyze_metrics_for_output(&params.0))
    }

    pub fn new(output: OutputOptions) -> Self {
        Self::with_generated(output, false)
    }

    pub(crate) fn with_generated(output: OutputOptions, refs_include_generated: bool) -> Self {
        // cwd 取得またはサンドボックス生成に失敗した場合は制限なしにフォールバックせず即座にパニック（fail-closed）
        let cwd = std::env::current_dir().expect("MCP server requires a valid current directory");
        let service = AppService::sandboxed(cwd)
            .expect("MCP server requires a valid sandbox (failed to canonicalize cwd)");
        Self {
            service: std::sync::Arc::new(service),
            output,
            refs_include_generated,
        }
    }

    #[tool(
        name = "ast_extract",
        description = "Extract AST fragment at a given position or range in a source file"
    )]
    async fn ast_extract(
        &self,
        params: Parameters<AstExtractParams>,
    ) -> Result<CallToolResult, McpError> {
        let p = params.0;
        let ast_params = AstParams {
            path: &p.path,
            line: p.line,
            col: p.col,
            end_line: p.end_line,
            end_col: p.end_col,
            depth: p.depth,
            context_lines: p.context_lines,
        };
        self.to_tool_result(
            self.service
                .extract_ast(&ast_params)
                .map(|r| r.to_compact_ast()),
        )
    }

    #[tool(
        name = "symbols_extract",
        description = "Extract symbols (functions, classes, etc.) from a source file"
    )]
    async fn symbols_extract(
        &self,
        params: Parameters<SymbolsExtractParams>,
    ) -> Result<CallToolResult, McpError> {
        self.to_tool_result(self.service.extract_symbols(&params.0.path))
    }

    #[tool(
        name = "calls_extract",
        description = "Extract call graph from a source file"
    )]
    async fn calls_extract(
        &self,
        params: Parameters<CallsExtractParams>,
    ) -> Result<CallToolResult, McpError> {
        let p = params.0;
        self.to_tool_result(
            self.service
                .extract_calls(&p.path, p.function.as_deref())
                .map(|r| r.to_compact()),
        )
    }

    #[tool(
        name = "refs_search",
        description = "Search for symbol references across files in a directory"
    )]
    async fn refs_search(
        &self,
        params: Parameters<RefsSearchParams>,
    ) -> Result<CallToolResult, McpError> {
        let p = params.0;
        let name = p.name.trim();
        if name.is_empty() {
            return Err(McpError::invalid_params("name must not be empty", None));
        }
        let limits = match resolve_limits(p.max_results.as_ref(), p.token_budget.as_ref()) {
            Ok(l) => l,
            Err(m) => return Err(McpError::invalid_params(m, None)),
        };
        let result = self
            .service
            .find_references_with_generated(
                name,
                &p.dir,
                p.glob.as_deref(),
                p.include_generated.unwrap_or(self.refs_include_generated),
            )
            .and_then(|mut r| {
                // 出力件数の上限は表現層の責務。MCP はエージェントが直接消費する面なので
                // CLI と同じ既定値を適用する。予算は tool result と同じ描画で採寸する
                // (`--format` / `--pretty` に従うため、compact JSON 固定で測ると超過する)。
                crate::output::limit::apply_refs_limits(&mut r, limits, |probe| {
                    self.render_text(probe)
                })?;
                Ok(r)
            });
        self.to_tool_result(result)
    }

    #[tool(
        name = "refs_batch_search",
        description = "Search for references to multiple symbols across files in a single pass (batch mode)"
    )]
    async fn refs_batch_search(
        &self,
        params: Parameters<RefsBatchSearchParams>,
    ) -> Result<CallToolResult, McpError> {
        let p = params.0;
        let filtered: Vec<String> = p
            .names
            .iter()
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .collect();
        if filtered.is_empty() {
            return Err(McpError::invalid_params(
                "names must contain at least one non-empty symbol name",
                None,
            ));
        }
        let limits = match resolve_limits(p.max_results.as_ref(), p.token_budget.as_ref()) {
            Ok(l) => l,
            Err(m) => return Err(McpError::invalid_params(m, None)),
        };
        let result = self
            .service
            .find_references_batch_with_generated(
                &filtered,
                &p.dir,
                p.glob.as_deref(),
                p.include_generated.unwrap_or(self.refs_include_generated),
            )
            .and_then(|mut r| {
                crate::output::limit::apply_refs_batch_limits(&mut r, limits, |capped| {
                    self.render_text(capped)
                })?;
                Ok(r)
            });
        self.to_tool_result(result)
    }

    #[tool(
        name = "context_analyze",
        description = "Analyze the impact of a unified diff on the codebase"
    )]
    async fn context_analyze(
        &self,
        params: Parameters<ContextAnalyzeParams>,
    ) -> Result<CallToolResult, McpError> {
        let p = params.0;
        let options = crate::models::impact::ContextAnalysisOptions {
            exclude_dirs: p.exclude_dirs,
            exclude_globs: p.exclude_globs,
            ..Default::default()
        };
        self.to_tool_result(self.service.analyze_context(&p.diff, &p.dir, &options))
    }

    #[tool(
        name = "imports_extract",
        description = "Extract import/export dependencies from a source file"
    )]
    async fn imports_extract(
        &self,
        params: Parameters<ImportsExtractParams>,
    ) -> Result<CallToolResult, McpError> {
        self.to_tool_result(self.service.extract_imports(&params.0.path))
    }

    #[tool(
        name = "lint",
        description = "Lint a source file using AST pattern matching rules"
    )]
    async fn lint(&self, params: Parameters<LintParams>) -> Result<CallToolResult, McpError> {
        let p = params.0;
        let rules: Result<Vec<crate::models::lint::Rule>, McpError> = p
            .rules
            .into_iter()
            .map(|r| {
                let severity = match r.severity.as_str() {
                    "error" => crate::models::lint::Severity::Error,
                    "warning" => crate::models::lint::Severity::Warning,
                    "info" => crate::models::lint::Severity::Info,
                    other => {
                        return Err(McpError::internal_error(
                            format!(
                                "Invalid severity '{other}' for rule '{}': must be error/warning/info",
                                r.id
                            ),
                            None,
                        ))
                    }
                };
                Ok(crate::models::lint::Rule {
                    id: r.id,
                    language: r.language,
                    severity,
                    message: r.message,
                    query: r.query,
                    pattern: r.pattern,
                })
            })
            .collect();
        let rules = rules?;
        self.to_tool_result(self.service.lint_file(&p.path, &rules))
    }

    #[tool(
        name = "sequence_diagram",
        description = "Generate Mermaid sequence diagram from a source file's call graph"
    )]
    async fn sequence_diagram(
        &self,
        params: Parameters<SequenceDiagramParams>,
    ) -> Result<CallToolResult, McpError> {
        let p = params.0;
        self.to_tool_result(
            self.service
                .generate_sequence(&p.path, p.function.as_deref()),
        )
    }

    #[tool(
        name = "cochange_analyze",
        description = "Analyze co-change patterns from git history to find files that frequently change together"
    )]
    async fn cochange_analyze(
        &self,
        params: Parameters<CochangeAnalyzeParams>,
    ) -> Result<CallToolResult, McpError> {
        let p = params.0;
        if p.source_files.is_empty() {
            let err: anyhow::Error = crate::error::AstroError::new(
                crate::error::ErrorCode::InvalidRequest,
                "cochange_analyze requires source_files".to_string(),
            )
            .into();
            return self.to_tool_result::<crate::models::cochange::CoChangeResult>(Err(err));
        }
        let opts = crate::models::cochange::CoChangeOptions {
            source_files: p.source_files,
            base: p.base,
            min_confidence: p.min_confidence,
            min_samples: p.min_samples,
            max_files_per_commit: p.max_files_per_commit,
            include_generated: p.include_generated,
            ..Default::default()
        };
        self.to_tool_result(self.service.analyze_cochange(&p.dir, &opts))
    }

    #[tool(
        name = "doctor",
        description = "Check tool availability and supported languages"
    )]
    async fn doctor_tool(&self) -> Result<CallToolResult, McpError> {
        self.to_tool_result(Ok(doctor::run_doctor()))
    }
}

// ---------------------------------------------------------------------------
// Helper
// ---------------------------------------------------------------------------

impl AstroSightServer {
    /// tool result の text content を組み立てる。`refs` の予算採寸も必ずこれを通し、
    /// 実際に返す描画と採寸を一致させる。
    fn render_text<T: serde::Serialize + ?Sized>(&self, value: &T) -> anyhow::Result<String> {
        serialize_document(value, self.output)
    }

    fn to_tool_result<T: serde::Serialize>(
        &self,
        result: anyhow::Result<T>,
    ) -> Result<CallToolResult, McpError> {
        match result {
            Ok(value) => {
                let text = self
                    .render_text(&value)
                    .map_err(|e| McpError::internal_error(e.to_string(), None))?;
                Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
            }
            Err(e) => Err(McpError::internal_error(e.to_string(), None)),
        }
    }
}

// ---------------------------------------------------------------------------
// ServerHandler implementation
// ---------------------------------------------------------------------------

impl ServerHandler for AstroSightServer {
    fn get_info(&self) -> ServerConfig {
        let mut caps = ServerCapabilities::default();
        caps.tools = Some(ToolsCapability::default());

        ServerConfig::new(caps).with_server_info(Implementation::new(
            "astro-sight",
            env!("CARGO_PKG_VERSION"),
        ))
    }
}

impl AstroSightServer {
    /// Router でラップして tools/list・tools/call を有効化する
    pub fn into_router(self) -> rmcp::handler::server::router::Router<Self> {
        let tool_router = Self::tool_router();
        rmcp::handler::server::router::Router::new(self).with_tools(tool_router)
    }
}
