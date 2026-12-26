use super::location::Range;
use serde::{Deserialize, Serialize, Serializer};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SymbolKind {
    Function,
    Method,
    Class,
    Struct,
    Enum,
    Union,
    Interface,
    Trait,
    Variable,
    Constant,
    Macro,
    Module,
    Import,
    Type,
    Field,
    Parameter,
}

pub(crate) fn symbol_kind_str(kind: SymbolKind) -> &'static str {
    match kind {
        SymbolKind::Function => "function",
        SymbolKind::Method => "method",
        SymbolKind::Class => "class",
        SymbolKind::Struct => "struct",
        SymbolKind::Enum => "enum",
        SymbolKind::Union => "union",
        SymbolKind::Interface => "interface",
        SymbolKind::Trait => "trait",
        SymbolKind::Variable => "variable",
        SymbolKind::Constant => "constant",
        SymbolKind::Macro => "macro",
        SymbolKind::Module => "module",
        SymbolKind::Import => "import",
        SymbolKind::Type => "type",
        SymbolKind::Field => "field",
        SymbolKind::Parameter => "parameter",
    }
}

/// ソースコードから抽出したシンボル定義。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    pub range: Range,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub complexity: Option<usize>,
    /// 直接の enclosing container (class/struct/trait/interface/enum/type) 名。
    /// Rust の `impl Default for A { fn default() {} }` の `default` には `A` を付与し、
    /// 同一ファイル内の同名メソッドを見分けられるようにする。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub children: Vec<Symbol>,
    /// 名前ノードの位置。`range` (宣言全体) を複数シンボルが共有する場合にだけ設定する
    /// (JS/TS の分割代入 `const { a, b } = obj` は `a` / `b` が同じ declarator を range に持つ)。
    /// range から名前を引き直せない下流 (export 判定・束縛ごとの signature・宣言行) が使う
    /// 内部情報なので出力には含めない。
    #[serde(skip)]
    pub name_range: Option<Range>,
    /// 名前ノードの位置。クエリで名前を捕捉した宣言すべてに入る。注釈・属性を宣言の
    /// ノードに含む文法では `range` の先頭が注釈の行になるので、行はここから取る。
    /// `name_range` と違い、どの宣言かを見分ける用途 (`identity_range`) には使わない。
    #[serde(skip)]
    pub name_span: Option<Range>,
}

/// トークン最適化出力用の compact シンボル。
#[derive(Debug, Clone, Serialize)]
pub struct CompactSymbol {
    pub name: String,
    #[serde(serialize_with = "serialize_compact_kind")]
    pub kind: SymbolKind,
    #[serde(rename = "ln")]
    pub line: usize,
    /// 循環的複雑度（関数/メソッドのみ）
    #[serde(rename = "cx", skip_serializing_if = "Option::is_none")]
    pub complexity: Option<usize>,
    /// enclosing container 名 (例: `impl Default for A` の中の method なら "A")。
    /// 同名メソッドの見分けを付けやすくするため compact 出力でも残す。
    #[serde(rename = "cn", skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub children: Vec<CompactSymbol>,
}

fn serialize_compact_kind<S: Serializer>(kind: &SymbolKind, s: S) -> Result<S::Ok, S::Error> {
    let short = match kind {
        SymbolKind::Function => "fn",
        SymbolKind::Method => "method",
        SymbolKind::Class => "class",
        SymbolKind::Struct => "struct",
        SymbolKind::Enum => "enum",
        SymbolKind::Union => "union",
        SymbolKind::Interface => "iface",
        SymbolKind::Trait => "trait",
        SymbolKind::Variable => "var",
        SymbolKind::Constant => "const",
        SymbolKind::Macro => "macro",
        SymbolKind::Module => "mod",
        SymbolKind::Import => "import",
        SymbolKind::Type => "type",
        SymbolKind::Field => "field",
        SymbolKind::Parameter => "param",
    };
    s.serialize_str(short)
}

impl Symbol {
    /// このシンボルを一意に指す位置。宣言を共有するシンボルは名前ノード、それ以外は宣言。
    /// export 判定のように「どの名前か」を区別する必要がある判定に渡す。
    pub fn identity_range(&self) -> &Range {
        self.name_range.as_ref().unwrap_or(&self.range)
    }

    /// 名前が現れる行 (0-indexed)。複数行の分割代入でも各名前の行を返す。
    /// 注釈・属性の付いた宣言でも、注釈の行ではなく名前の行を返す (`refs` の定義の行と同じ)。
    pub fn name_line(&self) -> usize {
        self.name_range
            .as_ref()
            .or(self.name_span.as_ref())
            .map_or(self.range.start.line, |range| range.start.line)
    }

    pub fn to_compact(&self, include_doc: bool) -> CompactSymbol {
        CompactSymbol {
            name: self.name.clone(),
            kind: self.kind,
            line: self.name_line(),
            complexity: self.complexity,
            container: self.container.clone(),
            doc: if include_doc { self.doc.clone() } else { None },
            children: self
                .children
                .iter()
                .map(|c| c.to_compact(include_doc))
                .collect(),
        }
    }
}

/// シンボルへの参照。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reference {
    pub name: String,
    pub range: Range,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}
