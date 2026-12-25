use anyhow::{Context, Result};
use camino::Utf8Path;
use tree_sitter::{ParseOptions, Parser, Tree};

use crate::error::AstroError;
use crate::language::LangId;

mod c_linkage;

/// ソースファイルをパースし tree-sitter Tree を返す。
pub fn parse_file(path: &Utf8Path, source: &[u8]) -> Result<(Tree, LangId)> {
    let lang_id = detect_lang(path, source)?;

    let tree = parse_source(source, lang_id)?;
    Ok((tree, lang_id))
}

/// パスとソース内容から解析言語を決定する。
///
/// `.h` は既定では C として扱うが、C++ 専用構文を含み、C++ parser の方が明確に
/// parse error が少ない場合だけ C++ に切り替える。C ヘッダを誤って C++ 扱いしない
/// ため、拡張子だけではなく parser の実結果で判定する。
pub fn detect_lang(path: &Utf8Path, source: &[u8]) -> Result<LangId> {
    let lang_id = LangId::from_path(path).or_else(|_| {
        // shebang で言語検出を試行 (先頭行だけを UTF-8 として検証する)
        LangId::from_shebang_source(source)
            .ok_or_else(|| AstroError::unsupported_language(path.extension().unwrap_or("<none>")))
    })?;

    if lang_id == LangId::C && is_c_header_path(path) && header_should_use_cpp(source) {
        Ok(LangId::Cpp)
    } else {
        Ok(lang_id)
    }
}

fn is_c_header_path(path: &Utf8Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("h"))
}

fn header_should_use_cpp(source: &[u8]) -> bool {
    if !header_has_cpp_marker(source) {
        return false;
    }
    let Ok(c_tree) = parse_source(source, LangId::C) else {
        return false;
    };
    let c_score = parse_error_score(c_tree.root_node());
    let has_block = has_cpp_block(c_tree.root_node(), source);
    if c_score == 0 && !has_block {
        return false;
    }
    let Ok(cpp_tree) = parse_source(source, LangId::Cpp) else {
        return false;
    };
    let cpp_score = parse_error_score(cpp_tree.root_node());
    cpp_score < c_score || has_block && cpp_score == c_score
}

/// `namespace lib { … }` か `class Rates { … }` があるか。C の文法は、戻り値の型が `namespace` か `class` の関数と
/// して、誤りなく読む。
fn has_cpp_block(root: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    use crate::engine::tree_walk::{Children, any_node};
    any_node(root, Children::Named, |node| {
        node.kind() == "function_definition"
            && node
                .child_by_field_name("type")
                .is_some_and(|ty| matches!(ty.utf8_text(source), Ok("class" | "namespace")))
    })
}

fn header_has_cpp_marker(source: &[u8]) -> bool {
    const MARKERS: &[&[u8]] = &[
        b"class ",
        b"namespace ",
        b"template",
        b"typename ",
        b"public:",
        b"private:",
        b"protected:",
        b"::",
        b"virtual ",
        b"constexpr",
    ];
    MARKERS
        .iter()
        .any(|marker| memchr::memmem::find(source, marker).is_some())
}

/// 木全体の ERROR / MISSING ノードの数。
///
/// `.h` に C++ の目印 (コメント中の `::` でもよい) があるとほぼすべての解析の入口
/// (`parse_file`) から呼ばれる。子 1 段ごとに再帰すると、深い入れ子の初期化子や長い
/// `||` の連鎖を持つヘッダ 1 つで refs / dead-code ごと落ちていたため、反復で数える。
fn parse_error_score(root: tree_sitter::Node<'_>) -> usize {
    use crate::engine::tree_walk::{Children, Walk, walk_preorder};
    let mut score = 0;
    let _: std::ops::ControlFlow<()> = walk_preorder(root, Children::All, |node, _| {
        score += usize::from(node.is_error() || node.is_missing());
        std::ops::ControlFlow::Continue(Walk::Descend)
    });
    score
}

/// パースのタイムアウト秒。デフォルト 30 秒、`ASTRO_SIGHT_PARSE_TIMEOUT_SEC` で上書き、
/// 0 で無制限。
///
/// tree-sitter は ambiguous な grammar や複雑な構文で GLR バックトラッキングが
/// 指数的に爆発し、数十 KB のファイル単位で数 GB のメモリを食うことがある。
/// `ParseOptions::progress_callback` で経過時間を監視し、上限超過で parse を
/// 打ち切ることで OOM を防ぐ。
fn parse_timeout_secs() -> u64 {
    std::env::var("ASTRO_SIGHT_PARSE_TIMEOUT_SEC")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(30)
}

