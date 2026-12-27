use crate::error::AstroError;
use camino::Utf8Path;
use tree_sitter::Language;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LangId {
    Rust,
    C,
    Cpp,
    Python,
    Javascript,
    Typescript,
    Tsx,
    Go,
    Php,
    Java,
    Kotlin,
    Swift,
    #[serde(rename = "csharp")]
    CSharp,
    Bash,
    Ruby,
    Zig,
    Xojo,
}

impl std::fmt::Display for LangId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 表示名は DetectedLang 側に一本化し二重管理を避ける
        write!(f, "{}", self.detected().display_name())
    }
}

// tree-sitter-kotlin 0.3.5 uses old tree-sitter API; bridge via extern C function
// `safe fn` は Rust 2024 構文だが tree-sitter-rust がパースできないため、
// 旧来の unsafe extern + ラッパー関数で対応
mod ffi_kotlin {
    #[link(name = "parser", kind = "static")]
    unsafe extern "C" {
        pub unsafe fn tree_sitter_kotlin() -> *const std::ffi::c_void;
    }
}

fn tree_sitter_kotlin() -> *const std::ffi::c_void {
    unsafe { ffi_kotlin::tree_sitter_kotlin() }
}

/// env のオプションと環境変数の代入を読み飛ばし、実行するコマンドだけを返す。
fn env_command(arguments: &str) -> Option<&str> {
    // -S では、引用符で囲んだ値に含まれる空白は区切りにならない。
    let mut quote = None;
    let separator = |c: char| {
        if quote == Some(c) {
            quote = None;
        } else if quote.is_none() && matches!(c, '\'' | '"') {
            quote = Some(c);
        }
        quote.is_none() && c.is_ascii_whitespace()
    };
    let mut words = arguments.split(separator).filter(|word| !word.is_empty());
    let mut options = true;
    while let Some(word) = words.next() {
        let word = if options {
            word.strip_prefix("-S")
                .or_else(|| word.strip_prefix("--split-string="))
                .unwrap_or(word)
        } else {
            word
        };
        if word.is_empty() {
            continue;
        }
        if options && word.starts_with('-') {
            match word {
                "-" | "--" => options = false,
                "-u" | "--unset" | "-C" | "--chdir" | "-a" | "--argv0" | "-P" => {
                    words.next()?;
                }
                "--help" | "--version" => return None,
                _ => {}
            }
            continue;
        }
        if word.contains('=') {
            options = false;
            continue;
        }
        return match word.chars().next()? {
            q @ ('\'' | '"') => word[1..].strip_suffix(q),
            _ => Some(word),
        };
    }
    None
}

