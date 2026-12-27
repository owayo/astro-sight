use serde::{Deserialize, Serialize};

use super::result_summary::{ResultLimitKind, ResultSummary, RollupRecord};
use super::skip::SkippedFiles;
use super::truncation::TruncationInfo;

/// 参照の種類（定義・利用・解析不能な宣言候補）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefKind {
    #[serde(rename = "def")]
    Definition,
    #[serde(rename = "ref")]
    Reference,
    #[serde(rename = "unknown")]
    Unknown,
}

impl RefKind {
    pub(crate) fn rollup_name(self) -> &'static str {
        match self {
            Self::Definition => "def",
            Self::Reference => "ref",
            Self::Unknown => "unknown",
        }
    }
}

/// 参照の確信度レベル。
///
/// - `ExactOwner`: receiver の型が明示されている (`Foo::bar()`, `[Foo::class, "bar"]` 等)。
///   高確信度で当該 owner の method 呼び出しと判定できる。
/// - `InferredOwner`: PHPDoc `@var Foo $x` や `Foo $x` パラメータ型注釈、`new Foo()` の
///   戻り値型など、AST から型を推論可能なケース。中確信度。
/// - `BareNameOnly`: `->bar()` のように receiver の型が分からない呼び出し。
///   `new`/`update`/`save` などの汎用名では impact から除外して `low_confidence_callers`
///   に分離する。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefConfidence {
    #[serde(rename = "exact")]
    ExactOwner,
    #[serde(rename = "inferred")]
    InferredOwner,
    #[serde(rename = "bare")]
    BareNameOnly,
}

/// ファイル内にあるシンボルへの単一参照。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolReference {
    pub path: String,
    #[serde(rename = "ln")]
    pub line: usize,
    #[serde(rename = "col")]
    pub column: usize,
    #[serde(rename = "ctx", skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<RefKind>,
    /// receiver-aware 解析の確信度。互換のため未指定なら出力にも含めない。
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub confidence: Option<RefConfidence>,
}

impl RollupRecord for SymbolReference {
    fn rollup_path(&self) -> &str {
        &self.path
    }

    fn rollup_kind(&self) -> Option<&'static str> {
        // `RefKind` の serde 表現 (`def` / `ref`) と揃える。rollup のキーが出力中の
        // `kind` と一致していないと、利用者が省略分と本体を突き合わせられない。
        self.kind.map(RefKind::rollup_name)
    }
}

/// refs のレスポンスエンベロープ。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefsResult {
    pub symbol: String,
    #[serde(rename = "refs")]
    pub references: Vec<SymbolReference>,
    /// Generated files omitted from the directory scan. Missing means zero.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub skipped: Option<SkippedFiles>,
    /// 検索範囲にあったが、対応言語でないため参照を数えられなかったソースの申告
    /// (`reason: unanalyzable_source`、拡張子単位)。空なら出力に含めない。
    ///
    /// `refs --names` では `skipped` と同じく先頭の結果にだけ付ける。名前ごとに繰り返すと
    /// 呼び出し全体の出力予算を申告だけで使い切るため。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub truncations: Vec<TruncationInfo>,
    /// 出力件数の上限で省略が起きたときだけ付く申告。省略が無ければ出力にも現れないため、
    /// 上限に当たらない通常の問い合わせでは従来とバイト単位で同一の出力になる。
    #[serde(
        rename = "result_summary",
        skip_serializing_if = "Option::is_none",
        default
    )]
    pub result_summary: Option<ResultSummary>,
    /// 走査対象に選んだが、読み込み・parse に失敗して参照を数えられなかったファイル数。
    ///
    /// 失敗時は参照の省略がなくても `complete_input: false` と共に申告する。
    /// `refs --names` の出力では他の走査情報と同じく先頭の結果だけに付ける。
    #[serde(flatten, with = "failed_input")]
    pub failed_files: usize,
}

// 失敗件数から完全性を導出し、件数と矛盾するフラグをモデルに持たせない。
mod failed_input {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Report {
        #[serde(default)]
        failed_files: usize,
        #[serde(skip_deserializing)]
        complete_input: bool,
    }

    pub fn serialize<S: Serializer>(count: &usize, serializer: S) -> Result<S::Ok, S::Error> {
        (*count > 0)
            .then_some(Report {
                failed_files: *count,
                complete_input: false,
            })
            .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<usize, D::Error> {
        Ok(Report::deserialize(deserializer)?.failed_files)
    }
}

impl RefsResult {
    /// `references` が検索範囲の入力すべてを数えているか。
    ///
    /// 生成物として走査から外したファイル (`skipped`)、読み込み・parse に失敗したファイル、
    /// 対応言語でないソース (`truncations`) があれば false。`ResultSummary::complete_input`
    /// の値になる。`truncations` が拾うのはソースだと確実に言える拡張子だけなので、未知の
    /// 拡張子のファイルまで含めた網羅性は保証しない。
    pub fn input_is_complete(&self) -> bool {
        self.skipped.is_none() && self.failed_files == 0 && self.truncations.is_empty()
    }

    /// 申告 (`skipped` / `truncations`) の代表パスのリストのうち、最も長いものの件数。
    /// 申告に代表パスが無ければ 0。
    pub fn declaration_sample_len(&self) -> usize {
        let skipped = self.skipped.as_ref().map_or(0, |s| s.paths.len());
        self.truncations
            .iter()
            .map(TruncationInfo::example_count)
            .fold(skipped, usize::max)
    }

    /// 申告の代表パスをリストごとに先頭 `cap` 件までに絞った `(skipped, truncations)`。
    /// 実際に縮めたリストには `limited_by` を記録する。
    ///
    /// 件数 (`skipped.generated` / `detail.count`) は保つので、`input_is_complete` も
    /// 変わらない。`cap` が [`Self::declaration_sample_len`] 以上なら元のままの写しになる。
    pub fn declarations_with_sample_cap(
        &self,
        cap: usize,
        limited_by: ResultLimitKind,
    ) -> (Option<SkippedFiles>, Vec<TruncationInfo>) {
        (
            self.skipped
                .as_ref()
                .map(|s| s.with_path_cap(cap, limited_by)),
            self.truncations
                .iter()
                .map(|t| t.with_example_cap(cap, limited_by))
                .collect(),
        )
    }
}