thread_local! {
    /// 言語別 Parser の thread-local 再利用プール。
    ///
    /// `Parser::new` + `set_language` はファイル毎に呼ぶと C 側の malloc と文法設定が
    /// ファイル数分積み上がるため、スレッド毎に言語別インスタンスを使い回す。Parser は
    /// parse 中の内部状態を持つため static 共有はせず thread-local に閉じる。エントリは
    /// 言語数 (16) が上限で、常駐プロセス (MCP/session) でも増え続けない。
    static PARSER_POOL: std::cell::RefCell<std::collections::HashMap<LangId, Parser>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// 既知の言語でソースバイト列をパースする。
///
/// `LexerOnly` 言語 (現状 Xojo) は tree-sitter を持たないため `UnsupportedLanguage`
/// エラーを返す。呼び出し側は事前に `lang_id.is_lexer_only()` で振り分けるべき。
pub fn parse_source(source: &[u8], lang_id: LangId) -> Result<Tree> {
    use std::time::{Duration, Instant};

    if lang_id.is_lexer_only() {
        return Err(AstroError::unsupported_language(&format!(
            "{lang_id} is lexer-only; use lexer module instead of tree-sitter parser"
        ))
        .into());
    }

    PARSER_POOL.with(|pool| {
        let mut pool = pool.borrow_mut();
        let parser = match pool.entry(lang_id) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let mut parser = Parser::new();
                parser
                    .set_language(&lang_id.ts_language())
                    .context("Failed to set parser language")?;
                entry.insert(parser)
            }
        };

        let timeout_secs = parse_timeout_secs();
        let start = Instant::now();
        let parse = |parser: &mut Parser, input: &[u8]| {
            if timeout_secs > 0 {
                use std::ops::ControlFlow;
                let limit = Duration::from_secs(timeout_secs);
                let mut callback = |_state: &tree_sitter::ParseState| {
                    if start.elapsed() > limit {
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    }
                };
                let options = ParseOptions::new().progress_callback(&mut callback);
                parser.parse_with_options(
                    &mut |byte, _| &input[byte.min(input.len())..],
                    None,
                    Some(options),
                )
            } else {
                parser.parse(input, None)
            }
        };
        let mut tree = parse(parser, source);
        if lang_id == LangId::C
            && let Some(raw) = tree.as_ref().filter(|tree| tree.root_node().has_error())
            && memchr::memmem::find(source, b"__cplusplus").is_some()
            && memchr::memmem::find(source, b"extern").is_some()
            && let Some(ranges) = c_linkage::included_ranges(raw, source)
        {
            // 最終解析ではコメントも戻し、C++ 用の包装だけを外す。識別子と位置は保つ。
            drop(tree.take());
            parser
                .set_included_ranges(&ranges)
                .context("Invalid C linkage ranges")?;
            tree = parse(parser, source);
            parser
                .set_included_ranges(&[])
                .context("Failed to reset C linkage ranges")?;
        }

        if tree.is_none() {
            // タイムアウト等で halt した Parser は resume 状態を保持し、次の parse が
            // 前回の途中から再開されてしまう。再利用プールに戻す前に必ず reset する。
            parser.reset();
        }

        tree.ok_or_else(|| AstroError::parse_error("<source>").into())
    })
}

/// ファイルサイズ上限: 100 MB。
pub(crate) const MAX_FILE_SIZE: u64 = 100 * 1024 * 1024;

/// ゼロコピー対応ソースバッファ。
/// 64KB 超のファイルは mmap（コピー不要）、それ以下は Vec<u8> を使用。
pub enum SourceBuf {
    Mmap(memmap2::Mmap),
    Vec(Vec<u8>),
}

impl SourceBuf {
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            SourceBuf::Mmap(m) => m,
            SourceBuf::Vec(v) => v,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.as_bytes().is_empty()
    }
}