impl LangId {
    /// tree-sitter バックエンドを持つ全言語。言語横断の契約テスト
    /// (ノード名テーブルの実在検証など) が対象を取りこぼさないために持つ。
    ///
    /// lexer-only の Xojo は `ts_language()` が panic するため含めない。
    /// variant 追加時は `ecosystem` などの網羅 match が先にコンパイルエラーになるので
    /// その流れでここにも追加する (件数は `all_tree_sitter_lang_ids_are_listed` が固定する)。
    pub const ALL_TREE_SITTER: &'static [Self] = &[
        Self::Rust,
        Self::C,
        Self::Cpp,
        Self::Python,
        Self::Javascript,
        Self::Typescript,
        Self::Tsx,
        Self::Go,
        Self::Php,
        Self::Java,
        Self::Kotlin,
        Self::Swift,
        Self::CSharp,
        Self::Bash,
        Self::Ruby,
        Self::Zig,
    ];

    /// Detect language from file extension.
    pub fn from_path(path: &Utf8Path) -> Result<Self, AstroError> {
        Self::from_extension(path.extension().unwrap_or(""))
    }

    pub(crate) fn from_extension(ext: &str) -> Result<Self, AstroError> {
        match ext.to_lowercase().as_str() {
            "rs" => Ok(Self::Rust),
            "c" | "h" => Ok(Self::C),
            "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => Ok(Self::Cpp),
            // `.pyw` は Windows で画面を持つスクリプトの拡張子で、中身は `.py` と同じ。
            "py" | "pyi" | "pyw" => Ok(Self::Python),
            "js" | "mjs" | "cjs" | "jsx" => Ok(Self::Javascript),
            "ts" | "mts" | "cts" => Ok(Self::Typescript),
            "tsx" => Ok(Self::Tsx),
            "go" => Ok(Self::Go),
            "php" | "phtml" => Ok(Self::Php),
            "java" => Ok(Self::Java),
            "kt" | "kts" => Ok(Self::Kotlin),
            "swift" => Ok(Self::Swift),
            "cs" => Ok(Self::CSharp),
            "sh" | "bash" | "zsh" => Ok(Self::Bash),
            "rb" | "rake" | "gemspec" => Ok(Self::Ruby),
            "zig" | "zon" => Ok(Self::Zig),
            "xojo_code" | "xojo_window" | "xojo_menu" | "xojo_toolbar" | "xojo_report"
            | "rbbas" => Ok(Self::Xojo),
            other => {
                if other.is_empty() {
                    Err(AstroError::unsupported_language("<no extension>"))
                } else {
                    Err(AstroError::unsupported_language(other))
                }
            }
        }
    }

    /// 拡張子からの言語検出に失敗した場合、source の先頭行 shebang を見て再検出する。
    /// CLI 系コマンドのエントリポイント (`extract_ast` / `extract_symbols` 等) が
    /// 同じ振る舞いを必要とするため、共通ヘルパーとして公開する。
    pub fn detect(path: &Utf8Path, source: &[u8]) -> Result<Self, AstroError> {
        Self::from_path(path).or_else(|_| {
            Self::from_shebang_source(source).ok_or_else(|| {
                AstroError::unsupported_language(path.extension().unwrap_or("<none>"))
            })
        })
    }

    /// ソースの先頭行の shebang から言語を判定する。
    ///
    /// UTF-8 として検証するのは先頭行 (最初の `\n` まで) だけにする。ファイル全体を検証すると、
    /// 2 行目以降に Shift_JIS などのコメントがあるだけで shebang が読めず、走査対象には選ばれた
    /// (先頭行だけを見る) スクリプトを解析で落とし、そこからの参照が黙って消えていた。
    /// tree-sitter はバイト列を解析できるので、必要なのは先頭行の判定だけ。
    pub fn from_shebang_source(source: &[u8]) -> Option<Self> {
        if !source.starts_with(b"#!") {
            return None;
        }
        let line_end = memchr::memchr(b'\n', source).unwrap_or(source.len());
        let line = &source[..line_end];
        // `str::lines` と同じく行末の `\r` を落とす。
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        Self::from_shebang(std::str::from_utf8(line).ok()?)
    }

    /// shebang の実行ファイル名だけで判定し、親ディレクトリや引数は見ない。
    pub fn from_shebang(first_line: &str) -> Option<Self> {
        let line = first_line.strip_prefix("#!")?.trim_ascii_start();
        let (path, arguments) = line
            .split_once(|c: char| c.is_ascii_whitespace())
            .unwrap_or((line, ""));
        let mut name = path.rsplit(['/', '\\']).next()?;
        if name.eq_ignore_ascii_case("env") {
            name = env_command(arguments)?.rsplit(['/', '\\']).next()?;
        }
        let name = name.to_ascii_lowercase();
        let name = name.strip_suffix(".exe").unwrap_or(&name);
        let versioned = |base: &str| {
            name.strip_prefix(base).is_some_and(|version| {
                version.is_empty()
                    || version
                        .split('.')
                        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            })
        };
        match name {
            "pythonw" | "ipython" => Some(Self::Python),
            "node" | "nodejs" | "deno" | "bun" | "ts-node" => Some(Self::Javascript),
            "kotlin" | "kotlinc" => Some(Self::Kotlin),
            "swift" => Some(Self::Swift),
            "bash" | "sh" | "zsh" => Some(Self::Bash),
            "jruby" => Some(Self::Ruby),
            _ if versioned("python") => Some(Self::Python),
            _ if versioned("php") => Some(Self::Php),
            _ if versioned("ruby") => Some(Self::Ruby),
            _ => None,
        }
    }

    /// Get the tree-sitter Language for this language ID.
    ///
    /// # Panics
    /// `is_lexer_only()` が true の言語に対しては panic する。呼び出し前に
    /// 必ず `is_lexer_only()` で振り分けるか、`detected().tree_sitter()` を
    /// 使うこと。PR2 で Xojo を lexer-only に格下げしたためこの保証を導入した。
    pub fn ts_language(self) -> Language {
        // 実体は TreeSitterLang::ts_language に委譲し、言語 arm の二重メンテを避ける。
        // lexer-only (Xojo) は tree-sitter を持たないため従来どおり panic する。
        match self.detected().tree_sitter() {
            Some(lang) => lang.ts_language(),
            None => {
                panic!("Xojo is lexer-only since v26.6; callers must check is_lexer_only() first")
            }
        }
    }

    /// 識別子の大文字小文字を区別しない言語かどうかを返す。
    /// Xojo は仕様上 `myVar` と `MYVAR` を同一識別子として扱う。
    #[inline]
    pub fn is_case_insensitive(self) -> bool {
        matches!(self, Self::Xojo)
    }

    /// この言語が tree-sitter ではなく手書き lexer で解析されるかを返す。
    /// `true` なら `ts_language()` は呼べない。
    #[inline]
    pub fn is_lexer_only(self) -> bool {
        matches!(self, Self::Xojo)
    }

    /// この言語のソースが「識別子として」参照を解決し得るエコシステム。
    /// 同一エコシステム内でのみ、あるファイルの識別子が別ファイルの定義へ静的に束縛される
    /// (JS/TS/TSX は相互に import でき、C/C++ はヘッダ経由で同じ名前空間を共有する)。
    ///
    /// `_` catch-all を置かず全 variant を列挙する。言語追加時にコンパイルエラーで
    /// 気付けるようにするため (未分類の言語が黙って「どことも互換なし」に倒れると、
    /// 破壊的削除を informational へ降格する false negative になる)。
    #[inline]
    fn ecosystem(self) -> Ecosystem {
        match self {
            Self::Javascript | Self::Typescript | Self::Tsx => Ecosystem::JsTs,
            Self::C | Self::Cpp => Ecosystem::CFamily,
            Self::Java | Self::Kotlin => Ecosystem::Jvm,
            Self::Rust => Ecosystem::Rust,
            Self::Go => Ecosystem::Go,
            Self::Zig => Ecosystem::Zig,
            Self::Swift => Ecosystem::Swift,
            Self::CSharp => Ecosystem::CSharp,
            Self::Python => Ecosystem::Python,
            Self::Php => Ecosystem::Php,
            Self::Ruby => Ecosystem::Ruby,
            Self::Bash => Ecosystem::Bash,
            Self::Xojo => Ecosystem::Xojo,
        }
    }

    /// この言語で書かれた定義が C ABI シンボルとして公開され得るか。
    /// 公開され得る言語の定義は、他言語から `extern` 宣言 / cinterop 経由で
    /// **識別子として**参照され得る。
    #[inline]
    fn exports_c_abi(self) -> bool {
        match self {
            // extern "C" / //export / export fn / @cdecl 等で C ABI シンボルを公開できる
            Self::C | Self::Cpp | Self::Rust | Self::Go | Self::Zig | Self::Swift => true,
            // ライブラリとしてビルドし C ABI を公開し得る (保守的に true)
            Self::CSharp | Self::Xojo => true,
            // 実行時に名前を解決する動的言語 / シェルは C ABI シンボルを公開しない
            Self::Python | Self::Php | Self::Ruby | Self::Bash => false,
            // JNI は `Java_<pkg>_<class>_<method>` へマングルされるため元の識別子では公開されない
            Self::Java | Self::Kotlin => false,
            Self::Javascript | Self::Typescript | Self::Tsx => false,
        }
    }

    /// この言語のソースが C ABI シンボルを **識別子として** 取り込み得るか。
    /// 文字列名で解決する仕組み (JNI の `RegisterNatives`、Java FFM の `find("name")`、
    /// Ruby Fiddle の `handle["name"]`、`dlsym`) は識別子束縛ではないため対象外。
    #[inline]
    fn imports_c_abi(self) -> bool {
        match self {
            Self::C | Self::Cpp | Self::Rust | Self::Go | Self::Zig | Self::Swift => true,
            // C# の `[DllImport] static extern foo();` は識別子で束縛する
            Self::CSharp => true,
            // Xojo の `Declare Function foo Lib "x"` は識別子で束縛する
            Self::Xojo => true,
            // Kotlin/Native の cinterop は C 関数を識別子として直接呼べる
            Self::Kotlin => true,
            // Python ctypes (`lib.foo()`) / PHP FFI (`$ffi->foo()`) は識別子で束縛する。
            // Ruby は ffi gem の `attach_function :foo` がシンボルリテラルのため保守的に true
            Self::Python | Self::Php | Self::Ruby => true,
            // JNI / FFM はいずれもマングル名・文字列名で解決する
            Self::Java => false,
            Self::Bash => false,
            Self::Javascript | Self::Typescript | Self::Tsx => false,
        }
    }

    /// このファイル (`self` の言語) にある識別子が、`def_lang` で書かれたファイルの定義へ
    /// 静的に束縛され得るかを返す。`false` なら「同名でも別物」と断言できる。
    ///
    /// 判定は方向を持つ (参照側 → 定義側)。Python の ctypes は C の定義を識別子として
    /// 呼べるが、その逆に C から Python のモジュールレベル関数を識別子で呼ぶ経路は無い
    /// (CPython 埋め込み API は文字列名で解決する)。対称な「言語グループ一致」で判定すると
    /// この非対称を潰してしまい、Python 削除に対する C の同名参照まで互換扱いになる。
    pub fn can_reference_definition_in(self, def_lang: LangId) -> bool {
        if self.ecosystem() == def_lang.ecosystem() {
            return true;
        }
        // 異なるエコシステムをまたぐ唯一の識別子束縛経路が C ABI。
        def_lang.exports_c_abi() && self.imports_c_abi()
    }

    /// LangId を新型 DetectedLang に変換する。
    /// 既存コードは LangId を使い続け、新規コードは DetectedLang を介して
    /// backend (TreeSitter / LexerOnly) を区別できる。
    pub fn detected(self) -> DetectedLang {
        match self {
            Self::Rust => DetectedLang::TreeSitter(TreeSitterLang::Rust),
            Self::C => DetectedLang::TreeSitter(TreeSitterLang::C),
            Self::Cpp => DetectedLang::TreeSitter(TreeSitterLang::Cpp),
            Self::Python => DetectedLang::TreeSitter(TreeSitterLang::Python),
            Self::Javascript => DetectedLang::TreeSitter(TreeSitterLang::Javascript),
            Self::Typescript => DetectedLang::TreeSitter(TreeSitterLang::Typescript),
            Self::Tsx => DetectedLang::TreeSitter(TreeSitterLang::Tsx),
            Self::Go => DetectedLang::TreeSitter(TreeSitterLang::Go),
            Self::Php => DetectedLang::TreeSitter(TreeSitterLang::Php),
            Self::Java => DetectedLang::TreeSitter(TreeSitterLang::Java),
            Self::Kotlin => DetectedLang::TreeSitter(TreeSitterLang::Kotlin),
            Self::Swift => DetectedLang::TreeSitter(TreeSitterLang::Swift),
            Self::CSharp => DetectedLang::TreeSitter(TreeSitterLang::CSharp),
            Self::Bash => DetectedLang::TreeSitter(TreeSitterLang::Bash),
            Self::Ruby => DetectedLang::TreeSitter(TreeSitterLang::Ruby),
            Self::Zig => DetectedLang::TreeSitter(TreeSitterLang::Zig),
            Self::Xojo => DetectedLang::LexerOnly(LexerLang::Xojo),
        }
    }
}

