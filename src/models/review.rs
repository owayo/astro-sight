use serde::Serialize;

use super::cochange::CoChangeDiagnostics;
use super::impact::ContextResult;
use super::skip::SkipInfo;

/// review コマンドの統合レスポンス。
///
/// `test_only_symbols` は production 側コードから参照されず、
/// test/spec 配下からのみ参照される公開シンボル。dead 同等扱いにすると
/// 「テスト経由で実利用されている API」を誤って除去候補に出してしまうため、
/// 別バケットに分離してレビュアー判断に委ねる。
#[derive(Debug, Clone, Default, Serialize)]
pub struct ReviewResult {
    pub impact: ContextResult,
    pub missing_cochanges: Vec<MissingCochange>,
    /// cochange 解析の内訳。`missing_cochanges` が空のとき「変更漏れが無い」のか
    /// 「起点の証拠を作れなかった / 閾値で落ちた」のかを区別するために付ける。
    /// 解析自体を行わなかった場合は省略される。
    #[serde(skip_serializing_if = "CoChangeDiagnostics::is_empty", default)]
    pub cochange_diagnostics: CoChangeDiagnostics,
    pub api_changes: ApiChanges,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub rename_candidates: Vec<super::rename_candidate::RenameCandidate>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub rename_candidate_diagnostics: Vec<super::rename_candidate::RenameCandidateDiagnostic>,
    pub dead_symbols: Vec<DeadSymbol>,
    /// マニフェストまたは理由付きの明示宣言で確認したホストの入口。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub external_entry_symbols: Vec<DeadSymbol>,
    /// ホストとのソース対応などを証明できず、dead と断定しなかった候補。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub unverified_symbols: Vec<DeadSymbol>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub test_only_symbols: Vec<DeadSymbol>,
    /// git 管理外 dir で `--git` が要求され diff を取得できず skip した場合の理由。
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub skipped: Option<SkipInfo>,
    /// 解析対象から意図的に外したもの (未追跡の巨大ファイル等)。
    /// `impact.truncations` には入れず review 直下に集約する (二重報告を避ける)。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub truncations: Vec<crate::models::truncation::TruncationInfo>,
}

/// 共変更履歴に関連し、今回の diff に含まれないファイル。変更義務は未判定。
///
/// `confidence` は raw ratio (`co_changes / denominator`) なので、1/1 と 5/5 が
/// どちらも 1.0 になる。標本の大きさが出力から読めないと「100% 共変更」という
/// 表示だけが独り歩きしてトリアージが空振りするため、分子・分母も併記する
/// (review 経路では `REVIEW_COCHANGE_MIN_SAMPLES` で分子の下限を課しているが、
/// それでも 3/3 と 20/20 では判断が変わる)。
#[derive(Debug, Clone, Serialize)]
pub struct MissingCochange {
    pub file: String,
    pub expected_with: String,
    pub confidence: f64,
    /// 両方のファイルが変更されたコミット数 (`confidence` の分子)。
    pub co_changes: usize,
    /// 実際に集計対象となったコミット数 (`confidence` の分母)。
    /// 算出できなかった場合は省略する。
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub denominator: Option<usize>,
    /// この証拠がどう作られたか。review は Blame / History の双方を明示する。
    ///
    /// 変更行 blame は「その変更が触った行を誰が最後に書いたか」なので相関が今回の変更に
    /// 紐づくが、history fallback は「ファイル全体の直近コミット」なので今回の変更内容とは
    /// 無関係な共変更まで含む。同じ `c` / `n` / `d` でも証拠の強さが違うため区別できるようにする。
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub evidence: Option<crate::models::cochange::CoChangeEvidence>,
    /// 既存のキー名は変更義務・未対応状態を意味しない。
    pub interpretation: crate::models::cochange::CoChangeInterpretation,
    /// 選択に使った順位の根拠。頻度比や未更新の確率として使わない。
    #[serde(skip_serializing_if = "crate::models::cochange::is_absent_or_non_finite_ranking")]
    pub ranking_score: Option<f64>,
}

