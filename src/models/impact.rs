use serde::{Deserialize, Serialize};

use super::skip::SkipInfo;
use super::truncation::TruncationInfo;

/// unified diff から解析した hunk。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HunkInfo {
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
}

/// 変更の影響を受けるシンボル。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AffectedSymbol {
    /// 証拠の表示に使う所有型付きの名前。参照の照合には name を使う。
    #[serde(skip)]
    pub qualified_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_evidence: Option<crate::models::change_evidence::ChangeEvidence>,
    pub name: String,
    pub kind: String,
    pub change_type: String,
}

/// 検出されたシグネチャ変更。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignatureChange {
    pub name: String,
    pub old_signature: String,
    pub new_signature: String,
}

/// 変更の影響を受ける呼び出し元。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImpactedCaller {
    pub path: String,
    pub name: String,
    pub line: usize,
    /// 影響を引き起こしたシンボル名のリスト
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub symbols: Vec<String>,
    /// receiver-aware 確信度。`exact` / `inferred` / `bare` のいずれか。互換のため省略可。
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub confidence: Option<String>,
    /// `symbols` のうち、消した宣言の名前。利用が残っていること自体が直し忘れなので、差分で触れた
    /// 行やファイルにあっても解決済みにしない。
    #[serde(skip)]
    pub removed_symbols: Vec<String>,
    /// `symbols` のうち、残っている宣言の、直していない利用の名前。引数が新しい宣言に合わないか、公開範囲を
    /// 狭めて使えなくなったので、差分で触れたファイルにあっても解決済みにしない。
    #[serde(skip)]
    pub stale_symbols: Vec<String>,
}

impl ImpactedCaller {
    /// `symbol` の利用が、直し忘れと言い切れるか。
    pub(crate) fn is_unfixed(&self, symbol: &String) -> bool {
        self.removed_symbols.contains(symbol) || self.stale_symbols.contains(symbol)
    }
}

/// 変更内容と hunk 情報を含む解析済み diff ファイル。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffFile {
    pub old_path: String,
    pub new_path: String,
    pub hunks: Vec<HunkInfo>,
    /// 削除ファイル (`new_path == "/dev/null"`) で、unified diff の `-` 行から
    /// 復元した旧側ソース。`extract_exported_symbols_from_git` が base mismatch
    /// 等で失敗した場合のフォールバック AST 解析に使う。新規/変更ファイルでは None。
    #[serde(skip)]
    pub deleted_old_source: Option<Vec<u8>>,
}

/// 単一の変更ファイルに対する影響分析。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileImpact {
    pub path: String,
    pub hunks: Vec<HunkInfo>,
    pub affected_symbols: Vec<AffectedSymbol>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub signature_changes: Vec<SignatureChange>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub impacted_callers: Vec<ImpactedCaller>,
    /// 確信度の低い caller (BareNameOnly + generic method name 等)。
    /// `impacted_callers` のシグナルを破壊しないよう別フィールドで保持する。
    /// 空の場合は出力に含めない (互換維持)。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub low_confidence_callers: Vec<ImpactedCaller>,
    /// import/re-export 行など、存在・名前・シグネチャが維持される限り実装対応不要な参照。
    /// `impacted_callers` の blocking 信号から分離し、レビュー時の優先度を明確にする。
    /// 空の場合は出力に含めない (互換維持)。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub informational_callers: Vec<ImpactedCaller>,
}

impl FileImpact {
    /// 宣言を消しただけで、残っているシンボルの変更が無いか。
    pub(crate) fn only_removes(&self) -> bool {
        let symbols = &self.affected_symbols;
        !symbols.is_empty() && symbols.iter().all(|symbol| symbol.change_type == "removed")
    }
}

/// context（影響分析）のレスポンスエンベロープ。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextResult {
    pub changes: Vec<FileImpact>,
    /// 明示指定した型情報で確認した Rust ビルドの条件。
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rust_type_evidence: Option<crate::engine::rust_type_evidence::RustTypeEvidenceScope>,
    /// git 管理外 dir で `--git` が要求され diff を取得できず skip した場合の理由。
    /// 通常の解析結果では `None` (出力に含まれない・後方互換)。
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub skipped: Option<SkipInfo>,
    /// 解析対象から意図的に外したもの (未追跡の巨大ファイル等)。`skipped` が
    /// 「コマンド全体を解析しなかった」大域 skip なのに対し、これは部分的な打ち切り。
    /// 空なら出力に含まれない (compact 規約)。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub truncations: Vec<TruncationInfo>,
}

/// `analyze_context` / `analyze_impact_streaming` のオプション。
///
/// 既存の固定除外 (`IMPACT_DEFAULT_EXCLUDED_DIRS`: vendor / node_modules /
/// target / build 等) に **追加** で除外したいリポジトリ固有名 (例:
/// `pjproject-2.15`, `openssl_64_1.1.1c`, `third_party`) や glob パターンを
/// ユーザー指定で受け付ける。
///
/// `ASTRO_SIGHT_INCLUDE_VENDOR_FOR_IMPACT=1` と併用した場合、デフォルト除外
/// リストだけが解除され、ユーザー指定の `exclude_dirs` / `exclude_globs` は
/// 引き続き適用される。
#[derive(Debug, Clone, Default)]
pub struct ContextAnalysisOptions {
    /// 明示した Git 作業ツリーとビルド条件に照合済みの型情報。
    #[doc(hidden)]
    pub rust_type_evidence:
        Option<std::sync::Arc<crate::engine::rust_type_evidence::VerifiedRustTypeEvidence>>,
    /// パスセグメント完全一致で除外するディレクトリ名。
    pub exclude_dirs: Vec<String>,

    /// workspace-relative の glob パターン。`refs::collect_files_with_excludes`
    /// で negative override として扱われる (先頭の `!` は不要)。
    pub exclude_globs: Vec<String>,

    /// diff の new 側 (hunk の `+` 側の行番号が指す内容) がどこにあるか。
    /// 変更ファイルの解析はこの内容に対して行う。
    pub new_side: DiffNewSide,

    /// review が同一ファイルの型依存から証明した契約変更 (パス → 公開宣言名)。
    #[doc(hidden)]
    pub derived_contract_changes:
        std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
}

/// diff の new 側の内容がどこにあるか。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DiffNewSide {
    /// 作業ツリーのファイル (`git diff <base>` / `--diff` / `--diff-file` / stdin / session / MCP)。
    #[default]
    WorkingTree,
    /// git の index (`--git --staged` = `git diff --cached <base>`)。作業ツリーに未ステージの
    /// 変更があると、作業ツリーを読んだ時点で hunk の行番号と内容が食い違う。
    Index,
}