/// 識別子解決を共有する言語エコシステム。同一エコシステムの 2 言語は、一方のファイルの
/// 識別子が他方のファイルの定義へ束縛され得る (JS/TS/TSX の import、C/C++ のヘッダ共有、
/// Java/Kotlin の相互呼び出し)。`LangId::can_reference_definition_in` の一次判定に使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ecosystem {
    JsTs,
    CFamily,
    Jvm,
    Rust,
    Go,
    Zig,
    Swift,
    CSharp,
    Python,
    Php,
    Ruby,
    Bash,
    Xojo,
}

/// tree-sitter バックエンドを持つ言語の列挙。
/// `ts_language()` を呼べるのはこの型だけ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TreeSitterLang {
    Rust,
    C,
    Cpp,
    Python,
    Javascript,
    Typescript,
    Tsx,
    Go,
    Php,
    Java,
    Kotlin,
    Swift,
    #[serde(rename = "csharp")]
    CSharp,
    Bash,
    Ruby,
    Zig,
}

impl TreeSitterLang {
    /// tree-sitter Language を取得する。
    pub fn ts_language(self) -> Language {
        match self {
            Self::Rust => Language::new(tree_sitter_rust::LANGUAGE),
            Self::C => Language::new(tree_sitter_c::LANGUAGE),
            Self::Cpp => Language::new(tree_sitter_cpp::LANGUAGE),
            Self::Python => Language::new(tree_sitter_python::LANGUAGE),
            Self::Javascript => Language::new(tree_sitter_javascript::LANGUAGE),
            Self::Typescript => Language::new(tree_sitter_typescript::LANGUAGE_TYPESCRIPT),
            Self::Tsx => Language::new(tree_sitter_typescript::LANGUAGE_TSX),
            Self::Go => Language::new(tree_sitter_go::LANGUAGE),
            Self::Php => Language::new(tree_sitter_php::LANGUAGE_PHP),
            Self::Java => Language::new(tree_sitter_java::LANGUAGE),
            Self::Kotlin => {
                let ptr = tree_sitter_kotlin().cast::<tree_sitter::ffi::TSLanguage>();
                unsafe { Language::from_raw(ptr) }
            }
            Self::Swift => Language::new(tree_sitter_swift::LANGUAGE),
            Self::CSharp => Language::new(tree_sitter_c_sharp::LANGUAGE),
            Self::Bash => Language::new(tree_sitter_bash::LANGUAGE),
            Self::Ruby => Language::new(tree_sitter_ruby::LANGUAGE),
            Self::Zig => Language::new(tree_sitter_zig::LANGUAGE),
        }
    }