/// 公開シンボルの変更サマリ。
///
/// `moved` は同一コミット内で「ある file から消えたシンボル」と「別 file に追加された
/// 同名・同種別・同シグネチャのシンボル」が一致した場合に 1 件にまとめる。module →
/// package 化リファクタや git rename 未検出時の add/rm ペアを informational として
/// 提示し、`removed`/`added` の誤検出ノイズを抑える。
///
/// `property_to_field` は Python の `@property def x(self) -> T` を `@dataclass` の
/// インスタンスフィールド `x: T` に置き換えたケース。`obj.x` 属性アクセスとしての
/// 公開面は維持されているため、破壊的削除ではなく informational として提示する。
///
/// `removed_dead` は「削除後 HEAD ツリーで他ファイル参照 0 件」の dead-code 整理。
/// `removed` (破壊的 API 削除) と区別して informational として提示することで、
/// レビュー側で「破壊的削除」と「dead-code 掃除」を即座に区別できる。
/// repo 内到達性 0 を保証するが、外部パッケージ利用者ゼロまでは保証しない
/// (Issue 2026-05-28-meet-virtual-you-gemini-multi-select 対応)。
#[derive(Debug, Clone, Default, Serialize)]
pub struct ApiChanges {
    /// 契約の変更に追随していない実装と、判断を保留した理由。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub implementations: Vec<ImplementationCheck>,
    /// 新規公開名の参照状況。added の絞り込み・分類には使わない。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub added_reference_summary: Vec<crate::models::added_reference_summary::AddedReferenceSummary>,
    /// 同じファイルの型変更から導いた公開宣言の影響。review の通常の影響一覧へ合流する。
    #[serde(skip)]
    #[doc(hidden)]
    pub type_dependency_symbols:
        std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    /// 変更行でも呼び出し契約への追随を証明できなかった参照。hook の解決済み判定より優先する。
    #[serde(skip)]
    #[doc(hidden)]
    pub unresolved_modified_callers: Vec<UnresolvedApiCall>,
    pub added: Vec<ApiSymbol>,
    pub removed: Vec<ApiSymbol>,
    /// 解析エラー内に同名の宣言ヘッダが残り、削除と断定できない候補。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub uncertain_removals: Vec<UncertainApiRemoval>,
    /// review のトップレベルへ合流する解析範囲の申告。
    #[serde(skip)]
    #[doc(hidden)]
    pub parse_truncations: Vec<crate::models::truncation::TruncationInfo>,
    pub modified: Vec<ApiSymbolChange>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub moved: Vec<MovedSymbol>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub property_to_field: Vec<PropertyToFieldChange>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub removed_dead: Vec<ApiSymbol>,
    /// 削除は確定しているが、型要求のある参照の receiver を確定できない候補。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub removed_unresolved: Vec<UnresolvedApiRemoval>,
    /// シグネチャ変更だが、全 cross-file 参照が同一 diff 内の変更 hunk で追随済みの api.mod。
    /// 呼び出し側が同一コミットで更新済みのため破壊的でなく、stop hook をブロックしない
    /// informational 扱い (Issue 2026-05-29-swift-sidecar-api-mod パターンA)。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub modified_closed_in_diff: Vec<ApiSymbolChange>,
    /// `pub const` / 非 mut `pub static` / `export const` の shape (名前・型・visibility・
    /// binding kind) や静的 container の構造は不変で、initializer (値) のみ変更されたケース。
    /// `as const` 等では派生リテラル型が変わり得るため、コンパイル互換性の保証ではない。
    /// 値変更ポリシーとして `modified` (api.mod) と分け、既定では informational とし、
    /// stop hook をブロックしない。`--strict-public-const-values` 指定時は確認を求めるため
    /// blocking に昇格する (Issue 2026-06-02-balance-const-value-changes 対応)。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub const_value_changes: Vec<ApiSymbolChange>,
    /// 静的 container の構造と値が同一。hook の impact 判定だけに使う内部証拠。
    #[serde(skip)]
    #[doc(hidden)]
    pub unchanged_static_consts: Vec<ApiSymbol>,
    /// 宣言子の型注釈だけの変更。型検査による互換性確認は行っていない。
    /// 既定は情報提供、`--strict-public-type-annotations` は確認を求めてブロックする。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub type_annotation_changes: Vec<TypeAnnotationChange>,
    /// 型注釈の整形だけの変更。hook の因果参照だけを情報提供へ移す内部証拠。
    #[serde(skip)]
    #[doc(hidden)]
    pub unchanged_type_annotations: Vec<ApiSymbol>,
    /// 任意の呼び出しへ渡した callback の本体だけの変更。戻り値の公開形状や
    /// 実行時互換性は未検証なので、互換変更とは分けて必ず報告する。
    /// `--strict-public-const-values` 指定時は hook をブロックする。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub callback_body_changes: Vec<CallbackBodyChange>,
    /// シグネチャ文字列は変わったが公開契約 (呼び出し側の互換性) が維持される互換 api.mod。
    /// React component の HOC ラップ (`memo` / `forwardRef`) や、未参照プロパティのみ削除した
    /// exported object 等。非 blocking の informational 扱い
    /// (Issue 2026-06-02-react-memo / 2026-06-02-provider-avatar 対応)。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub compatible_modified: Vec<CompatibleApiModification>,
    /// union 要素の増減、その入出力位置と利用の証拠。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub type_change_evidence: Vec<TypeChangeEvidence>,
    /// 無条件の明示 import によって公開名が残る Python の定義元変更。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub import_rebindings: Vec<super::python_import_rebinding::PythonImportRebinding>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TypeChangeEvidence {
    pub file: String,
    pub name: String,
    pub kind: String,
    pub changes: Vec<NullableTypeChange>,
    pub usage: TypeChangeUsage,
    pub scope: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NullableTypeChange {
    pub position: TypeChangePosition,
    /// 0-based の引数位置。戻り値では省略する。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameter: Option<usize>,
    pub property_path: Vec<String>,
    pub direction: TypeChangeDirection,
    pub member: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TypeChangePosition {
    Input,
    Return,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TypeChangeDirection {
    Widening,
    Narrowing,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TypeChangeUsage {
    DirectCallsProven,
    Unproven,
}

#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct UnresolvedApiCall {
    pub file: String,
    pub name: String,
    pub reference: crate::models::reference::SymbolReference,
}

/// 新側の宣言候補の位置 (0-based) と、比較できなかった旧シグネチャ。
#[derive(Debug, Clone, Serialize)]
pub struct UncertainApiRemoval {
    pub name: String,
    pub kind: String,
    pub file: String,
    pub line: usize,
    pub old_signature: String,
    pub reason: crate::models::truncation::TruncationReason,
}

/// 実行時の前提を伴う低確信度の分類。残存参照ゼロの証明ではない。
#[derive(Debug, Clone, Serialize)]
pub struct UnresolvedApiRemoval {
    #[serde(flatten)]
    pub symbol: ApiSymbol,
    pub reason: UnresolvedRemovalReason,
    pub confidence: UnresolvedRemovalConfidence,
    pub references: Vec<UnresolvedMemberReference>,
    pub field_owners: Vec<UnresolvedFieldOwner>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnresolvedRemovalReason {
    UnresolvedReceiverTypeDemand,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnresolvedRemovalConfidence {
    Low,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberTypeDemand {
    UnaryNumeric,
    NumericArithmetic,
    NumericOrdering,
    Int,
    Float,
    Abs,
    Round,
    Range,
    Len,
    SumElement,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnresolvedMemberReference {
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub demand: MemberTypeDemand,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnresolvedFieldOwner {
    pub file: String,
    pub class: String,
    pub line: usize,
    pub column: usize,
}

/// 公開シンボル情報。
#[derive(Debug, Clone, Serialize)]
pub struct ApiSymbol {
    pub name: String,
    /// Rust の項目が inline module の中にあれば、ファイルの中のその経路 (`a::b`)。同じファイルの
    /// 別々の inline module にある同じ名前の項目を区別する (Issue #282)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_module: Option<String>,
    pub kind: String,
    pub file: String,
    /// 同一ファイル内の実利用参照数 (定義行 / import・re-export 行を除く)。
    ///
    /// `api.add` の抽出条件は「同一ファイル内の**呼び出し**参照が無い」+「同一 diff 内の
    /// 他ファイルからの実利用参照が無い」の合成で、TS の型注釈のように呼び出しではない
    /// 参照は条件に現れない。そのため出力だけでは「同一ファイル内に参照があるのか」
    /// 「完全に未参照なのか」を区別できず、トリアージ側が `refs` を再実行していた
    /// (Issue 2026-08-04-review-add-scope-naming)。
    ///
    /// `added` 経路でのみ算出する。他バケット (`removed` / `removed_dead`) は 0 のままで、
    /// 0 は JSON 出力から省略される (compact 規約)。
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub refs_internal: usize,
    /// Rust の項目の有る設定の旧新の条件 (Issue #291)。`removed`・`removed_dead` では、旧版で有った
    /// 設定の一部から消えた (`#[cfg]` を足した・狭めた) 項目、`added` では、無かった設定に増えた
    /// (`#[cfg]` を外した・広げた) 項目に添える。宣言ごとと同じでない項目の削除・追加には付かない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cfg_availability: Option<CfgAvailability>,
    /// 消した (改名した) Python の関数を、文字列で名前を引く式が指しうるので `removed` に残したときの、
    /// その位置 (Issue #826)。識別子の参照が残って `removed` に入った関数には付かない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_lookups: Option<NameLookups>,
    /// 消した・移した名前を、差分の後も元の場所から取り込んでいる行。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_imports: Option<StaleImports>,
}

/// 差分の前だけ取り込めた import。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StaleImports {
    /// 見つけた行の数。
    pub observed: usize,
    /// 見つけた行のうち、`sites` に載せなかった数。
    pub omitted: usize,
    /// パスと行の順に並べた、先頭の数件。
    pub sites: Vec<StaleImportSite>,
}

/// 直し忘れた import の位置。line は refs と同じ 0 始まり。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StaleImportSite {
    pub file: String,
    pub line: usize,
}

/// 文字列で名前を引く式 (`getattr(x, name)`・`globals()["total"]`・`mock.patch("api.total")` など) の
/// うち、消した関数を指しうるもの。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NameLookups {
    /// 見つけた位置の数。
    pub observed: usize,
    /// 対象のファイルを全て調べたか。偽なら `observed` のほかにもありうる。
    pub complete: bool,
    /// 見つけた位置のうち、`sites` に載せなかった数。
    pub omitted: usize,
    /// 先頭の数件。`literal` を先に、それぞれパスと行の順に並べる。
    pub sites: Vec<NameLookupSite>,
}

/// 名前で引く式の位置。line は refs と同じ 0 始まり。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NameLookupSite {
    pub file: String,
    pub line: usize,
    pub kind: NameLookupKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NameLookupKind {
    /// 文字列リテラルが、その関数の名前を指す。
    Literal,
    /// 名前が実行時に決まる。
    Dynamic,
}

/// Rust の項目の有る条件の旧新 (Issue #291)。宣言 (同じ場所の `#[cfg]` の分岐) ごとに、有る条件の
/// 属性 (`cfg(..)` と、`cfg` だけに絞った `cfg_attr(..)`。同じファイルの囲む項目とファイルの先頭の
/// ものも含む) の表示を並べる。無条件の宣言は空の並び。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CfgAvailability {
    pub old: Vec<Vec<String>>,
    pub new: Vec<Vec<String>>,
}

/// `serde(skip_serializing_if)` 用: 参照数 0 は出力から省略する (compact 規約)。
pub(crate) fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

/// `serde(skip_serializing_if)` 用: false のフラグは出力から省略する (compact 規約)。
pub(crate) fn is_false(value: &bool) -> bool {
    !*value
}

/// シグネチャが変更された公開シンボル。
#[derive(Debug, Clone, Serialize)]
pub struct ApiSymbolChange {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_evidence: Option<crate::models::change_evidence::ChangeEvidence>,
    /// 参照の観測と外部入口の登録の証拠。既存の分類・blocking から独立している。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_evidence: Option<crate::models::reference_evidence::ReferenceEvidence>,
    pub name: String,
    /// Rust の項目が inline module の中にあれば、ファイルの中のその経路 (`a::b`)。同じファイルの
    /// 別々の inline module にある同じ名前の項目を区別する (Issue #282)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_module: Option<String>,
    pub kind: String,
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_signature: Option<String>,
    /// リポジトリ内に解決できた呼び出し参照が 1 件も無い (定義・import/use 行を除く)。
    ///
    /// `api.mod` は「未更新の呼び出し側があるかもしれない」という警告だが、呼び出し参照が
    /// 0 件のシンボルでは更新すべき呼び出し側が存在せず、出力だけではその区別がつかない
    /// (Issue 2026-08-05-api-mod-callers-updated-indirectly のパターン B)。
    ///
    /// **カテゴリ分離も blocking 解除もしない**: 参照 0 件は「未使用」ではなく
    /// 「astro-sight が解決できる内部参照が 0 件」でしかなく、外部リポジトリからの利用・
    /// 動的呼び出し・フレームワーク経由・文字列参照と区別できない。公開ライブラリでは
    /// むしろ最重要の破壊的変更になる。トリアージが「呼び出し側を探す」段階を飛ばせる
    /// ようフラグだけ添える (`ApiSymbol::refs_internal` と同じ方針)。
    ///
    /// `modified` 経路でのみ算出する。他バケットは false のままで JSON からは省略される。
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_resolved_internal_callers: bool,
    /// 言語固有の型契約変更として種別が確定した場合の内訳 (Issue
    /// 2026-08-18-python-typeddict-contract-change-classification)。
    ///
    /// **severity は一切変えない**。`api.mod` は「シグネチャが変わった」までしか言えず、
    /// トリアージは「引数が増えたのか / 型が狭まったのか / キーが必須化したのか」を毎回
    /// ソースまで見に行っていた。種別と「壊れる側」を添えて調査経路だけを短くする
    /// (`no_resolved_internal_callers` と同じ方針)。
    ///
    /// 分類できた変更は降格経路 (`compatible_modified` / `modified_closed_in_diff`) に
    /// 載せず、必ず blocking な `modified` に残す。リポジトリ内の参照が同一 diff で
    /// 更新済みでも、外部リポジトリ / 動的生成された dict は静的に追えないため。
    ///
    /// 分類できない変更は `None` のまま従来どおり素の `api.mod` になる (網羅性は前提にしない)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_change: Option<ApiContractChange>,
    /// 互換・追随の証明を完了できなかった理由。分類・blocking は変えない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unverified: Option<ApiModificationUnverified>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImplementationCheck {
    pub file: String,
    pub owner: String,
    pub member: String,
    pub path: String,
    pub implementor: String,
    pub line: usize,
    pub reason: ImplementationReason,
    #[serde(skip)]
    pub(crate) added: bool,
    #[serde(skip)]
    pub(crate) kind: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImplementationReason {
    Missing,
    StaleSignature,
    ExternalBase,
    AmbiguousType,
    IncompleteBody,
}

impl ApiSymbolChange {
    /// 判定する前の変更 1 件。inline module の経路・根拠 (`change_evidence`・`reference_evidence`)・
    /// 呼び出し参照の有無・契約の種別・未証明の理由は、判定と記録の段階で埋める。旧新の
    /// signature は、宣言を組にできなかった変更では無く、値を転送する変更では新しい側が無い。
    pub fn new(
        name: String,
        kind: String,
        file: String,
        old_signature: Option<String>,
        new_signature: Option<String>,
    ) -> Self {
        Self {
            change_evidence: None,
            reference_evidence: None,
            name,
            inline_module: None,
            kind,
            file,
            old_signature,
            new_signature,
            no_resolved_internal_callers: false,
            contract_change: None,
            unverified: None,
        }
    }
}

/// 証明できなかったことを示し、型の不適合を断定するものではない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiModificationUnverified {
    pub reason: ApiModificationUnverifiedReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_unproven: Option<ApiUnprovenSite>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiModificationUnverifiedReason {
    PythonImportRebindingUnverified,
    UnsupportedTypeChange,
    TypeMemberProofFailed,
    LiteralUnionProofFailed,
    CompatibilityUnverified,
    /// 元のファイルの `pub use` で再公開した名前の解決先の宣言を、確かめられなかった (Issue #281)。
    ReexportTargetUnresolved,
    /// Rust の同じファイルの同じ場所 (inline module の経路・名前・種類) に同じ名前の宣言が複数
    /// あり (`#[cfg]` の分岐など)、旧新のどの宣言どうしを比べればよいか決められなかった (Issue #282)。
    RustDeclarationPairingAmbiguous,
    /// Rust の公開シンボルの契約が名指す名前 (`use … as` の別名・非公開の型別名など) の指す先が
    /// 変わった。契約の字面が同じでも、利用者から見た型が変わり得る (Issue #283)。
    RustSignatureDependencyChanged,
    /// Rust の公開シンボルの契約が名指す名前の指す先を解けず、同じと確かめられなかった (Issue #283)。
    RustSignatureDependencyUnresolved,
    /// Rust の項目の有る条件 (`#[cfg]`) を読めないか、原子が多すぎて、旧新で有る設定が同じと
    /// 確かめられなかった (Issue #291)。
    RustCfgAvailabilityUnverified,
}

/// 変更後ソースの位置。line は refs と同じ 0 始まり。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiUnprovenSite {
    pub file: String,
    pub line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
}

/// 型契約変更の内訳。`kind` (何が変わったか) と `breaks` (どちら側が壊れるか) を組で持つ。
///
/// `kind` 単体にせず `breaks` を独立フィールドにしているのは、consumer 側に
/// 「種別 → 壊れる側」の対応表を持たせないため。将来 variant が増えても、古い consumer が
/// `breaks` だけを読んで方向を判断できる。逆に 2 つを `ApiSymbolChange` 直下へ並べると
/// 「片方だけ存在する」不正状態が表現できてしまうため、Option の構造体 1 つにまとめる。
///
/// `severity` は持たせない。severity の正本はバケット (`modified` = blocking) であり、
/// フィールドと二重管理にしない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ApiContractChange {
    pub kind: ApiContractChangeKind,
    pub breaks: ApiContractSide,
}

/// 型契約変更の種別。将来 TypeScript の類似分類 (optional property の必須化等) も
/// 同じ enum に variant を足して載せられるよう、言語名を接頭辞に含めない命名にはしない
/// (`typed_dict_` のように構造名で始める)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiContractChangeKind {
    /// `class X(TypedDict, total=False)` → `class X(TypedDict)`。
    /// 省略可だったキーが必須化する。
    TypedDictTotalFalseRemoved,
    /// `class X(TypedDict)` → `class X(TypedDict, total=False)`。
    /// 必須だったキーが省略可になる。
    TypedDictTotalFalseAdded,
    /// `y: NotRequired[str]` → `y: str` (クラスの実効 total が `True`)。
    /// そのキー 1 件だけが必須化する。`kind` は `field`、`name` は `Class.field`。
    TypedDictFieldBecameRequired,
    /// `y: str` → `y: NotRequired[str]`。そのキー 1 件だけが省略可になる。
    TypedDictFieldBecameNotRequired,
    /// `Literal["a", "b"]` → `Literal["a"]`。受理する値集合が狭まる。
    LiteralValuesNarrowed,
    /// `Literal["a"]` → `Literal["a", "b"]`。受理する値集合が広がる。
    LiteralValuesWidened,
}

/// 契約変更で壊れる側。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiContractSide {
    /// 値を作る側 (dict literal を組み立てる呼び出し側)。キーの必須化で壊れる。
    Producer,
    /// 値を読む側。キーが省略可になる / 値集合が広がることで壊れる。
    Consumer,
}

/// 互換性ありと判定された api.mod。シグネチャ文字列は変わったが公開契約 (呼び出し側の
/// 互換性) は維持されるため、非 blocking の informational 扱いとする。`reason` で互換と
/// 判定した根拠を示す。
#[derive(Debug, Clone, Serialize)]
pub struct CompatibleApiModification {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_evidence: Option<crate::models::change_evidence::ChangeEvidence>,
    pub name: String,
    /// Rust の項目が inline module の中にあれば、ファイルの中のその経路 (`a::b`)。同じファイルの
    /// 別々の inline module にある同じ名前の項目を区別する (Issue #282)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_module: Option<String>,
    pub kind: String,
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_signature: Option<String>,
    /// 互換と判定した根拠 ("react_component_wrapper" / "unused_object_members")。
    pub reason: String,
}

/// Callback の本体以外は不変だが、公開値の互換性までは証明していない変更。
#[derive(Debug, Clone, Serialize)]
pub struct CallbackBodyChange {
    #[serde(flatten)]
    pub change: ApiSymbolChange,
    pub reason: CallbackBodyChangeReason,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CallbackBodyChangeReason {
    CallbackBodyChange,
}

/// 実行時の初期化式は不変だが、型の互換性は型検査で確認する必要がある変更。
#[derive(Debug, Clone, Serialize)]
pub struct TypeAnnotationChange {
    #[serde(flatten)]
    pub change: ApiSymbolChange,
    pub reason: TypeAnnotationChangeReason,
    pub compatibility: TypeAnnotationCompatibility,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TypeAnnotationChangeReason {
    TypeAnnotationOnly,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TypeAnnotationCompatibility {
    Unverified,
}

/// 参照カウント 0 の公開シンボル。
#[derive(Debug, Clone, Serialize)]
pub struct DeadSymbol {
    /// 走査範囲で見つけた参照と、明示的な外部入口の登録を分けて示す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_evidence: Option<crate::models::reference_evidence::ReferenceEvidence>,
    pub name: String,
    pub kind: String,
    pub file: String,
    /// 宣言行 (0-indexed)。`file` だけでは利用者が結局シンボルを探し直す必要があり、
    /// 「識別子検索を AST に置き換える」という本ツールの目的と噛み合わないため付ける。
    /// 宣言行を解決できなかった場合のみ省略される。
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub line: Option<usize>,
}

/// 別ファイルへ移動された公開シンボル。
///
/// 同一コミット内で `from` ファイルから消えたシンボルと、`to` ファイルに追加された
/// 同名・同種別・同シグネチャのシンボルが対応するときに生成される。
#[derive(Debug, Clone, Serialize)]
pub struct MovedSymbol {
    pub name: String,
    pub kind: String,
    pub from: String,
    pub to: String,
    /// Rust の項目が移動元で inline module の中にあれば、ファイルの中のその経路。同じファイルの
    /// inline module の間の移動を区別する (Issue #282)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_inline_module: Option<String>,
    /// Rust の項目が移動先で inline module の中にあれば、ファイルの中のその経路。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_inline_module: Option<String>,
}

/// Python の `@property` メソッドを dataclass フィールドへ置き換えた変更。
///
/// `Container.member` という qualname 形式で表現され、旧 tree でメソッド定義として
/// 検出されていたシンボルが、新 tree の同名クラス内で `member: type` のフィールド宣言
/// として残っているケースを表す。`obj.member` 属性アクセスとしての公開面は維持される
/// ため、破壊的削除ではなく informational として提示する。
#[derive(Debug, Clone, Serialize)]
pub struct PropertyToFieldChange {
    pub name: String,
    pub file: String,
}
