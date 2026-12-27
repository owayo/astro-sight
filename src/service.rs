use anyhow::{Result, bail};
use std::path::{Path, PathBuf};
use tracing::{debug, warn};

use crate::cache::store::CacheStore;
use crate::engine::{
    calls, extractor, impact, imports, lexer, lint, parser, refs, snippet, symbols,
};
use crate::error::{AstroError, ErrorCode};
use crate::language::{DetectedLang, LangId};
use crate::models::call::CallGraph;
use crate::models::cochange::{CoChangeOptions, CoChangeResult};
use crate::models::impact::ContextResult;
use crate::models::import::ImportsResult;
use crate::models::location::LocationKey;
use crate::models::reference::RefsResult;
use crate::models::response::AstgenResponse;
use crate::models::sequence::SequenceDiagramResult;
use crate::output::limit::RefPage;

// ---------------------------------------------------------------------------
// AppService: CLI / Session / MCP で共有する中核ロジック
// ---------------------------------------------------------------------------

// 構文木はソースの数十倍になるため、session ごとに小さな入力の直近 1 件だけを保持する。
const SESSION_TREE_BYTES: usize = 512 * 1024;

struct SessionTree {
    path: camino::Utf8PathBuf,
    source: Box<[u8]>,
    lang_id: LangId,
    tree: tree_sitter::Tree,
}

#[cfg(test)]
thread_local! {
    static PARSE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub struct AppService {
    workspace_root: Option<PathBuf>,
    max_input_size: usize,
    session_tree: Option<std::sync::Mutex<Option<SessionTree>>>,
}

/// AST 抽出パラメータ。
pub struct AstParams<'a> {
    pub path: &'a str,
    pub line: Option<usize>,
    pub col: Option<usize>,
    pub end_line: Option<usize>,
    pub end_col: Option<usize>,
    pub depth: usize,
    pub context_lines: usize,
}

/// `AppService` の tree-sitter 系操作が共有する、検証・読み込み・parse 済み入力。
///
/// パス境界チェックと 100MB 上限を各操作が個別実装しないよう、生成経路を 1 箇所に閉じる。
struct ParsedFile {
    source: parser::SourceBuf,
    tree: tree_sitter::Tree,
    lang_id: LangId,
}

impl Default for AppService {
    fn default() -> Self {
        Self::new()
    }
}

impl AppService {
    pub fn analyze_metrics(
        &self,
        opts: &crate::models::metrics::MetricsOptions,
    ) -> Result<crate::models::metrics::MetricsResult> {
        self.analyze_metrics_with_edges(opts)
    }

    /// CLI・session・MCP の出力用。ファイル単位では 2 つのキーから同じ辺を参照する。
    pub fn analyze_metrics_for_output(
        &self,
        opts: &crate::models::metrics::MetricsOptions,
    ) -> Result<
        crate::models::metrics::MetricsResult<
            std::sync::Arc<[crate::models::metrics::DependencyEdge]>,
        >,
    > {
        self.analyze_metrics_with_edges(opts)
    }