impl std::ops::Deref for SourceBuf {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl AsRef<[u8]> for SourceBuf {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

/// ファイルをゼロコピーバッファに読み込む（大ファイルは mmap、小ファイルは Vec）。
pub fn read_file(path: &Utf8Path) -> Result<SourceBuf> {
    use std::fs::File;
    let file =
        File::open(path.as_std_path()).map_err(|_| AstroError::file_not_found(path.as_str()))?;
    let metadata = file.metadata()?;

    if metadata.len() == 0 {
        return Ok(SourceBuf::Vec(Vec::new()));
    }

    if metadata.len() > MAX_FILE_SIZE {
        anyhow::bail!(AstroError::new(
            crate::error::ErrorCode::InvalidRequest,
            format!(
                "File too large ({} bytes > {} bytes): {}",
                metadata.len(),
                MAX_FILE_SIZE,
                path
            ),
        ));
    }

    // 64KB 超のファイルは mmap でゼロコピー、それ以下は Vec に読み込む。
    // 大半の source ファイル（数百 KB 級）は mmap 経路になり、drop 時に OS が即 unmap するため
    // macOS の libmalloc fragmentation を経由せず RSS が線形に解放される。
    // 小さいファイルだけ Vec で読むことで、mmap syscall オーバーヘッドも最小化する。
    // Safety: mmap 分岐は他プロセスから truncate されると SIGBUS の可能性がある。
    // memmap2 の既知の制限事項であり、CLI ツールとしては許容範囲。
    if metadata.len() > 65536 {
        let mmap = unsafe { memmap2::Mmap::map(&file)? };
        // metadata 取得後にファイルが拡大した場合の TOCTOU 防止として、mmap 後の
        // 実サイズも上限と照合する。
        if mmap.len() as u64 > MAX_FILE_SIZE {
            anyhow::bail!(AstroError::new(
                crate::error::ErrorCode::InvalidRequest,
                format!(
                    "File too large after mmap ({} bytes > {} bytes): {}",
                    mmap.len(),
                    MAX_FILE_SIZE,
                    path
                ),
            ));
        }
        Ok(SourceBuf::Mmap(mmap))
    } else {
        use std::io::Read;
        let mut buf = Vec::with_capacity(metadata.len() as usize);
        // metadata 取得後にファイルが拡大しても物理的に上限を超えないよう、
        // read_to_end の前に take() で上限+1 まで読み込みを制限する。
        let mut reader = std::io::BufReader::new(file).take(MAX_FILE_SIZE + 1);
        reader.read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_FILE_SIZE {
            anyhow::bail!(AstroError::new(
                crate::error::ErrorCode::InvalidRequest,
                format!(
                    "File too large during read ({}+ bytes > {} bytes): {}",
                    buf.len(),
                    MAX_FILE_SIZE,
                    path
                ),
            ));
        }
        Ok(SourceBuf::Vec(buf))
    }
}

#[cfg(test)]
mod grammar_regressions;

#[cfg(test)]
mod grammar_regressions_typescript;

#[cfg(test)]
mod grammar_regressions_kotlin;

#[cfg(test)]
mod grammar_regressions_rust;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::language::LangId;

    /// 有効な Rust ソースを正常にパースできる
    #[test]
    fn parse_valid_rust() {
        let source = b"fn main() { println!(\"hello\"); }";
        let tree = parse_source(source, LangId::Rust).unwrap();
        assert!(!tree.root_node().has_error());
    }

    /// 有効な Python ソースを正常にパースできる
    #[test]
    fn parse_valid_python() {
        let source = b"def hello():\n    print('hello')\n";
        let tree = parse_source(source, LangId::Python).unwrap();
        assert!(!tree.root_node().has_error());
    }

    /// `.h` でも C++ 専用構文が C より正しく parse できる場合は C++ と判定する。
    #[test]
    fn detect_lang_cpp_header_when_cpp_parse_is_better() {
        let source =
            b"template <typename T> struct Base {};\nstruct OmnisError : public Base<OmnisError> {};\n";
        let lang = detect_lang(camino::Utf8Path::new("error.h"), source).unwrap();
        assert_eq!(lang, LangId::Cpp);
    }