    /// 表示名 (シリアライズ表現と一致)。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::Python => "python",
            Self::Javascript => "javascript",
            Self::Typescript => "typescript",
            Self::Tsx => "tsx",
            Self::Go => "go",
            Self::Php => "php",
            Self::Java => "java",
            Self::Kotlin => "kotlin",
            Self::Swift => "swift",
            Self::CSharp => "csharp",
            Self::Bash => "bash",
            Self::Ruby => "ruby",
            Self::Zig => "zig",
        }
    }
}

impl std::fmt::Display for TreeSitterLang {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.display_name())
    }
}

/// lexer fallback でだけ解析する言語の列挙。
/// tree-sitter での parse が現実的でない言語（巨大 LR テーブルで OOM になる Xojo 等）や、
/// まだ tree-sitter grammar が無い言語をここに置く。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LexerLang {
    /// Xojo: case-insensitive な GLR バックトラッキング系言語。
    /// tree-sitter-xojo は parse 中に 1GB/秒で線形にメモリ膨張するため v26.6 で削除し、
    /// 手書き lexer に置換した。
    Xojo,
}

impl LexerLang {
    /// 表示名 (シリアライズ表現と一致)。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Xojo => "xojo",
        }
    }

    /// case-insensitive な識別子を持つ言語かどうか。
    pub fn case_insensitive(self) -> bool {
        match self {
            Self::Xojo => true,
        }
    }
}