    pub(crate) fn analyze_metrics_with_edges<E: crate::engine::metrics::EdgeStorage>(
        &self,
        opts: &crate::models::metrics::MetricsOptions,
    ) -> Result<crate::models::metrics::MetricsResult<E>> {
        if opts.component_depth == 0 {
            return Err(AstroError::new(
                ErrorCode::InvalidRequest,
                "component_depth must be positive",
            )
            .into());
        }
        if let Some(base) = &opts.base {
            crate::git_support::validate_git_revision(base, "metrics --base")?;
        }
        let dir = self.validate_dir(&opts.dir)?;
        let mut result = crate::engine::metrics::analyze(&dir, opts, |path| {
            let path = path
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("Non-UTF-8 source path"))?;
            self.validate_path(path)?;
            Ok(())
        })?;
        crate::commands::metrics::attach_baseline(&dir, opts, &mut result)?;
        Ok(result)
    }

    fn with_session_cache(mut self) -> Self {
        self.session_tree = Some(std::sync::Mutex::default());
        self
    }

    /// 制限なしのサービスを生成する（CLI モード）。
    pub fn new() -> Self {
        Self {
            workspace_root: None,
            max_input_size: 0,
            session_tree: None,
        }
    }

    /// パスを `root` 配下に制限したサービスを生成する（MCP モード）。
    /// `root` は正規化可能な空でないディレクトリでなければならない。
    pub fn sandboxed(root: PathBuf) -> Result<Self> {
        let canonical_root = std::fs::canonicalize(&root).map_err(|_| {
            AstroError::new(
                ErrorCode::InvalidRequest,
                format!("Invalid workspace root: {}", root.display()),
            )
        })?;
        if canonical_root.as_os_str().is_empty() {
            bail!(AstroError::new(
                ErrorCode::InvalidRequest,
                "Workspace root must not be empty",
            ));
        }
        if !canonical_root.is_dir() {
            bail!(AstroError::new(
                ErrorCode::InvalidRequest,
                format!("Workspace root must be a directory: {}", root.display()),
            ));
        }
        Ok(Self {
            workspace_root: Some(canonical_root),
            max_input_size: 100 * 1024 * 1024, // 100 MB
            session_tree: None,
        })
    }

    /// 環境変数からサービスを生成する（Session モード）。
    /// `ASTRO_SIGHT_WORKSPACE` が指定されている場合は、
    /// 不正な値でも無制限モードへフォールバックしない。
    pub fn from_env() -> Result<Self> {
        match std::env::var("ASTRO_SIGHT_WORKSPACE") {
            Ok(ws) => {
                if ws.is_empty() {
                    bail!(AstroError::new(
                        ErrorCode::InvalidRequest,
                        "Invalid ASTRO_SIGHT_WORKSPACE: value must not be empty",
                    ));
                }
                Self::sandboxed(PathBuf::from(&ws)).map_err(|e| {
                    if let Some(ae) = e.downcast_ref::<AstroError>() {
                        AstroError::new(
                            ae.code,
                            format!("Invalid ASTRO_SIGHT_WORKSPACE ({ws}): {}", ae.message),
                        )
                        .into()
                    } else {
                        AstroError::new(
                            ErrorCode::InvalidRequest,
                            format!("Invalid ASTRO_SIGHT_WORKSPACE ({ws}): {e}"),
                        )
                        .into()
                    }
                })
            }
            Err(std::env::VarError::NotPresent) => Ok(Self::new()),
            Err(std::env::VarError::NotUnicode(_)) => bail!(AstroError::new(
                ErrorCode::InvalidRequest,
                "Invalid ASTRO_SIGHT_WORKSPACE: value is not valid UTF-8",
            )),
        }
        .map(Self::with_session_cache)
    }

    // -----------------------------------------------------------------------
    // 検証ヘルパー
    // -----------------------------------------------------------------------

    /// sandboxed/session/MCP モードでは、相対パスをワークスペースルート基準で解決する。
    /// CLI の無制限モードでは従来通りカレントディレクトリ基準にする。
    fn workspace_candidate(&self, path: &str) -> PathBuf {
        let candidate = Path::new(path);
        if let Some(root) = &self.workspace_root
            && candidate.is_relative()
        {
            return root.join(candidate);
        }
        candidate.to_path_buf()
    }

    /// サンドボックスで、`candidate` がワークスペースの外を指すか。
    ///
    /// 存在しないパスでも、存在する最も深い祖先を正規化して判定する。存在の有無や
    /// 種類 (ファイルかディレクトリか) で先にエラーを分けると、FILE_NOT_FOUND と
    /// PATH_OUT_OF_BOUNDS の違いからワークスペース外のファイルの有無が分かってしまう。
    /// 祖先を 1 つも正規化できなければ判定せず `false` (呼び出し側の通常のエラーに任せる)。
    fn is_outside_workspace(&self, candidate: &Path) -> bool {
        let Some(root) = &self.workspace_root else {
            return false;
        };
        let mut probe = candidate;
        loop {
            if let Ok(canonical) = std::fs::canonicalize(probe) {
                return !canonical.starts_with(root);
            }
            match probe.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => probe = parent,
                _ => return false,
            }
        }
    }

    /// ファイルパスを検証して正規化し、正規化済みパスを返す。
    fn validate_path(&self, path: &str) -> Result<PathBuf> {
        let candidate = self.workspace_candidate(path);
        let canonical = match std::fs::canonicalize(&candidate) {
            Ok(canonical) => canonical,
            Err(_) if self.is_outside_workspace(&candidate) => {
                warn!(
                    path = path,
                    "🚫 validate_path: path outside workspace boundary"
                );
                bail!(AstroError::new(
                    ErrorCode::PathOutOfBounds,
                    format!("Path outside workspace boundary: {path}"),
                ));
            }
            Err(_) => {
                warn!(path = path, "⚠️ validate_path: file not found");
                bail!(AstroError::new(
                    ErrorCode::FileNotFound,
                    format!("File not found: {path}")
                ));
            }
        };
        if let Some(root) = &self.workspace_root
            && !canonical.starts_with(root)
        {
            warn!(
                path = path,
                "🚫 validate_path: path outside workspace boundary"
            );
            bail!(AstroError::new(
                ErrorCode::PathOutOfBounds,
                format!("Path outside workspace boundary: {path}"),
            ));
        }
        Ok(canonical)
    }

    /// ファイルパスを検証し、UTF-8 として扱える `Utf8PathBuf` を返す。
    /// 非 UTF-8 のパスは fail-closed でエラーにする（境界チェック後の元パスフォールバックを避ける）。
    fn validate_path_utf8(&self, path: &str) -> Result<camino::Utf8PathBuf> {
        let canonical = self.validate_path(path)?;
        camino::Utf8PathBuf::try_from(canonical).map_err(|e| {
            AstroError::new(
                ErrorCode::InvalidRequest,
                format!("Path contains non-UTF-8 bytes: {}", e.as_path().display()),
            )
            .into()
        })
    }

    /// ディレクトリパスを検証して正規化し、正規化済みパスを返す。
    pub(crate) fn validate_dir(&self, dir: &str) -> Result<PathBuf> {
        let candidate = self.workspace_candidate(dir);
        let outside = || {
            AstroError::new(
                ErrorCode::PathOutOfBounds,
                format!("Directory outside workspace boundary: {dir}"),
            )
        };
        let canonical = match std::fs::canonicalize(&candidate) {
            Ok(canonical) => canonical,
            Err(_) if self.is_outside_workspace(&candidate) => bail!(outside()),
            Err(_) => bail!(AstroError::new(
                ErrorCode::FileNotFound,
                format!("Directory not found: {dir}"),
            )),
        };
        // 境界の確認をディレクトリかどうかの判定より先に行う (外のパスの種類を漏らさない)。
        if let Some(root) = &self.workspace_root
            && !canonical.starts_with(root)
        {
            bail!(outside());
        }
        if !canonical.is_dir() {
            bail!(AstroError::new(
                ErrorCode::InvalidRequest,
                format!("Path is not a directory: {dir}"),
            ));
        }
        Ok(canonical)
    }

    fn validate_input_size(&self, data: &str) -> Result<()> {
        if self.max_input_size > 0 && data.len() > self.max_input_size {
            bail!(AstroError::new(
                ErrorCode::InvalidRequest,
                format!(
                    "Input exceeds maximum size ({} bytes > {} bytes)",
                    data.len(),
                    self.max_input_size
                ),
            ));
        }
        Ok(())
    }

    fn load_source(&self, path: &str) -> Result<(camino::Utf8PathBuf, parser::SourceBuf, LangId)> {
        let path = self.validate_path_utf8(path)?;
        let mut source = parser::read_file(&path)?;
        // mmap の内容が後から変わっても、照合・言語判定・解析には同じバイト列を使う。
        if self.session_tree.is_some()
            && source.len() <= SESSION_TREE_BYTES
            && matches!(source, parser::SourceBuf::Mmap(_))
        {
            source = parser::SourceBuf::Vec(source.to_vec());
        }
        let lang_id = parser::detect_lang(&path, &source)?;
        Ok((path, source, lang_id))
    }

    fn parse_tree(
        &self,
        path: camino::Utf8PathBuf,
        source: &[u8],
        lang_id: LangId,
    ) -> Result<tree_sitter::Tree> {
        if let Some(slot) = &self.session_tree {
            let mut cached = slot.lock().expect("session tree cache poisoned");
            if let Some(entry) = cached.as_ref()
                && entry.path == path
                && entry.lang_id == lang_id
                && entry.source.as_ref() == source
            {
                return Ok(entry.tree.clone());
            }
            // 次の構文木を作る前に、前回の木を解放する。
            *cached = None;
        }

        #[cfg(test)]
        PARSE_CALLS.set(PARSE_CALLS.get() + 1);
        let tree = parser::parse_source(source, lang_id)?;
        if let Some(slot) = &self.session_tree
            && source.len() <= SESSION_TREE_BYTES
        {
            *slot.lock().expect("session tree cache poisoned") = Some(SessionTree {
                path,
                source: source.into(),
                lang_id,
                tree: tree.clone(),
            });
        }
        Ok(tree)
    }

    fn load_parsed_file(&self, path: &str) -> Result<ParsedFile> {
        let (path, source, lang_id) = self.load_source(path)?;
        let tree = self.parse_tree(path, &source, lang_id)?;
        Ok(ParsedFile {
            source,
            tree,
            lang_id,
        })
    }

    // -----------------------------------------------------------------------
    // コア操作
    // -----------------------------------------------------------------------

    /// 指定位置または範囲の AST を抽出し、必要に応じてスニペットと診断情報を付与する。
    pub fn extract_ast(&self, p: &AstParams<'_>) -> Result<AstgenResponse> {
        debug!(
            path = p.path,
            line = ?p.line,
            col = ?p.col,
            end_line = ?p.end_line,
            end_col = ?p.end_col,
            depth = p.depth,
            "extract_ast called"
        );
        let ParsedFile {
            source,
            tree,
            lang_id,
        } = self.load_parsed_file(p.path)?;
        let root = tree.root_node();

        // 利用者が見やすいよう、レスポンスの location には元のパス表記を残す。
        let c = p.col.unwrap_or(0);
        let (location, ast_nodes) = match (p.line, p.end_line) {
            (Some(l), Some(el)) => {
                let location = match p.end_col {
                    Some(ec) => LocationKey::range(p.path, l, c, el, ec),
                    None => LocationKey {
                        end_line: Some(el),
                        ..LocationKey::point(p.path, l, c)
                    },
                };
                let ec = p.end_col.unwrap_or(usize::MAX);
                let nodes = extractor::extract_range(root, &source, l, c, el, ec, p.depth);
                (location, nodes)
            }
            (Some(l), None) => (
                LocationKey::point(p.path, l, c),
                extractor::extract_at_point(root, &source, l, c, p.depth),
            ),
            _ => (
                LocationKey::file_only(p.path),
                extractor::extract_full(root, &source, p.depth),
            ),
        };

        let source_str = std::str::from_utf8(&source).unwrap_or("");
        let snip = match (p.line, p.end_line) {
            // AST 抽出時の text/snippet は長大行を内部で切り詰め、minified/生成コードでも
            // JSON 応答サイズが跳ね上がらないようにする。
            (Some(l), Some(el)) => Some(snippet::generate_range_snippet(
                source_str,
                l,
                el,
                p.context_lines,
            )),
            (Some(l), None) => Some(snippet::generate_snippet(source_str, l, p.context_lines)),
            _ => None,
        };

        let mut response = AstgenResponse::success(location, lang_id);
        response.hash = Some(CacheStore::hash(&source));
        response.ast = Some(ast_nodes);
        response.snippet = snip;
        collect_diagnostics(root, &source, &mut response);
        // 上限を超えた深さは黙って打ち切らず、何段まで展開したかを申告する。
        if p.depth > extractor::MAX_AST_DEPTH {
            response
                .diagnostics
                .push(crate::models::diagnostic::Diagnostic {
                    severity: crate::models::diagnostic::Severity::Warning,
                    message: format!(
                        "AST depth {} exceeds the limit; expanded {} levels",
                        p.depth,
                        extractor::MAX_AST_DEPTH
                    ),
                    line: None,
                    column: None,
                });
        }
        debug!(
            path = p.path,
            language = ?lang_id,
            ast_nodes = response.ast.as_ref().map(|a| a.len()).unwrap_or(0),
            diagnostics = response.diagnostics.len(),
            "extract_ast completed"
        );
        Ok(response)
    }

    /// ソースファイルからシンボルを抽出し、診断情報も返す。
    ///
    /// `LangId::is_lexer_only()` な言語 (現状 Xojo) は手書き lexer で抽出する。
    /// tree-sitter は使わないためメモリ消費は入力サイズに対して線形ではなく定数倍に近い。
    pub fn extract_symbols(&self, path: &str) -> Result<AstgenResponse> {
        self.extract_symbols_with_query(path, None)
    }

    /// カスタム tree-sitter クエリ付きのシンボル抽出 (`symbols --query` / session の
    /// `query` フィールド)。`query` が `None` なら built-in クエリ (従来動作)。
    /// 不正なクエリ・未知 capture は `INVALID_REQUEST` を返し、silent no-op にしない。
    pub fn extract_symbols_with_query(
        &self,
        path: &str,
        query: Option<&str>,
    ) -> Result<AstgenResponse> {
        debug!(path = path, query = ?query, "extract_symbols called");
        let (utf8_path, source, lang_id) = self.load_source(path)?;

        // lexer-only 言語は tree-sitter を使わず手書き lexer で抽出する。
        if let DetectedLang::LexerOnly(lexer_lang) = lang_id.detected() {
            if query.is_some() {
                return Err(crate::error::AstroError::new(
                    crate::error::ErrorCode::InvalidRequest,
                    format!("--query is not supported for lexer-only language: {lang_id}"),
                )
                .into());
            }
            let syms = lexer::extract_symbols(&source, lexer_lang);
            let location = LocationKey::file_only(path);
            let mut response = AstgenResponse::success(location, lang_id);
            response.hash = Some(CacheStore::hash(&source));
            response.symbols = Some(syms);
            // lexer 経路では tree-sitter 診断 (構文エラー等) は出ない。
            debug!(
                path = path,
                language = ?lang_id,
                symbols = response.symbols.as_ref().map(|s| s.len()).unwrap_or(0),
                "extract_symbols completed (lexer)"
            );
            return Ok(response);
        }

        let tree = self.parse_tree(utf8_path, &source, lang_id)?;
        let root = tree.root_node();

        let syms = match query {
            Some(q) => symbols::extract_symbols_with_custom_query(root, &source, lang_id, q)?,
            None => symbols::list_symbols(root, &source, lang_id)?,
        };

        let location = LocationKey::file_only(path);
        let mut response = AstgenResponse::success(location, lang_id);
        response.hash = Some(CacheStore::hash(&source));
        response.symbols = Some(syms);
        collect_diagnostics(root, &source, &mut response);
        debug!(
            path = path,
            language = ?lang_id,
            symbols = response.symbols.as_ref().map(|s| s.len()).unwrap_or(0),
            diagnostics = response.diagnostics.len(),
            "extract_symbols completed"
        );
        Ok(response)
    }

    /// ソースファイルからコールグラフを抽出する。
    pub fn extract_calls(&self, path: &str, function: Option<&str>) -> Result<CallGraph> {
        debug!(path = path, function = ?function, "extract_calls called");
        let ParsedFile {
            source,
            tree,
            lang_id,
        } = self.load_parsed_file(path)?;
        let root = tree.root_node();

        let edges = calls::extract_calls(root, &source, lang_id, function)?;

        let graph = CallGraph {
            language: lang_id.to_string(),
            calls: edges,
        };
        debug!(
            path = path,
            function = ?function,
            call_edges = graph.calls.len(),
            "extract_calls completed"
        );
        Ok(graph)
    }

    /// ソースファイルのコールグラフから Mermaid のシーケンス図を生成する。
    pub fn generate_sequence(
        &self,
        path: &str,
        function: Option<&str>,
    ) -> Result<SequenceDiagramResult> {
        debug!(path = path, function = ?function, "generate_sequence called");
        let graph = self.extract_calls(path, function)?;
        let result =
            crate::engine::sequence::generate_sequence_diagram(&graph.calls, &graph.language);
        debug!(
            path = path,
            participants = result.participants.len(),
            "generate_sequence completed"
        );
        Ok(result)
    }

    /// ソースファイルから import/export 依存関係を抽出する。
    pub fn extract_imports(&self, path: &str) -> Result<ImportsResult> {
        debug!(path = path, "extract_imports called");
        let ParsedFile {
            source,
            tree,
            lang_id,
        } = self.load_parsed_file(path)?;
        let root = tree.root_node();

        let edges = imports::extract_imports(root, &source, lang_id)?;
        let language = lang_id.to_string();

        let result = ImportsResult {
            language,
            imports: edges,
        };
        debug!(
            path = path,
            imports = result.imports.len(),
            "extract_imports completed"
        );
        Ok(result)
    }

    /// ソースファイルを指定ルールで lint する。
    pub fn lint_file(
        &self,
        path: &str,
        rules: &[crate::models::lint::Rule],
    ) -> Result<crate::models::lint::LintResult> {
        debug!(path = path, rules = rules.len(), "lint_file called");
        let ParsedFile {
            source,
            tree,
            lang_id,
        } = self.load_parsed_file(path)?;
        let root = tree.root_node();

        let (matches, warnings) = lint::lint_file(root, &source, lang_id, rules)?;
        let language = lang_id.to_string();

        let result = crate::models::lint::LintResult {
            language,
            matches,
            warnings,
        };
        debug!(
            path = path,
            matches = result.matches.len(),
            "lint_file completed"
        );
        Ok(result)
    }

    /// 複数ファイルを横断してシンボル参照を検索する。
    pub fn find_references(&self, name: &str, dir: &str, glob: Option<&str>) -> Result<RefsResult> {
        self.find_references_with_generated(name, dir, glob, false)
    }

    /// Reference search with an explicit generated-file policy.
    pub fn find_references_with_generated(
        &self,
        name: &str,
        dir: &str,
        glob: Option<&str>,
        include_generated: bool,
    ) -> Result<RefsResult> {
        Ok(self
            .find_references_page(name, dir, glob, include_generated, None)?
            .results)
    }

    pub(crate) fn find_references_page(
        &self,
        name: &str,
        dir: &str,
        glob: Option<&str>,
        include_generated: bool,
        limit: Option<usize>,
    ) -> Result<RefPage<RefsResult>> {
        debug!(name = name, dir = dir, glob = ?glob, "find_references called");
        let canonical_dir = self.validate_dir(dir)?;

        let scan = refs::scan_references(
            name,
            &canonical_dir,
            glob,
            refs::FileScanOptions { include_generated },
            limit,
        )?;
        reject_unsupported_only_scope(scan.unsupported_only.as_ref())?;

        // 絶対パスを `dir` 基準の相対パスへ変換する。
        let mut omitted = std::collections::HashMap::new();
        let references = unpack_references(scan.references, name, &canonical_dir, &mut omitted);

        let result = RefsResult {
            symbol: name.to_string(),
            references,
            skipped: scan.skipped,
            truncations: scan
                .unanalyzable
                .into_iter()
                .chain(scan.generated_undetermined)
                .collect(),
            result_summary: None,
            failed_files: scan.failed_files,
        };
        debug!(
            name = name,
            dir = dir,
            references = result.references.len(),
            "find_references completed"
        );
        Ok(RefPage {
            results: result,
            omitted,
        })
    }

    /// 複数シンボルの参照をバッチで横断検索する。
    pub fn find_references_batch(
        &self,
        names: &[String],
        dir: &str,
        glob: Option<&str>,
    ) -> Result<Vec<RefsResult>> {
        self.find_references_batch_with_generated(names, dir, glob, false)
    }

    /// Batch reference search with shared generated-file omission metadata.
    ///
    /// The metadata is attached once to the first result. This preserves the
    /// existing array/NDJSON shape and avoids repeating the same path list for
    /// every requested symbol.
    pub fn find_references_batch_with_generated(
        &self,
        names: &[String],
        dir: &str,
        glob: Option<&str>,
        include_generated: bool,
    ) -> Result<Vec<RefsResult>> {
        Ok(self
            .find_references_batch_page(names, dir, glob, include_generated, None)?
            .results)
    }

    pub(crate) fn find_references_batch_page(
        &self,
        names: &[String],
        dir: &str,
        glob: Option<&str>,
        include_generated: bool,
        limit: Option<usize>,
    ) -> Result<RefPage<Vec<RefsResult>>> {
        self.find_references_batch_with_generated_policy::<true>(
            names,
            dir,
            glob,
            include_generated,
            RefSearchAudience::User(limit),
            None,
        )
    }

    /// 関数等の API 判定用。Bash の変数出現を同名関数への参照として数えない。
    pub(crate) fn find_symbol_references_batch(
        &self,
        names: &[String],
        dir: &str,
        glob: Option<&str>,
    ) -> Result<Vec<RefsResult>> {
        Ok(self
            .find_references_batch_with_generated_policy::<false>(
                names,
                dir,
                glob,
                false,
                RefSearchAudience::Internal,
                None,
            )?
            .results)
    }

    pub(crate) fn find_symbol_references_batch_with_diagnostics(
        &self,
        names: &[String],
        dir: &str,
        glob: Option<&str>,
    ) -> Result<(Vec<RefsResult>, usize)> {
        let mut parse_error_files = 0;
        let results = self.find_references_batch_with_generated_policy::<false>(
            names,
            dir,
            glob,
            false,
            RefSearchAudience::Internal,
            Some(&mut parse_error_files),
        )?;
        Ok((results.results, parse_error_files))
    }

    fn find_references_batch_with_generated_policy<const OCCURRENCES: bool>(
        &self,
        names: &[String],
        dir: &str,
        glob: Option<&str>,
        include_generated: bool,
        audience: RefSearchAudience,
        parse_error_files: Option<&mut usize>,
    ) -> Result<RefPage<Vec<RefsResult>>> {
        debug!(names = ?names, dir = dir, glob = ?glob, "find_references_batch called");
        let canonical_dir = self.validate_dir(dir)?;

        let (coverage, limit) = match audience {
            RefSearchAudience::User(limit) => (refs::RefCoverage::MatchingNames, limit),
            RefSearchAudience::Internal => (refs::RefCoverage::AllSources, None),
        };
        // 同じ名前を何度指定しても走査は一度。最後の出現に配列を移し、それ以前だけ複製する。
        let mut last = std::collections::HashMap::with_capacity(names.len());
        let mut unique = Vec::new();
        for (i, name) in names.iter().enumerate() {
            if last.insert(name, i).is_none() {
                unique.push(name.clone());
            }
        }
        let scan = refs::scan_references_batch::<OCCURRENCES>(
            &unique,
            &canonical_dir,
            glob,
            refs::FileScanOptions { include_generated },
            coverage,
            limit,
        )?;
        drop(unique);
        if let Some(parse_error_files) = parse_error_files {
            *parse_error_files = scan.parse_error_files;
        }
        if matches!(audience, RefSearchAudience::User(_)) {
            reject_unsupported_only_scope(scan.unsupported_only.as_ref())?;
        }

        // 入力順を保ったまま `Vec<RefsResult>` に変換し、パスも相対化する。
        // どの名前の参照が欠けたか分からないため、内部判定用に全名前に失敗件数を持たせる。
        // 出力時に apply_refs_batch_limits が先頭の結果にまとめる。
        let mut omitted = std::collections::HashMap::new();
        let mut by_name = scan.references;
        let mut results: Vec<RefsResult> = names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let references = if last[name] == i {
                    let bucket = by_name.remove(name).unwrap_or_default();
                    let mut refs = unpack_references(bucket, name, &canonical_dir, &mut omitted);
                    refs.shrink_to_fit();
                    refs
                } else {
                    // 省略分の集計は最後の出現で一度だけ取り出す。
                    let refs = by_name
                        .get(name)
                        .map(|b| b.references.clone())
                        .unwrap_or_default();
                    relativize_paths(refs, &canonical_dir)
                };
                RefsResult {
                    symbol: name.clone(),
                    references,
                    skipped: None,
                    truncations: Vec::new(),
                    result_summary: None,
                    failed_files: scan.failed_files,
                }
            })
            .collect();
        // 走査の申告は全名前で共通なので、先頭の結果にだけ付ける。
        if let Some(first) = results.first_mut() {
            first.skipped = scan.skipped;
            first.truncations = scan
                .unanalyzable
                .into_iter()
                .chain(scan.generated_undetermined)
                .collect();
        }

        debug!(
            names = ?names,
            dir = dir,
            total_refs = results.iter().map(|r| r.references.len()).sum::<usize>(),
            "find_references_batch completed"
        );
        Ok(RefPage { results, omitted })
    }

    /// unified diff がコードベースへ与える影響を解析する。
    ///
    /// `options.exclude_dirs` / `options.exclude_globs` は Pass2 cross-file 検索
    /// から追加で除外したい対象を指定する (固定の `IMPACT_DEFAULT_EXCLUDED_DIRS`
    /// にマージして適用)。
    pub fn analyze_context(
        &self,
        diff: &str,
        dir: &str,
        options: &crate::models::impact::ContextAnalysisOptions,
    ) -> Result<ContextResult> {
        self.analyze_context_at_checkout(
            &crate::engine::diff::DiffAnalysis::new(diff)?,
            dir,
            options,
            dir,
        )
        .map(|(context, _)| context)
    }

    pub(crate) fn analyze_context_at_checkout(
        &self,
        diff: &crate::engine::diff::DiffAnalysis<'_>,
        dir: &str,
        options: &crate::models::impact::ContextAnalysisOptions,
        checkout: &str,
    ) -> Result<(ContextResult, impact::ReviewImpactEvidence)> {
        let mut changes = Vec::new();
        let mut queried =
            self.analyze_context_streaming_at_checkout(diff, dir, options, checkout, |impact| {
                changes.push(impact);
                Ok(())
            })?;
        Ok((
            ContextResult {
                changes,
                rust_type_evidence: options
                    .rust_type_evidence
                    .as_ref()
                    .map(|e| e.scope().clone()),
                skipped: None,
                truncations: std::mem::take(&mut queried.truncations),
            },
            queried,
        ))
    }

    /// context 解析の入力検証だけを行う。
    ///
    /// streaming CLI は stdout へ JSON prefix を書き始める前にこれを呼び、
    /// 入力エラー時にも壊れていない JSON エラーを返せるようにする。
    /// `options.exclude_globs` の構文も先行検証して、streaming JSON の prefix を
    /// 出した後に silent empty 結果を返すのを防ぐ。
    pub fn validate_context_inputs(
        &self,
        diff: &str,
        dir: &str,
        options: &crate::models::impact::ContextAnalysisOptions,
    ) -> Result<()> {
        self.validate_dir(dir)?;
        self.validate_input_size(diff)?;
        validate_exclude_globs(&options.exclude_globs)
    }

    /// unified diff の影響を `FileImpact` 1 件ずつ callback に渡す streaming API。
    ///
    /// CLI 層で JSON を 1 件ずつ stdout に書き出せば、`Vec<FileImpact>` を全件保持する
    /// ことによる数 GB 級のピーク RSS を排除できる。`options.exclude_globs` 等の
    /// 構文不正は実行前に弾く。
    pub fn analyze_context_streaming<F>(
        &self,
        diff: &str,
        dir: &str,
        options: &crate::models::impact::ContextAnalysisOptions,
        on_file_impact: F,
    ) -> Result<()>
    where
        F: FnMut(crate::models::impact::FileImpact) -> Result<()>,
    {
        self.analyze_context_streaming_at_checkout(
            &crate::engine::diff::DiffAnalysis::new(diff)?,
            dir,
            options,
            dir,
            on_file_impact,
        )?
        .ensure_complete()
    }

    pub(crate) fn analyze_context_streaming_at_checkout<F>(
        &self,
        diff: &crate::engine::diff::DiffAnalysis<'_>,
        dir: &str,
        options: &crate::models::impact::ContextAnalysisOptions,
        checkout: &str,
        mut on_file_impact: F,
    ) -> Result<impact::ReviewImpactEvidence>
    where
        F: FnMut(crate::models::impact::FileImpact) -> Result<()>,
    {
        debug!(
            dir = dir,
            diff_bytes = diff.input().len(),
            extra_exclude_dirs = options.exclude_dirs.len(),
            extra_exclude_globs = options.exclude_globs.len(),
            "analyze_context_streaming called"
        );
        let canonical_dir = self.validate_dir(dir)?;
        self.validate_input_size(diff.input())?;
        validate_exclude_globs(&options.exclude_globs)?;

        let mut changes_count = 0usize;
        let mut callers_count = 0usize;
        let mut affected_count = 0usize;

        let queried = impact::analyze_impact_at_checkout(
            diff,
            &canonical_dir,
            options,
            &self.workspace_candidate(checkout),
            |mut impact| {
                // impacted_callers 内の絶対パスを相対パス (`/` 区切り、diff のパスと同じ表記) へ変換する。
                for caller in &mut impact.impacted_callers {
                    if let Ok(rel) = std::path::Path::new(&caller.path).strip_prefix(&canonical_dir)
                    {
                        caller.path = crate::git_support::normalize_workspace_separators(
                            &rel.to_string_lossy(),
                        );
                    }
                }
                changes_count += 1;
                affected_count += impact.affected_symbols.len();
                callers_count += impact.impacted_callers.len();
                on_file_impact(impact)
            },
        )?;

        debug!(
            dir = dir,
            changes = changes_count,
            total_affected = affected_count,
            total_callers = callers_count,
            "analyze_context_streaming completed"
        );
        Ok(queried)
    }

    /// blame ベースの共変更パターンを解析する。
    pub fn analyze_cochange(&self, dir: &str, opts: &CoChangeOptions) -> Result<CoChangeResult> {
        debug!(
            dir = dir,
            source_files = opts.source_files.len(),
            base = ?opts.base,
            min_confidence = opts.min_confidence,
            min_samples = opts.min_samples,
            max_files_per_commit = opts.max_files_per_commit,
            "analyze_cochange called"
        );
        if !opts.min_confidence.is_finite() || !(0.0..=1.0).contains(&opts.min_confidence) {
            bail!(AstroError::new(
                ErrorCode::InvalidRequest,
                format!(
                    "min_confidence must be a finite value in [0.0, 1.0], got {}",
                    opts.min_confidence
                ),
            ));
        }
        if !opts.min_score.is_finite() || !(0.0..=1.0).contains(&opts.min_score) {
            bail!(AstroError::new(
                ErrorCode::InvalidRequest,
                format!(
                    "min_score must be a finite value in [0.0, 1.0], got {}",
                    opts.min_score
                ),
            ));
        }
        if opts.max_files_per_commit == 0 {
            bail!(AstroError::new(
                ErrorCode::InvalidRequest,
                "max_files_per_commit must be >= 1".to_string(),
            ));
        }
        if !opts.smoothing_alpha.is_finite() || opts.smoothing_alpha < 0.0 {
            bail!(AstroError::new(
                ErrorCode::InvalidRequest,
                format!(
                    "smoothing_alpha must be a finite non-negative value, got {}",
                    opts.smoothing_alpha
                ),
            ));
        }
        if !opts.smoothing_beta.is_finite() || opts.smoothing_beta < 0.0 {
            bail!(AstroError::new(
                ErrorCode::InvalidRequest,
                format!(
                    "smoothing_beta must be a finite non-negative value, got {}",
                    opts.smoothing_beta
                ),
            ));
        }

        let canonical_dir = self.validate_dir(dir)?;

        // source_files は git の pathspec として `--` の後ろに渡るためオプション注入は
        // 起きないが、`../` を含むと canonical_dir (= サンドボックス配下に検証済み) の
        // 外にある同一リポジトリ内のファイルを blame できてしまう。dir 検証と同じ場所で
        // 「dir 配下の相対パス」に閉じる (他のパス系 API と検証系列を揃える)。
        //
        // 検証だけでなく**正規化**もここで行う。engine 側の起点除外は生の文字列一致だが、
        // 候補は `git diff-tree --name-only` 由来の正規形なので、`./src/a.rs` や
        // `src//a.rs` のような同値表記だと起点自身が候補として残り
        // 「自分自身との共変更 confidence 1.0」が最上位に出る。MCP の cochange_analyze は
        // エージェントが source_files を組み立てるため実運用で踏みやすい。
        // (`is_contained_relative` 側で CurDir を弾く案は採れない — 既存テストが
        // `./src/main.rs` を正当な入力として固定している。)
        //
        // 上限 (`max_source_files`) はここで **正規化後の unique 件数**に対して掛ける。
        // engine 側の判定より前に置くのは、暴走防止の上限が「大量確保と全件比較を
        // 終えてから」効くのでは意味が無いため。dedup は `Vec::contains` の O(N²) では
        // なく `HashSet` で行い、`Vec` は入力順の保持だけに使う。
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut normalized_sources: Vec<String> = Vec::new();
        for f in &opts.source_files {
            let Some(normalized) = normalize_contained_relative(f) else {
                bail!(AstroError::new(
                    ErrorCode::PathOutOfBounds,
                    format!(
                        "source_files must be a relative path under --dir \
                         (no '..', no absolute or drive-qualified prefix): {f}"
                    ),
                ));
            };
            // 同値表記が複数指定された場合は先勝ちで畳む (出力順は入力順のまま)。
            if !seen.insert(normalized.clone()) {
                continue;
            }
            if opts.max_source_files > 0 && normalized_sources.len() >= opts.max_source_files {
                bail!(AstroError::new(
                    ErrorCode::InvalidRequest,
                    format!(
                        "source_files count exceeds --max-source-files limit {}; \
                         narrow --paths or raise the limit explicitly",
                        opts.max_source_files,
                    ),
                ));
            }
            normalized_sources.push(normalized);
        }

        let dir_str = canonical_dir.to_string_lossy();

        let normalized_opts = CoChangeOptions {
            source_files: normalized_sources,
            ..opts.clone()
        };
        let result = crate::engine::cochange::analyze_cochange(&dir_str, &normalized_opts)?;
        debug!(
            dir = dir,
            entries = result.entries.len(),
            commits_analyzed = result.commits_analyzed,
            "analyze_cochange completed"
        );
        Ok(result)
    }
}