    /// C の文法は、名前空間とクラスを、関数の定義として誤りなく読む。
    #[test]
    fn detect_lang_reads_a_header_of_only_cpp_blocks_as_cpp() {
        let detect =
            |source: &str| detect_lang(camino::Utf8Path::new("calc.h"), source.as_bytes()).unwrap();
        let guarded =
            "#ifndef CALC_H\n#define CALC_H\nnamespace lib {\nint total(int value);\n}\n#endif\n";
        assert_eq!(detect(guarded), LangId::Cpp);
        let class = "#pragma once\n\nclass Rates {\npublic:\n    int convert(int value);\n};\n";
        assert_eq!(detect(class), LangId::Cpp);
        assert_eq!(detect("struct Pod { int namespace ; };\n"), LangId::C);
    }

    /// C として問題なく parse できる `.h` は C のまま扱う。
    #[test]
    fn detect_lang_keeps_plain_c_header_as_c() {
        let source = b"struct plain_c_header { int value; };\n";
        let lang = detect_lang(camino::Utf8Path::new("plain.h"), source).unwrap();
        assert_eq!(lang, LangId::C);
    }

    #[test]
    fn c_conditional_linkage_preserves_declarations_and_byte_positions() {
        use crate::engine::tree_walk::{Children, any_node};
        for guard in ["#ifdef __cplusplus", "#if defined(__cplusplus)"] {
            for newline in ["\n", "\r\n"] {
                let source = format!(
                    "/* 日本語 */\n#ifndef SAMPLE_H\n#define SAMPLE_H\n{guard}\nextern \"C\" {{\n#endif\nvoid sample_run(void);\nstatic inline int sample_value(int x) {{ return x; }}\n{guard}\n}}\n#endif\n#endif\n"
                ).replace('\n', newline);
                let (tree, lang) =
                    parse_file(Utf8Path::new("sample.h"), source.as_bytes()).unwrap();
                assert_eq!(lang, LangId::C);
                assert!(
                    !tree.root_node().has_error(),
                    "{guard}: {}",
                    tree.root_node().to_sexp()
                );
                let expected_byte = source.find("sample_run(void)").unwrap();
                assert!(any_node(tree.root_node(), Children::Named, |node| {
                    node.kind() == "function_declarator"
                        && node.start_byte() == expected_byte
                        && node.start_position() == tree_sitter::Point::new(6, 5)
                        && node.utf8_text(source.as_bytes()).ok() == Some("sample_run(void)")
                }));
                let symbols = crate::engine::symbols::extract_symbols(
                    tree.root_node(),
                    source.as_bytes(),
                    lang,
                )
                .unwrap();
                assert!(symbols.iter().any(|symbol| symbol.name == "sample_value"));
                // 本体なしプロトタイプを定義として採用しない既存仕様も保つ。
                assert!(!symbols.iter().any(|symbol| symbol.name == "sample_run"));
            }
        }
        // 範囲を使って再パースした後も、同じ Parser で次のファイル全体を読める。
        let tree = parse_source(b"int after(void) { return 42; }\n", LangId::C).unwrap();
        assert!(!tree.root_node().has_error());
        assert_eq!(tree.root_node().named_child(0).unwrap().start_byte(), 0);
    }

    #[test]
    fn c_conditional_linkage_keeps_real_errors_and_unproven_guards() {
        let source = "#ifdef __cplusplus\nextern \"C\" {\n#endif\nvoid sample_run(void);\n#ifdef __cplusplus\n}\n#endif\n";
        for broken in [
            source.replace("sample_run(void)", "sample_run( ;"),
            source.replace("__cplusplus", "OTHER_FEATURE"),
            source.replacen("#ifdef", "#ifndef", 1),
            source.replacen("#endif", "#else", 1),
            source.replacen("}\n#endif", "}\n", 1),
            source.replace("extern", "ex/* split */tern"),
            source.replace("\n#ifdef __cplusplus\n}\n", "\n#ifdef OTHER_FEATURE\n}\n"),
            source.replace("#ifdef __cplusplus", "#if defined__cplusplus"),
            format!("/* {source} */\nint broken(;\n"),
        ] {
            let tree = parse_source(broken.as_bytes(), LangId::C).unwrap();
            assert!(tree.root_node().has_error(), "{broken}");
        }
        let source = b"extern \"C\" { int ordinary(void) { return 1; } }\n";
        let tree = parse_source(source, LangId::C).unwrap();
        assert!(!tree.root_node().has_error());
        assert_eq!(
            tree.root_node().named_child(0).unwrap().kind(),
            "linkage_specification"
        );
    }