impl std::fmt::Display for LexerLang {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.display_name())
    }
}

/// 検出された言語と、それを解析するためのバックエンドの組。
/// `TreeSitter` は tree-sitter Query で解析、`LexerOnly` は手書き lexer で解析する。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "backend", content = "lang", rename_all = "lowercase")]
pub enum DetectedLang {
    #[serde(rename = "tree_sitter")]
    TreeSitter(TreeSitterLang),
    #[serde(rename = "lexer_only")]
    LexerOnly(LexerLang),
}

impl DetectedLang {
    /// case-insensitive な識別子を持つ言語かどうか。
    /// 現状の TreeSitter 系言語はすべて case-sensitive、LexerLang::Xojo のみ true。
    pub fn case_insensitive(self) -> bool {
        match self {
            Self::TreeSitter(_) => false,
            Self::LexerOnly(lang) => lang.case_insensitive(),
        }
    }

    /// 表示名 (例: "rust", "xojo")。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::TreeSitter(lang) => lang.display_name(),
            Self::LexerOnly(lang) => lang.display_name(),
        }
    }

    /// tree-sitter バックエンドの場合のみ Some を返す。
    /// LexerLang は None を返す（呼び出し側は分岐する責務がある）。
    pub fn tree_sitter(self) -> Option<TreeSitterLang> {
        match self {
            Self::TreeSitter(lang) => Some(lang),
            Self::LexerOnly(_) => None,
        }
    }

    /// この言語が手書き lexer で解析されるかを返す。
    #[inline]
    pub fn is_lexer_only(self) -> bool {
        matches!(self, Self::LexerOnly(_))
    }
}

impl std::fmt::Display for DetectedLang {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.display_name())
    }
}

/// 識別子を照合用に正規化する。
///
/// - case-insensitive な言語 (Xojo) は Unicode-aware に小文字化する。
/// - Rust は NFC に正規化し、raw identifier (`r#gen`) の `r#` を外す。`r#gen` と `gen` は同じ識別子で、
///   Rust 2024 で予約語になった `gen` を edition 2021 のクレートから呼ぶときは `a::r#gen()`
///   と書く。外さないと、この呼び出しを refs / impact / dead-code の件数がどれも数えない。
/// - Swift / Kotlin の囲みの backtick (`` `default` ``) を外す。backtick は予約語などを名前に
///   するための書き方で、名前の一部ではない (Swift の `Registry.default()` のように、
///   参照側は書かないことがある)。
/// - JS / TS / TSX は識別子中の Unicode エスケープを展開する。
///
/// 該当しなければゼロコピーで `Cow::Borrowed` を返す。
pub fn normalize_identifier(lang: LangId, name: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    let name = match lang {
        LangId::Rust => name.strip_prefix("r#").unwrap_or(name),
        LangId::Swift | LangId::Kotlin => strip_identifier_backticks(name),
        LangId::Javascript | LangId::Typescript | LangId::Tsx if name.contains('\\') => {
            // 文字列では使える \xNN や行継続は識別子に使えない。
            if name.split('\\').skip(1).all(|part| part.starts_with('u')) {
                return crate::engine::js_string::decoded(name).unwrap_or(Cow::Borrowed(name));
            }
            return Cow::Borrowed(name);
        }
        _ => name,
    };
    if lang == LangId::Rust && !name.is_ascii() && !unicode_normalization::is_nfc(name) {
        use unicode_normalization::UnicodeNormalization;
        return Cow::Owned(name.nfc().collect());
    }
    if !lang.is_case_insensitive() {
        return Cow::Borrowed(name);
    }
    if name.is_ascii() {
        Cow::Owned(name.to_ascii_lowercase())
    } else {
        Cow::Owned(name.chars().flat_map(|c| c.to_lowercase()).collect())
    }
}

/// 囲みの backtick (`` `name` ``) を外す。囲まれていなければそのまま返す。
fn strip_identifier_backticks(name: &str) -> &str {
    name.strip_prefix('`')
        .and_then(|inner| inner.strip_suffix('`'))
        .unwrap_or(name)
}