// ---------------------------------------------------------------------------
// 入力検証ヘルパー
// ---------------------------------------------------------------------------

/// `--dir` 基準の相対パスとして安全かを字句レベルで判定する。
///
/// `..` (ParentDir) / `/` (RootDir) / Windows のドライブ修飾 (Prefix, `C:foo` 含む) を
/// `Path::components()` の 1 判定でまとめて弾く。文字列 prefix 判定では
/// `C:foo` のような drive-relative 形式を取りこぼすため components を使う。
///
/// blame は base リビジョン側の履歴を辿るので、working tree に実体が無い
/// (base 時点にしか存在しない) ファイルも正当な入力になる。したがって
/// canonicalize による実在確認は行わない。
/// `normalize_contained_relative` の真偽値ラッパー。
///
/// 本番経路は正規化結果を必要とするため `normalize_contained_relative` を直接呼ぶ。
/// 「安全なパスか」だけを問う既存テストの可読性を保つために test 専用で残す
/// (本番から参照が無いので `#[cfg(test)]` を外すと dead_code で clippy が落ちる)。
#[cfg(test)]
fn is_contained_relative(p: &str) -> bool {
    normalize_contained_relative(p).is_some()
}

/// `--dir` 基準の相対パスを検証しつつ正規形へ畳む。安全でなければ `None`。
///
/// `.` (CurDir) と連続スラッシュを落とし、残った `Normal` セグメントを `/` で再結合する。
/// 検証と正規化を 1 関数にまとめるのは、「検証は通したが正規化を忘れた経路」が生まれる
/// のを防ぐため (engine 側の起点除外は生の文字列一致なので、正規化漏れは
/// 「自分自身との共変更」という誤検出になって表に出る)。
///
/// `..` (ParentDir) / `/` (RootDir) / Windows のドライブ修飾 (Prefix, `C:foo` 含む) と、
/// 正規化した結果が空になる入力 (`.` / `./` 等) は `None`。
fn normalize_contained_relative(p: &str) -> Option<String> {
    use std::path::Component;
    if p.is_empty() {
        return None;
    }
    let mut segments: Vec<&str> = Vec::new();
    for component in Path::new(p).components() {
        match component {
            Component::Normal(seg) => segments.push(seg.to_str()?),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if segments.is_empty() {
        return None;
    }
    Some(segments.join("/"))
}

/// `--exclude-glob` の構文を `ignore::overrides::OverrideBuilder` で先行検証する。
///
/// 不正なパターンや空文字を analyze_context 開始前にエラー化することで、streaming
/// CLI が JSON prefix を出した後に silent empty 結果を返すのを防ぐ。
fn validate_exclude_globs(globs: &[String]) -> Result<()> {
    if globs.is_empty() {
        return Ok(());
    }
    let mut ob = ignore::overrides::OverrideBuilder::new(".");
    for g in globs {
        if g.is_empty() {
            bail!(AstroError::new(
                ErrorCode::InvalidRequest,
                "exclude-glob must not be empty".to_string(),
            ));
        }
        let negated = if g.starts_with('!') {
            g.clone()
        } else {
            format!("!{g}")
        };
        ob.add(&negated).map_err(|e| {
            anyhow::anyhow!(AstroError::new(
                ErrorCode::InvalidRequest,
                format!("invalid exclude-glob '{g}': {e}"),
            ))
        })?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// パス補助関数
// ---------------------------------------------------------------------------

fn unpack_references(
    bucket: refs::RefBucket,
    name: &str,
    dir: &Path,
    omitted: &mut std::collections::HashMap<String, crate::models::result_summary::RollupCounts>,
) -> Vec<crate::models::reference::SymbolReference> {
    if let Some(mut tail) = bucket.omitted {
        for (path, count) in std::mem::take(&mut tail.per_file) {
            let relative = Path::new(&path)
                .strip_prefix(dir)
                .map(|rel| {
                    crate::git_support::normalize_workspace_separators(&rel.to_string_lossy())
                })
                .unwrap_or(path);
            *tail.per_file.entry(relative).or_default() += count;
        }
        omitted.insert(name.to_owned(), *tail);
    }
    relativize_paths(bucket.references, dir)
}

/// 絶対パスを `dir` 基準の相対パス (`/` 区切り) へ変換する。
/// `dir` 配下でないパスはそのまま残す。
///
/// 区切りを `/` にそろえるのは、API 差分の判定が参照パスを diff のパス (常に `/` 区切り) と
/// 文字列で突き合わせるため (Windows で `\` のままだと、同一 diff 内の参照や削除シンボルの
/// 帰属が一致しない)。
fn relativize_paths(
    mut refs: Vec<crate::models::reference::SymbolReference>,
    dir: &std::path::Path,
) -> Vec<crate::models::reference::SymbolReference> {
    for r in &mut refs {
        if let Ok(rel) = std::path::Path::new(&r.path).strip_prefix(dir) {
            r.path = crate::git_support::normalize_workspace_separators(&rel.to_string_lossy());
        }
    }
    refs
}

/// 参照検索の結果を誰が読むか。検索範囲に検索できる入力が無いことをエラーにするかを決める。
///
/// Bash の変数を数えるか (`OCCURRENCES`) は参照の意味を変える別の方針なので、この判定には
/// 流用しない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefSearchAudience {
    /// CLI / session / MCP の利用者。結果の 0 件を「参照が無い」と読むので、検索できなかった
    /// ことはエラーにして区別させる。
    User(Option<usize>),
    /// API 差分などの内部判定。従来どおり、検索できる入力が無ければ参照 0 件として扱う。
    Internal,
}

/// 検索範囲のどのファイルも参照を検索できる言語でなければ `UNSUPPORTED_LANGUAGE` にする。
///
/// `symbols --path` が未対応言語のファイルをエラーにするのと揃える。成功の空結果で返すと、
/// 「0 件ならそれを結果として扱う」利用者が、検索できなかったファイルの参照を「無い」と
/// 読み違える。
fn reject_unsupported_only_scope(scope: Option<&refs::UnsupportedScope>) -> Result<()> {
    match scope {
        Some(scope) => Err(AstroError::new(ErrorCode::UnsupportedLanguage, scope.message()).into()),
        None => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// 診断情報ヘルパー（AppService の全コード経路で共有）
// ---------------------------------------------------------------------------

fn collect_diagnostics(root: tree_sitter::Node<'_>, source: &[u8], response: &mut AstgenResponse) {
    if root.has_error() {
        collect_error_nodes(root, &mut response.diagnostics);
        if response.language == crate::language::LangId::Bash {
            response
                .diagnostics
                .push(crate::models::diagnostic::Diagnostic {
                    severity: crate::models::diagnostic::Severity::Warning,
                    message: crate::engine::bash_parse_recovery::parse_error_message(
                        &response.location.path,
                        source,
                    )
                    .to_owned(),
                    line: None,
                    column: None,
                });
        }
    }
    if matches!(
        response.language,
        LangId::Javascript | LangId::Typescript | LangId::Tsx
    ) {
        let native_count = response.diagnostics.len();
        crate::engine::js_string::visit_unescaped_line_breaks(root, source, |point| {
            response
                .diagnostics
                .push(crate::models::diagnostic::Diagnostic {
                    severity: crate::models::diagnostic::Severity::Error,
                    message: "Parse error: unescaped line break in string literal".to_owned(),
                    line: Some(point.row),
                    column: Some(point.column),
                });
        });
        if native_count > 0 && native_count < response.diagnostics.len() {
            response.diagnostics.sort_by_key(|d| (d.line, d.column));
        }
    }
}

/// エラーを含む部分木だけを前順に辿り、ERROR / MISSING ノードを診断として集める。
///
/// 再帰で書くと、括弧が数万段入れ子になった中に構文エラーがあるファイル 1 つで
/// スタックが溢れ、session / MCP サーバー / バッチがプロセスごと落ちる。
/// 明示スタックで辿り、子は逆順に積んで再帰版と同じ順序で診断を出す。
fn collect_error_nodes(
    root: tree_sitter::Node<'_>,
    diagnostics: &mut Vec<crate::models::diagnostic::Diagnostic>,
) {
    let mut pending = vec![root];
    let mut children = Vec::new();
    while let Some(node) = pending.pop() {
        let mut cursor = node.walk();
        children.clear();
        children.extend(
            node.children(&mut cursor)
                .filter(|child| child.has_error() || child.is_error() || child.is_missing()),
        );
        // 補った字句に名前が無いと子に現れず、中身の無いノードだけが残る (Kotlin の `fun f(: Int)` の引数の名前)。
        let is_made_up = node.has_error() && children.is_empty() && node.byte_range().is_empty();
        if node.is_error() || node.is_missing() || is_made_up {
            diagnostics.push(crate::models::diagnostic::Diagnostic {
                severity: crate::models::diagnostic::Severity::Error,
                message: format!(
                    "Parse error: {} at {}:{}",
                    node.kind(),
                    node.start_position().row,
                    node.start_position().column
                ),
                line: Some(node.start_position().row),
                column: Some(node.start_position().column),
            });
        }
        pending.extend(children.drain(..).rev());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_limited_pages_match_full_results() {
        use crate::models::result_summary::ResultLimits;
        use crate::output::{OutputFormat, OutputOptions, limit, serialize_document};

        let repo = tempfile::tempdir().unwrap();
        let dir = repo.path().to_str().unwrap();
        let service = AppService::new();
        let names = ["hot", "rare", "hot", "missing"].map(str::to_owned);
        for i in 0..18 {
            std::fs::write(
                repo.path().join(format!("{i:02}.py")),
                "hot(); hot(); hot()\n".repeat(i + 1),
            )
            .unwrap();
        }
        std::fs::write(repo.path().join("zzz.py"), "def hot(): pass\nrare()\n").unwrap();
        std::fs::write(repo.path().join("skip.py"), "# @generated\nhot()\n").unwrap();
        std::fs::write(repo.path().join("unknown.m"), "hot()\n").unwrap();
        let all = service.find_references_batch(&names, dir, None).unwrap();
        assert_eq!(all.len(), names.len());
        assert_eq!(all[0].references.len(), 514);
        assert_eq!(all[0].references[0].path, "zzz.py");
        assert_eq!(all[0].references[1].column, 0);
        assert_eq!(all[0].references[2].column, 7);
        assert_eq!(all[1].references.len(), 1);
        assert_eq!(all[2].references.len(), 514);
        assert!(all[3].references.is_empty());
        for (max_results, token_budget, format) in [
            (Some(0), None, OutputFormat::Json),
            (Some(9), None, OutputFormat::Json),
            (Some(100), Some(510), OutputFormat::Json),
            (Some(100), Some(760), OutputFormat::Toon),
            (Some(7), Some(256), OutputFormat::Auto),
            (None, Some(1000), OutputFormat::Json),
        ] {
            let limits = ResultLimits {
                max_results,
                token_budget,
            };
            let output = OutputOptions::resolve(Some(format), OutputFormat::Json, false);
            let page = service
                .find_references_batch_page(&names, dir, None, false, max_results)
                .unwrap();
            if let Some(limit) = max_results {
                assert!(page.results.iter().all(|r| r.references.len() <= limit));
                assert_eq!(page.omitted["hot"].total, 514 - limit);
            }
            let mut expected = all.clone();
            limit::apply_refs_batch_limits(&mut expected, limits, |items| {
                serialize_document(items, output)
            })
            .unwrap();
            let actual = page
                .finish(limits, |items| serialize_document(items, output))
                .unwrap();
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(expected).unwrap(),
                "{limits:?} {format:?}"
            );
            let mut expected = all[0].clone();
            limit::apply_refs_limits(&mut expected, limits, |item| {
                serialize_document(item, output)
            })
            .unwrap();
            let page = service
                .find_references_page("hot", dir, None, false, max_results)
                .unwrap();
            let actual = page
                .finish(limits, |item| serialize_document(item, output))
                .unwrap();
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(expected).unwrap(),
                "{limits:?} {format:?}"
            );
        }
    }

    /// `normalize_contained_relative` は検証と正規化を同時に行う。
    ///
    /// engine 側の起点除外は生の文字列一致だが、候補は `git diff-tree --name-only` 由来の
    /// 正規形なので、`./src/a.rs` や `src//a.rs` を素通しすると起点自身が候補に残り
    /// 「自分自身との共変更 confidence 1.0」が最上位に出る。
    #[test]
    fn normalize_contained_relative_folds_equivalent_spellings() {
        // 同値表記はすべて同じ正規形へ畳まれる。
        for spelling in [
            "src/a.rs",
            "./src/a.rs",
            "src//a.rs",
            "src/./a.rs",
            "./src/./a.rs",
        ] {
            assert_eq!(
                normalize_contained_relative(spelling).as_deref(),
                Some("src/a.rs"),
                "{spelling} は src/a.rs へ正規化されること"
            );
        }
        // 対照: 安全でない入力は従来どおり None (= 検証エラー)。
        // Windows のドライブ修飾は Prefix コンポーネントになる platform でのみ弾けるため、
        // ここでは platform 非依存のケースだけを見る
        // (`is_contained_relative_rejects_windows_drive_paths` が cfg(windows) で担当)。
        for bad in ["", ".", "./", "..", "../secret.rs", "/etc/passwd"] {
            assert_eq!(
                normalize_contained_relative(bad),
                None,
                "{bad:?} は拒否されること"
            );
        }
        // 対照: 正規化しても中身が変わらない入力はそのまま。
        assert_eq!(
            normalize_contained_relative("main.rs").as_deref(),
            Some("main.rs")
        );
    }

    #[test]
    fn is_contained_relative_accepts_plain_relative_paths() {
        assert!(is_contained_relative("src/main.rs"));
        assert!(is_contained_relative("main.rs"));
        // `./` 始まりは CurDir コンポーネントなので許可する
        assert!(is_contained_relative("./src/main.rs"));
        assert!(is_contained_relative("a/./b.rs"));
        // 名前に `..` を含むだけのパスは ParentDir ではない
        assert!(is_contained_relative("src/..hidden.rs"));
        assert!(is_contained_relative("src/a..b.rs"));
    }

    #[test]
    fn is_contained_relative_rejects_escapes() {
        // 空文字
        assert!(!is_contained_relative(""));
        // 親ディレクトリ参照 (先頭・途中いずれも)
        assert!(!is_contained_relative(".."));
        assert!(!is_contained_relative("../secret.rs"));
        assert!(!is_contained_relative("src/../../secret.rs"));
        // POSIX 絶対パス
        assert!(!is_contained_relative("/etc/passwd"));
    }

    #[cfg(windows)]
    #[test]
    fn is_contained_relative_rejects_windows_drive_paths() {
        // ドライブ修飾は Prefix コンポーネントになる。`C:foo` (drive-relative) も
        // Path::join が self を置換するため拒否する必要がある。
        assert!(!is_contained_relative(r"C:\Windows\System32"));
        assert!(!is_contained_relative("C:/Windows/System32"));
        assert!(!is_contained_relative("C:foo"));
        assert!(!is_contained_relative(r"\\server\share\x"));
    }

    /// sandbox 内から `../` で外部ファイルを blame できてしまう抜け道を塞ぐ。
    /// dir だけを検証していた頃は git の pathspec が cwd 基準で解決され、
    /// dir の外にある同一リポジトリ内ファイルの存在有無・共変更が漏れていた。
    #[test]
    fn cochange_rejects_source_files_outside_dir() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        let service = AppService::sandboxed(sub.clone()).unwrap();
        let opts = crate::models::cochange::CoChangeOptions {
            source_files: vec!["../outside.rs".to_string()],
            ..Default::default()
        };
        let err = service
            .analyze_cochange(".", &opts)
            .expect_err("../ を含む source_files は拒否されるべき");
        assert!(
            err.to_string().contains("PATH_OUT_OF_BOUNDS"),
            "PathOutOfBounds で失敗すべき: {err}"
        );
    }

    /// 制限なしサービスの生成
    #[test]
    fn new_creates_unrestricted_service() {
        let service = AppService::new();
        assert!(service.workspace_root.is_none());
        assert_eq!(service.max_input_size, 0);
    }

    /// Default trait が new() と同じ結果を返す
    #[test]
    fn default_equals_new() {
        let service = AppService::default();
        assert!(service.workspace_root.is_none());
    }

    /// sandboxed で有効なディレクトリを指定した場合
    #[test]
    fn sandboxed_valid_directory() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::sandboxed(dir.path().to_path_buf()).unwrap();
        assert!(service.workspace_root.is_some());
        assert_eq!(service.max_input_size, 100 * 1024 * 1024);
    }

    /// 検索範囲に参照を検索できるファイルが無いとき、利用者向けの検索だけをエラーにする。
    ///
    /// API 差分などの内部判定は従来どおり参照 0 件として扱う (エラーにすると、対応言語の
    /// ファイルを全部消した diff のような正当な入力で判定そのものが止まる)。
    #[test]
    fn unsupported_only_scope_is_an_error_only_for_user_searches() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("sample.applescript"),
            "on greet()\nend greet\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("README.md"), "# doc\n").unwrap();
        let service = AppService::new();
        let root = dir.path().to_str().unwrap();
        let names = vec!["greet".to_string()];
        let code_of = |err: anyhow::Error| err.downcast::<AstroError>().map(|e| e.code).ok();

        let single = service.find_references(&names[0], root, None).unwrap_err();
        assert_eq!(code_of(single), Some(ErrorCode::UnsupportedLanguage));
        let batch = service
            .find_references_batch(&names, root, None)
            .unwrap_err();
        assert_eq!(code_of(batch), Some(ErrorCode::UnsupportedLanguage));

        let internal = service
            .find_symbol_references_batch(&names, root, None)
            .expect("内部判定はエラーにしない");
        assert_eq!(internal.len(), 1);
        assert!(internal[0].references.is_empty());

        // 対照: 対応言語のファイルが 1 件でもあれば検索でき、未対応のソースは申告する。
        std::fs::write(dir.path().join("a.sh"), "greet() { :; }\n").unwrap();
        let found = service.find_references(&names[0], root, None).unwrap();
        assert_eq!(found.references.len(), 1);
        assert_eq!(found.truncations.len(), 1, "{:?}", found.truncations);
        assert!(!found.input_is_complete());
    }

    /// sandboxed で存在しないパスを指定するとエラー
    #[test]
    fn sandboxed_nonexistent_path() {
        let result = AppService::sandboxed(PathBuf::from("/nonexistent/path"));
        assert!(result.is_err());
    }

    /// sandboxed でファイル（ディレクトリでない）を指定するとエラー
    #[test]
    fn sandboxed_file_not_directory() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        std::fs::write(&file_path, "hello").unwrap();
        let result = AppService::sandboxed(file_path);
        assert!(result.is_err());
    }

    /// validate_path でワークスペース外のパスを拒否する
    #[test]
    fn validate_path_rejects_outside_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::sandboxed(dir.path().to_path_buf()).unwrap();
        // /tmp 自体はワークスペース外
        let result = service.validate_path("/etc/passwd");
        assert!(result.is_err());
    }

    /// validate_path で存在しないファイルをエラーにする
    #[test]
    fn validate_path_rejects_nonexistent() {
        let service = AppService::new();
        let result = service.validate_path("/nonexistent/file.rs");
        assert!(result.is_err());
    }

    /// validate_dir でファイルパスを拒否する
    #[test]
    fn validate_dir_rejects_file() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        std::fs::write(&file_path, "hello").unwrap();
        let service = AppService::new();
        let result = service.validate_dir(file_path.to_str().unwrap());
        assert!(result.is_err());
    }

    /// validate_input_size で上限超過を拒否する
    #[test]
    fn validate_input_size_rejects_oversized() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::sandboxed(dir.path().to_path_buf()).unwrap();
        let large = "x".repeat(100 * 1024 * 1024 + 1);
        let result = service.validate_input_size(&large);
        assert!(result.is_err());
    }

    /// validate_input_size で無制限モード（max_input_size=0）では何でも許可
    #[test]
    fn validate_input_size_unlimited() {
        let service = AppService::new();
        let large = "x".repeat(200 * 1024 * 1024);
        let result = service.validate_input_size(&large);
        assert!(result.is_ok());
    }

    /// relativize_paths でディレクトリ内のパスを相対化する
    #[test]
    fn relativize_paths_converts_absolute() {
        use crate::models::reference::SymbolReference;
        let dir = std::path::Path::new("/home/user/project");
        let refs = vec![SymbolReference {
            path: "/home/user/project/src/main.rs".to_string(),
            line: 10,
            column: 5,
            context: None,
            kind: None,
            confidence: None,
        }];
        let result = relativize_paths(refs, dir);
        assert_eq!(result[0].path, "src/main.rs");
    }

    /// Windows でも相対パスの区切りは `/` (diff のパスと突き合わせるため)
    #[cfg(windows)]
    #[test]
    fn relativize_paths_uses_forward_slashes_on_windows() {
        use crate::models::reference::SymbolReference;
        let dir = std::path::Path::new(r"C:\repo");
        let refs = vec![SymbolReference {
            path: r"C:\repo\src\engine\main.rs".to_string(),
            line: 1,
            column: 0,
            context: None,
            kind: None,
            confidence: None,
        }];
        let result = relativize_paths(refs, dir);
        assert_eq!(result[0].path, "src/engine/main.rs");
    }

    /// relativize_paths でディレクトリ外のパスはそのまま
    #[test]
    fn relativize_paths_keeps_outside() {
        use crate::models::reference::SymbolReference;
        let dir = std::path::Path::new("/home/user/project");
        let refs = vec![SymbolReference {
            path: "/other/path/file.rs".to_string(),
            line: 1,
            column: 0,
            context: None,
            kind: None,
            confidence: None,
        }];
        let result = relativize_paths(refs, dir);
        assert_eq!(result[0].path, "/other/path/file.rs");
    }

    /// extract_symbols で有効な Rust ファイルからシンボルを抽出する
    #[test]
    fn extract_symbols_from_rust_file() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.rs");
        std::fs::write(&file_path, "fn hello() {}\nstruct Foo {}").unwrap();
        let service = AppService::new();
        let result = service
            .extract_symbols(file_path.to_str().unwrap())
            .unwrap();
        let syms = result.symbols.unwrap();
        assert!(syms.iter().any(|s| s.name == "hello"));
        assert!(syms.iter().any(|s| s.name == "Foo"));
    }

    #[test]
    fn session_tree_reuses_one_parse_across_commands() {
        let dir = tempfile::tempdir().unwrap();
        let source = "use std::thread;\nfn run() { thread::yield_now(); }\n";
        std::fs::write(dir.path().join("lib.rs"), source).unwrap();
        let session = AppService::sandboxed(dir.path().into())
            .unwrap()
            .with_session_cache();
        let uncached = AppService::sandboxed(dir.path().into()).unwrap();
        let run = |service: &AppService| {
            PARSE_CALLS.set(0);
            let responses = ["symbols", "imports", "calls"].map(|command| {
                let request = serde_json::json!({"command": command, "path": "lib.rs"});
                crate::commands::handle_request(service, serde_json::from_value(request).unwrap())
                    .unwrap()
            });
            (responses, PARSE_CALLS.get())
        };
        let (expected, count) = run(&uncached);
        assert_eq!(count, 3);
        let (actual, count) = run(&session);
        assert_eq!(actual, expected);
        assert_eq!(count, 1);
        let another = AppService::sandboxed(dir.path().into())
            .unwrap()
            .with_session_cache();
        assert_eq!(run(&another).1, 1);
    }

    #[test]
    fn session_tree_rechecks_paths_and_same_size_rewrites() {
        let dir = tempfile::tempdir().unwrap();
        let session = AppService::sandboxed(dir.path().into())
            .unwrap()
            .with_session_cache();
        let file = dir.path().join("a.rs");
        // mmap 経路で同じ長さの関数宣言を構造の違う宣言に書き換える。
        let padded = |text: &str| format!("{text}{}", " ".repeat(70_000 - text.len()));
        std::fs::write(&file, padded("fn alpha() {}")).unwrap();
        PARSE_CALLS.set(0);
        session.extract_imports("a.rs").unwrap();
        session.extract_calls("./a.rs", None).unwrap();
        assert_eq!(PARSE_CALLS.get(), 1);

        let changed = padded("struct Bravo;");
        std::fs::write(&file, &changed).unwrap();
        let symbols = session.extract_symbols("a.rs").unwrap().symbols.unwrap();
        assert_eq!(symbols[0].name, "Bravo");
        assert_eq!(PARSE_CALLS.get(), 2);

        std::fs::write(dir.path().join("b.rs"), changed).unwrap();
        session.extract_imports("b.rs").unwrap();
        session.extract_imports("a.rs").unwrap();
        assert_eq!(PARSE_CALLS.get(), 4);
        std::fs::remove_file(file).unwrap();
        let error = session.extract_imports("a.rs").unwrap_err();
        assert_eq!(
            error.downcast_ref::<AstroError>().unwrap().code,
            ErrorCode::FileNotFound
        );
        assert_eq!(PARSE_CALLS.get(), 4);
    }

    #[test]
    fn session_tree_skips_large_sources_and_lexer_only_languages() {
        let dir = tempfile::tempdir().unwrap();
        let session = AppService::sandboxed(dir.path().into())
            .unwrap()
            .with_session_cache();
        PARSE_CALLS.set(0);
        std::fs::write(
            dir.path().join("big.rs"),
            vec![b' '; SESSION_TREE_BYTES + 1],
        )
        .unwrap();
        session.extract_imports("big.rs").unwrap();
        session.extract_imports("big.rs").unwrap();
        assert_eq!(PARSE_CALLS.get(), 2);
        std::fs::write(dir.path().join("test.xojo_code"), "").unwrap();
        session.extract_symbols("test.xojo_code").unwrap();
        let error = session.extract_imports("test.xojo_code").unwrap_err();
        assert_eq!(
            error.downcast_ref::<AstroError>().unwrap().code,
            ErrorCode::UnsupportedLanguage
        );
    }

    /// from_env で ASTRO_SIGHT_WORKSPACE が未設定の場合は無制限モード
    #[test]
    fn from_env_without_workspace() {
        // Rust 2024 では remove_var は unsafe
        unsafe { std::env::remove_var("ASTRO_SIGHT_WORKSPACE") };
        let service = AppService::from_env().unwrap();
        assert!(service.workspace_root.is_none());
        assert!(service.session_tree.is_some());
    }

    /// validate_path_utf8 で正常 UTF-8 パスは Utf8PathBuf を返す
    #[test]
    fn validate_path_utf8_accepts_valid_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("ok.rs");
        std::fs::write(&file_path, "fn main() {}").unwrap();
        let service = AppService::new();
        let result = service.validate_path_utf8(file_path.to_str().unwrap());
        assert!(result.is_ok());
    }

    /// validate_path_utf8 で存在しないパスは検証段階でエラー
    /// (validate_path 経由のチェックが先行することを担保)
    #[test]
    fn validate_path_utf8_rejects_nonexistent() {
        let service = AppService::new();
        let result = service.validate_path_utf8("/nonexistent/no/such.rs");
        assert!(result.is_err());
    }

    /// validate_path_utf8 でサンドボックス外のパスは PathOutOfBounds で拒否される
    /// (サンドボックスモードの境界保護が UTF-8 化前に効くことを保証)
    #[test]
    fn validate_path_utf8_rejects_outside_sandbox() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::sandboxed(dir.path().to_path_buf()).unwrap();
        // /etc/passwd は通常存在し、サンドボックス外
        let result = service.validate_path_utf8("/etc/passwd");
        assert!(result.is_err());
    }

    #[test]
    fn sandboxed_relative_file_path_is_workspace_relative() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("workspace_only");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(src_dir.join("lib.rs"), "pub fn workspace_symbol() {}\n").unwrap();

        let service = AppService::sandboxed(dir.path().to_path_buf()).unwrap();
        let result = service.extract_symbols("workspace_only/lib.rs");

        assert!(
            result.is_ok(),
            "相対ファイルパスはプロセス cwd ではなくワークスペース基準で解決されるべき"
        );
    }

    #[test]
    fn sandboxed_relative_dir_is_workspace_relative() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("only_in_workspace.rs"), "fn needle() {}\n").unwrap();

        let service = AppService::sandboxed(dir.path().to_path_buf()).unwrap();
        let refs = service
            .find_references("needle", ".", Some("**/*.rs"))
            .expect("ワークスペース相対の . を検索できるべき");

        assert_eq!(refs.references.len(), 1);
        assert_eq!(refs.references[0].path, "only_in_workspace.rs");
    }

    /// 修正前の再帰版。反復版と診断の順序が一致することを確かめる参照実装。
    fn collect_error_nodes_recursive(
        node: tree_sitter::Node<'_>,
        out: &mut Vec<(usize, usize, String)>,
    ) {
        if node.is_error() || node.is_missing() {
            out.push((
                node.start_position().row,
                node.start_position().column,
                node.kind().to_string(),
            ));
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.has_error() || child.is_error() || child.is_missing() {
                collect_error_nodes_recursive(child, out);
            }
        }
    }

    /// 括弧が 1.2 万段入れ子になった中の構文エラーでも、スタックを溢れさせずに診断を集める。
    /// 再帰版はテストスレッドのスタック (2 MiB) で溢れ、プロセスごと落ちていた。
    #[test]
    fn collect_error_nodes_handles_deeply_nested_syntax_error() {
        let source = format!("x = {}1 +{};\n", "(".repeat(12_000), ")".repeat(12_000));
        let tree =
            crate::engine::parser::parse_source(source.as_bytes(), LangId::Javascript).unwrap();
        assert!(tree.root_node().has_error());
        let mut diagnostics = Vec::new();
        collect_error_nodes(tree.root_node(), &mut diagnostics);
        assert!(!diagnostics.is_empty());
    }

    /// 補った字句に名前が無い文法でも、欠けた所を診断に出す。
    #[test]
    fn collect_error_nodes_reports_hidden_missing_tokens() {
        for (source, expected) in [
            ("fun f(: Int) {}\n", "Parse error: simple_identifier at 0:6"),
            (
                "fun interface {\n    fun run()\n}\n",
                "Parse error: type_identifier at 0:13",
            ),
        ] {
            let tree =
                crate::engine::parser::parse_source(source.as_bytes(), LangId::Kotlin).unwrap();
            let mut diagnostics = Vec::new();
            collect_error_nodes(tree.root_node(), &mut diagnostics);
            let messages: Vec<_> = diagnostics.iter().map(|d| d.message.as_str()).collect();
            assert_eq!(messages, [expected], "{source}");
        }
    }

    /// 反復版は再帰版と同じ順序で同じ診断を出す (出力の決定論を変えない)。
    #[test]
    fn collect_error_nodes_keeps_recursive_order() {
        let source = "function a( {\n  let = ;\n}\nconst b = [1, 2\nclass { }\nif (x { y(); }\n";
        let tree =
            crate::engine::parser::parse_source(source.as_bytes(), LangId::Javascript).unwrap();
        assert!(tree.root_node().has_error());
        let mut diagnostics = Vec::new();
        collect_error_nodes(tree.root_node(), &mut diagnostics);
        let mut expected = Vec::new();
        collect_error_nodes_recursive(tree.root_node(), &mut expected);
        assert!(
            expected.len() >= 2,
            "複数の診断が出る入力であること: {expected:?}"
        );
        let actual: Vec<(usize, usize, String)> = diagnostics
            .iter()
            .map(|d| {
                (
                    d.line.unwrap_or_default(),
                    d.column.unwrap_or_default(),
                    d.message
                        .strip_prefix("Parse error: ")
                        .and_then(|rest| rest.split(" at ").next())
                        .unwrap_or_default()
                        .to_string(),
                )
            })
            .collect();
        assert_eq!(actual, expected);
    }
}