    #[test]
    fn c_conditional_linkage_preserves_guard_identifiers_with_multiple_wrappers() {
        use crate::engine::tree_walk::{Children, Walk, walk_preorder};
        let wrapper = |name: &str| {
            format!(
                "#ifdef __cplusplus /* guard */\n/* 包装 */ extern \"C\" {{\n/* begin */ # endif // begin\nint {name}(void) {{ return 1; }}\n#ifdef __cplusplus // guard\n}} /* end */\n#endif /* end */\n"
            )
        };
        let source = format!("{}{}", wrapper("first"), wrapper("second"));
        let tree = parse_source(source.as_bytes(), LangId::C).unwrap();
        assert!(
            !tree.root_node().has_error(),
            "{}",
            tree.root_node().to_sexp()
        );
        let mut guards = 0;
        let _: std::ops::ControlFlow<()> =
            walk_preorder(tree.root_node(), Children::Named, |node, _| {
                if node.kind() == "identifier"
                    && node.utf8_text(source.as_bytes()).ok() == Some("__cplusplus")
                {
                    guards += 1;
                }
                std::ops::ControlFlow::Continue(Walk::Descend)
            });
        assert_eq!(guards, 4);
        let symbols =
            crate::engine::symbols::extract_symbols(tree.root_node(), source.as_bytes(), LangId::C)
                .unwrap();
        assert_eq!(
            symbols
                .iter()
                .map(|symbol| symbol.name.as_str())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
    }

    /// 修正前の再帰版。反復版と数が一致することを確かめる参照実装 (浅い入力でだけ使う)。
    fn parse_error_score_recursive(node: tree_sitter::Node<'_>) -> usize {
        let mut score = usize::from(node.is_error() || node.is_missing());
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            score += parse_error_score_recursive(child);
        }
        score
    }

    /// 反復版の ERROR / MISSING の数は、C と C++ の両方の木で再帰版と一致する
    /// (C++ 判定は 2 つの数の大小で決まるので、両方の木で確かめる)。
    #[test]
    fn parse_error_score_matches_recursive_version() {
        let sources: &[&[u8]] = &[
            b"template <typename T> struct Base {};\nstruct E : public Base<E> {};\n",
            b"class A { public: int f(int x) { return x::y; } };\nint g( { return ;\n",
            b"namespace n { int x = (1 + ; }\nstruct S { int a; };\n",
            b"struct plain_c_header { int value; };\n",
        ];
        for source in sources {
            for lang_id in [LangId::C, LangId::Cpp] {
                let tree = parse_source(source, lang_id).unwrap();
                assert_eq!(
                    parse_error_score(tree.root_node()),
                    parse_error_score_recursive(tree.root_node()),
                    "{lang_id}: {}",
                    String::from_utf8_lossy(source)
                );
            }
        }
        // 対照: エラーを含む入力では 0 でない数を数えている
        let tree = parse_source(sources[1], LangId::C).unwrap();
        assert!(parse_error_score(tree.root_node()) > 0);
    }

    /// SourceBuf::Vec の Deref が正しくバイト列を返す
    #[test]
    fn source_buf_vec_deref() {
        let buf = SourceBuf::Vec(b"hello".to_vec());
        assert_eq!(buf.len(), 5);
        assert!(!buf.is_empty());
        assert_eq!(&*buf, b"hello");
    }

    /// SourceBuf の len/is_empty が空バッファで正しく動作する
    #[test]
    fn source_buf_mmap_len() {
        let buf = SourceBuf::Vec(Vec::new());
        assert_eq!(buf.len(), 0);
        assert!(buf.is_empty());
    }

    /// 存在しないファイルでエラーを返す
    #[test]
    fn read_file_nonexistent() {
        let result = read_file(camino::Utf8Path::new("/nonexistent/file.rs"));
        assert!(result.is_err());
    }

    /// 空ファイルで SourceBuf::Vec(empty) を返す
    #[test]
    fn read_file_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.rs");
        std::fs::write(&path, b"").unwrap();
        let utf8_path = camino::Utf8Path::from_path(&path).unwrap();
        let buf = read_file(utf8_path).unwrap();
        assert!(buf.is_empty());
        // Vec バリアントであることを確認
        assert!(matches!(buf, SourceBuf::Vec(v) if v.is_empty()));
    }
}