/// 名前のテキスト事前フィルタ (memmem / Aho-Corasick) に使うパターン。
///
/// 言語に依らず、名前の一部ではない書き方 (Rust の `r#`、Swift / Kotlin の囲みの backtick)
/// を外す。外した形は元の書き方の部分文字列なので、どの言語のファイルに対しても超集合の
/// フィルタになる (`r#gen` を含むファイルは必ず `gen` を含む)。外さないと、
/// `refs --name 'r#gen'` が `gen()` だけを書いたファイルを照合の前に読み飛ばす。
pub fn identifier_prefilter_pattern(name: &str) -> &str {
    strip_identifier_backticks(name.strip_prefix("r#").unwrap_or(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 対照: `.pyx`・`.pyc`・`.pyd` は判定しない。
    #[test]
    fn detect_python_pyw() {
        for path in ["report.pyw", "tools/REPORT.PYW", "a.py", "a.pyi"] {
            assert_eq!(
                LangId::from_path(Utf8Path::new(path)).ok(),
                Some(LangId::Python),
                "{path}"
            );
        }
        for path in ["notes.pyx", "cache.pyc", "ext.pyd"] {
            assert!(LangId::from_path(Utf8Path::new(path)).is_err(), "{path}");
        }
    }

    #[test]
    fn detect_rust() {
        assert_eq!(
            LangId::from_path(Utf8Path::new("src/main.rs")).unwrap(),
            LangId::Rust
        );
    }

    #[test]
    fn detect_c() {
        assert_eq!(
            LangId::from_path(Utf8Path::new("main.c")).unwrap(),
            LangId::C
        );
    }

    #[test]
    fn detect_typescript() {
        assert_eq!(
            LangId::from_path(Utf8Path::new("app.ts")).unwrap(),
            LangId::Typescript
        );
    }

    #[test]
    fn detect_tsx() {
        assert_eq!(
            LangId::from_path(Utf8Path::new("component.tsx")).unwrap(),
            LangId::Tsx
        );
    }

    #[test]
    fn detect_php() {
        assert_eq!(
            LangId::from_path(Utf8Path::new("index.php")).unwrap(),
            LangId::Php
        );
    }

    #[test]
    fn detect_java() {
        assert_eq!(
            LangId::from_path(Utf8Path::new("Main.java")).unwrap(),
            LangId::Java
        );
    }

    #[test]
    fn detect_kotlin() {
        assert_eq!(
            LangId::from_path(Utf8Path::new("App.kt")).unwrap(),
            LangId::Kotlin
        );
    }

    #[test]
    fn detect_swift() {
        assert_eq!(
            LangId::from_path(Utf8Path::new("main.swift")).unwrap(),
            LangId::Swift
        );
    }

    #[test]
    fn detect_csharp() {
        assert_eq!(
            LangId::from_path(Utf8Path::new("Program.cs")).unwrap(),
            LangId::CSharp
        );
    }

    #[test]
    fn detect_bash() {
        assert_eq!(
            LangId::from_path(Utf8Path::new("deploy.sh")).unwrap(),
            LangId::Bash
        );
    }

    #[test]
    fn detect_ruby() {
        assert_eq!(
            LangId::from_path(Utf8Path::new("app.rb")).unwrap(),
            LangId::Ruby
        );
    }

    #[test]
    fn detect_zig() {
        assert_eq!(
            LangId::from_path(Utf8Path::new("main.zig")).unwrap(),
            LangId::Zig
        );
    }

    #[test]
    fn detect_xojo_code() {
        assert_eq!(
            LangId::from_path(Utf8Path::new("Window1.xojo_code")).unwrap(),
            LangId::Xojo
        );
    }

    #[test]
    fn detect_xojo_window() {
        assert_eq!(
            LangId::from_path(Utf8Path::new("Form.xojo_window")).unwrap(),
            LangId::Xojo
        );
    }

    #[test]
    fn detect_xojo_rbbas() {
        assert_eq!(
            LangId::from_path(Utf8Path::new("Legacy.rbbas")).unwrap(),
            LangId::Xojo
        );
    }

    #[test]
    fn case_insensitive_only_xojo() {
        assert!(LangId::Xojo.is_case_insensitive());
        assert!(!LangId::Rust.is_case_insensitive());
        assert!(!LangId::Python.is_case_insensitive());
        assert!(!LangId::Ruby.is_case_insensitive());
    }

    #[test]
    fn normalize_identifier_xojo_ascii() {
        let v = normalize_identifier(LangId::Xojo, "MyVar");
        assert_eq!(&*v, "myvar");
    }

    #[test]
    fn normalize_identifier_non_ci_is_zero_copy() {
        let v = normalize_identifier(LangId::Rust, "MyVar");
        assert!(matches!(v, std::borrow::Cow::Borrowed(_)));
        assert_eq!(&*v, "MyVar");
    }

    #[test]
    fn normalize_js_unicode_escapes_only_in_identifiers() {
        for lang in [LangId::Javascript, LangId::Typescript, LangId::Tsx] {
            assert_eq!(normalize_identifier(lang, r"\u0066\u{6F}o"), "foo");
            assert_eq!(normalize_identifier(lang, r"a\u{10400}"), "a𐐀");
            assert_eq!(normalize_identifier(lang, r"e\u0301"), "e\u{301}");
            for raw in [
                "foo",
                r"\x66oo",
                r"\u{}",
                r"\u{110000}",
                r"\uD800",
                r"\u0066\x6fo",
            ] {
                assert!(matches!(
                    normalize_identifier(lang, raw),
                    std::borrow::Cow::Borrowed(s) if s == raw
                ));
            }
        }
        for lang in [LangId::Python, LangId::Rust, LangId::Kotlin] {
            assert_eq!(normalize_identifier(lang, r"\u0066oo"), r"\u0066oo");
        }
    }

    #[test]
    fn normalize_rust_identifier_uses_nfc_only_for_rust() {
        for name in ["cafe\u{301}", "r#cafe\u{301}"] {
            assert_eq!(normalize_identifier(LangId::Rust, name), "caf\u{e9}");
        }
        assert_eq!(normalize_identifier(LangId::Rust, "\u{212a}"), "K");
        assert!(matches!(
            normalize_identifier(LangId::Rust, "caf\u{e9}"),
            std::borrow::Cow::Borrowed(_)
        ));
        for lang in [
            LangId::Python,
            LangId::Typescript,
            LangId::Kotlin,
            LangId::Swift,
        ] {
            assert_eq!(normalize_identifier(lang, "cafe\u{301}"), "cafe\u{301}");
        }
    }

    /// Rust の raw identifier (`r#gen`) と Swift / Kotlin の囲みの backtick (`` `default` ``) は
    /// 名前の一部ではないので、照合用の正規化で外す。
    /// 対照: ほかの言語・囲みの片側だけ・中の `r#` は外さない。
    #[test]
    fn normalize_identifier_strips_raw_and_backtick_markers() {
        assert_eq!(&*normalize_identifier(LangId::Rust, "r#gen"), "gen");
        assert_eq!(&*normalize_identifier(LangId::Rust, "gen"), "gen");
        assert_eq!(
            &*normalize_identifier(LangId::Swift, "`default`"),
            "default"
        );
        assert_eq!(&*normalize_identifier(LangId::Kotlin, "`is`"), "is");
        assert_eq!(
            &*normalize_identifier(LangId::Kotlin, "`my test`"),
            "my test"
        );
        // 対照
        assert_eq!(&*normalize_identifier(LangId::Python, "r#gen"), "r#gen");
        assert_eq!(
            &*normalize_identifier(LangId::Rust, "`default`"),
            "`default`"
        );
        assert_eq!(&*normalize_identifier(LangId::Swift, "r#gen"), "r#gen");
        assert_eq!(&*normalize_identifier(LangId::Swift, "`open"), "`open");
        assert!(matches!(
            normalize_identifier(LangId::Rust, "r#gen"),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    /// 事前フィルタのパターンは言語に依らず印を外した形 (元の書き方の部分文字列)。
    #[test]
    fn identifier_prefilter_pattern_is_substring_of_every_spelling() {
        for (name, pattern) in [
            ("r#gen", "gen"),
            ("`default`", "default"),
            ("gen", "gen"),
            ("Foo.bar", "Foo.bar"),
        ] {
            assert_eq!(identifier_prefilter_pattern(name), pattern);
            assert!(name.contains(pattern));
        }
    }

    /// shebang の判定は先頭行だけを UTF-8 として検証する。2 行目以降に Shift_JIS の
    /// コメントがあっても判定でき、先頭行が UTF-8 でなければ判定しない。
    #[test]
    fn shebang_detection_validates_only_the_first_line() {
        let mut sjis = b"#!/bin/bash\n. ./lib.sh\n# ".to_vec();
        sjis.extend_from_slice(&[0x83, 0x66, 0x83, 0x76, 0x83, 0x8d, 0x83, 0x43]);
        sjis.extend_from_slice(b"\ndeploy_app\n");
        assert!(std::str::from_utf8(&sjis).is_err());
        assert_eq!(LangId::from_shebang_source(&sjis), Some(LangId::Bash));
        assert_eq!(
            LangId::detect(Utf8Path::new("bin/deploy"), &sjis).unwrap(),
            LangId::Bash
        );
        // CRLF の先頭行も従来どおり判定する
        assert_eq!(
            LangId::from_shebang_source(b"#!/usr/bin/env python3\r\nprint(1)\n"),
            Some(LangId::Python)
        );
        // 対照: 先頭行が UTF-8 でない・shebang が無い
        assert_eq!(LangId::from_shebang_source(b"#!/bin/ba\xffsh\n"), None);
        assert_eq!(LangId::from_shebang_source(b"echo hi\n#!/bin/bash\n"), None);
    }

    #[test]
    fn normalize_identifier_xojo_unicode() {
        // Xojo は Unicode 識別子 (日本語メンバ名) をサポート
        let v = normalize_identifier(LangId::Xojo, "顧客名");
        assert_eq!(&*v, "顧客名");
        // ß はドイツ語の eszett — to_lowercase で "ss" ではなく "ß" のまま残る
        let v = normalize_identifier(LangId::Xojo, "Größe");
        assert_eq!(&*v, "größe");
    }

    #[test]
    fn detect_unsupported() {
        assert!(LangId::from_path(Utf8Path::new("file.xyz")).is_err());
    }

    #[test]
    fn shebang_python() {
        assert_eq!(
            LangId::from_shebang("#!/usr/bin/env python3"),
            Some(LangId::Python)
        );
    }

    #[test]
    fn shebang_bash() {
        assert_eq!(LangId::from_shebang("#!/bin/bash"), Some(LangId::Bash));
    }

    #[test]
    fn shebang_bin_sh() {
        assert_eq!(LangId::from_shebang("#!/bin/sh"), Some(LangId::Bash));
    }

    #[test]
    fn shebang_env_sh() {
        assert_eq!(
            LangId::from_shebang("#!/usr/bin/env sh"),
            Some(LangId::Bash)
        );
    }

    #[test]
    fn shebang_zsh() {
        assert_eq!(LangId::from_shebang("#!/bin/zsh"), Some(LangId::Bash));
    }

    /// `/sh` を含むが sh ではないコマンド（ssh 等）は Bash として誤検出しない
    #[test]
    fn shebang_ssh_not_bash() {
        assert_eq!(LangId::from_shebang("#!/usr/bin/ssh"), None);
    }

    #[test]
    fn shebang_uses_only_the_interpreter_name() {
        for (line, lang) in [
            ("#!/tmp/python-env/bin/bash", LangId::Bash),
            ("#!/usr/local/bin/sh -e", LangId::Bash),
            ("#!/bin/bash -c python", LangId::Bash),
            ("#!/opt/node/bin/python3.12 -u", LangId::Python),
            ("#!/usr/bin/env nodejs", LangId::Javascript),
            ("#!/usr/bin/env deno run", LangId::Javascript),
            ("#!/usr/bin/bun", LangId::Javascript),
            ("#!/usr/bin/php8.3", LangId::Php),
            ("#!/usr/bin/env kotlinc -script", LangId::Kotlin),
            ("#!/usr/bin/swift", LangId::Swift),
            ("#!/usr/bin/ruby3.3", LangId::Ruby),
        ] {
            assert_eq!(LangId::from_shebang(line), Some(lang), "{line}");
        }
        for line in [
            "#!/python/bin/unknown",
            "#!/usr/bin/echo bash",
            "#!/usr/bin/env other python",
            "#!/usr/bin/env shellcheck",
            "#!/usr/bin/python-config",
            "#!/usr/bin/env node_modules",
        ] {
            assert_eq!(LangId::from_shebang(line), None, "{line}");
        }
    }

    #[test]
    fn shebang_env_split_string() {
        for line in [
            "#!/usr/bin/env -S sh -e",
            "#! /usr/bin/env\t-S\t/bin/sh -e",
            "#!/usr/bin/env -S -i -u python -- X=node /opt/python/bin/bash",
            "#!/usr/bin/env -S X='using python' /bin/sh -e",
            "#!/usr/bin/env -S -C '/opt/python env' sh",
            "#!/usr/bin/env --split-string=sh -e",
            "#!/usr/bin/env -S 'sh' -c python",
        ] {
            assert_eq!(LangId::from_shebang(line), Some(LangId::Bash), "{line}");
        }
        for line in [
            "#!/usr/bin/env -S",
            "#!/usr/bin/env -S -u python",
            "#!/usr/bin/env -S X=bash",
        ] {
            assert_eq!(LangId::from_shebang(line), None, "{line}");
        }
    }

    #[test]
    fn shebang_yields_to_known_extension() {
        assert_eq!(
            LangId::detect(Utf8Path::new("script.py"), b"#!/usr/bin/env -S sh -e\n").unwrap(),
            LangId::Python
        );
    }

    #[test]
    fn detected_lang_rust_is_tree_sitter() {
        let d = LangId::Rust.detected();
        assert!(matches!(d, DetectedLang::TreeSitter(TreeSitterLang::Rust)));
        assert_eq!(d.display_name(), "rust");
        assert!(!d.case_insensitive());
        assert!(d.tree_sitter().is_some());
    }

    #[test]
    fn detected_lang_xojo_is_lexer_only() {
        let d = LangId::Xojo.detected();
        assert!(matches!(d, DetectedLang::LexerOnly(LexerLang::Xojo)));
        assert_eq!(d.display_name(), "xojo");
        assert!(d.case_insensitive());
        assert!(d.tree_sitter().is_none());
        assert!(d.is_lexer_only());
    }

    #[test]
    fn lang_id_xojo_is_lexer_only() {
        assert!(LangId::Xojo.is_lexer_only());
        assert!(!LangId::Rust.is_lexer_only());
    }

    #[test]
    #[should_panic(expected = "Xojo is lexer-only")]
    fn lang_id_xojo_ts_language_panics() {
        // ts_language() は LexerOnly 言語に対して panic する。
        // 呼び出し側は事前に is_lexer_only() で振り分ける義務がある。
        let _ = LangId::Xojo.ts_language();
    }

    #[test]
    fn tree_sitter_lang_provides_language() {
        // ts_language() は TreeSitterLang のみが持つ (LexerLang は持たない)。
        let lang = TreeSitterLang::Rust;
        let _ = lang.ts_language();
    }

    #[test]
    fn detected_lang_display_matches_lang_id_display() {
        // 既存の LangId Display と新型 DetectedLang display_name の互換確認。
        for lang in [
            LangId::Rust,
            LangId::Python,
            LangId::Typescript,
            LangId::Xojo,
            LangId::CSharp,
        ] {
            assert_eq!(format!("{lang}"), lang.detected().display_name());
        }
    }
}
