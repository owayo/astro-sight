use std::cell::LazyCell;
use std::collections::{HashMap, HashSet};

use crate::engine::diff::{FileDiffLine, FileDiffLines, HunkBodyLine};
use crate::language::{LangId, normalize_identifier};
use crate::models::impact::{AffectedSymbol, SignatureChange};

/// diff 内の削除行(-)と追加行(+)から、affected シンボルの関数シグネチャ変更を検出する。
pub(crate) fn detect_signature_changes(
    diff_input: &str,
    file_path: &str,
    affected: &[AffectedSymbol],
    lang_id: LangId,
) -> Vec<SignatureChange> {
    let mut changes = Vec::new();
    let (removed_lines, added_lines) = collect_changed_line_texts(diff_input, file_path);
    let removed = LazyCell::new(|| SignatureLines::new(&removed_lines, lang_id));
    let added = LazyCell::new(|| SignatureLines::new(&added_lines, lang_id));

    for sym in affected {
        if sym.kind != "function" && sym.kind != "method" {
            continue;
        }

        let old_sig = removed
            .find(&sym.name)
            .map(|signature| normalize_signature_for_comparison(signature.to_owned(), lang_id));
        let new_sig = added
            .find(&sym.name)
            .map(|signature| normalize_signature_for_comparison(signature.to_owned(), lang_id));

        if let (Some(old), Some(new)) = (old_sig, new_sig)
            && old != new
        {
            changes.push(SignatureChange {
                name: sym.name.clone(),
                old_signature: old,
                new_signature: new,
            });
        }
    }

    changes
}

/// 宣言比較を含めて確定したシグネチャ差分のうち、追加された公開 type alias の
/// 透過的な展開だけで実体型が同じと証明できる Rust 関数名。
pub(crate) fn compatible_rust_alias_signature_names(
    diff_input: &str,
    file_path: &str,
    new_root: tree_sitter::Node<'_>,
    new_source: &[u8],
    affected: &[AffectedSymbol],
    signatures: &[SignatureChange],
) -> HashSet<String> {
    if signatures.is_empty() {
        return HashSet::new();
    }
    let Some(prepared) = crate::engine::rust_signature::RustTypeAliasEquivalence::prepare_new_tree(
        new_root, new_source,
    ) else {
        return HashSet::new();
    };
    let Some(old_source) =
        crate::engine::diff::reconstruct_old_source(diff_input, file_path, new_source)
    else {
        return HashSet::new();
    };
    let Some(context) = prepared.with_old_source(&old_source.source) else {
        return HashSet::new();
    };
    signatures
        .iter()
        .filter(|change| {
            affected
                .iter()
                .any(|symbol| symbol.name == change.name && symbol.kind == "function")
                && context.prove_function(&change.name)
        })
        .map(|change| change.name.clone())
        .collect()
}

/// 対象ファイルの削除行 (`-`) と追加行 (`+`) の本文を出現順に集める。
///
/// 同じファイルが diff に複数回現れる入力では、最後に現れた区間だけを使う
/// (`+++ b/<path>` のたびに集め直す、従来の `detect_signature_changes` と同じ規約)。
pub(crate) fn collect_changed_line_texts(
    diff_input: &str,
    file_path: &str,
) -> (Vec<String>, Vec<String>) {
    let mut removed_lines = Vec::new();
    let mut added_lines = Vec::new();

    for line in FileDiffLines::new(diff_input, file_path) {
        match line {
            FileDiffLine::Header => {
                removed_lines.clear();
                added_lines.clear();
            }
            FileDiffLine::Body(HunkBodyLine::Removed(c)) => removed_lines.push(c.to_string()),
            FileDiffLine::Body(HunkBodyLine::Added(c)) => added_lines.push(c.to_string()),
            FileDiffLine::Hunk(_)
            | FileDiffLine::Body(HunkBodyLine::Context(_) | HunkBodyLine::Metadata) => {}
        }
    }

    (removed_lines, added_lines)
}

fn normalize_signature_for_comparison(signature: String, lang_id: LangId) -> String {
    if lang_id == LangId::Rust {
        crate::engine::rust_signature::normalize_rust_signature_text(&signature)
            .unwrap_or(signature)
    } else {
        signature
    }
}

/// 変更行のうちシグネチャらしい行 (前後の空白を除いたもの) を、含む識別子で引く索引。
///
/// 関数ごとに全部の変更行を調べ直すと、1 つのファイルで変えた関数の数の 2 乗の時間がかかる。
pub(crate) struct SignatureLines {
    lang_id: LangId,
    lines: Vec<String>,
    by_identifier: HashMap<String, Vec<usize>>,
}

impl SignatureLines {
    pub(crate) fn new(lines: &[String], lang_id: LangId) -> Self {
        let lines: Vec<String> = lines
            .iter()
            .map(|line| line.trim())
            .filter(|line| is_signature_line(line))
            .map(str::to_owned)
            .collect();
        let mut by_identifier: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, line) in lines.iter().enumerate() {
            for identifier in identifiers(line, lang_id) {
                let found = by_identifier
                    .entry(normalize_identifier(lang_id, identifier).into_owned())
                    .or_default();
                if found.last() != Some(&index) {
                    found.push(index);
                }
            }
        }
        Self {
            lang_id,
            lines,
            by_identifier,
        }
    }

    /// 関数 `func_name` のシグネチャ行のうち最初のもの。Rust は宣言の名前を AST で照合する。
    pub(crate) fn find(&self, func_name: &str) -> Option<&str> {
        let rust_declared_name = func_name.rsplit("::").next().unwrap_or(func_name);
        let func_name = bare_symbol_name(func_name, self.lang_id);
        self.by_identifier
            .get(normalize_identifier(self.lang_id, func_name).as_ref())?
            .iter()
            .map(|&index| self.lines[index].as_str())
            .find(|line| {
                self.lang_id != LangId::Rust
                    || rust_signature_line_declares(line, rust_declared_name).unwrap_or(true)
            })
    }
}

#[cfg(test)]
fn find_signature_in_lines(lines: &[String], func_name: &str, lang_id: LangId) -> Option<String> {
    SignatureLines::new(lines, lang_id)
        .find(func_name)
        .map(str::to_owned)
}

/// 不完結なヘッダに空の本体を補い、引数・型・コメント内の名前との取り違えを防ぐ。
/// 解析不能な断片と複数宣言は証明せず、既存の保守的な行判定を維持する。
fn rust_signature_line_declares(line: &str, name: &str) -> Option<bool> {
    let mut source = line.as_bytes().to_vec();
    if line.ends_with('{') {
        source.extend_from_slice(b" }");
    } else if !line.ends_with([';', '}']) {
        source.extend_from_slice(b"\n{}");
    }
    let tree = crate::engine::parser::parse_source(&source, LangId::Rust).ok()?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    use crate::engine::tree_walk::{Children, Walk, walk_preorder};
    use std::ops::ControlFlow;
    let mut matches_name = None;
    let result = walk_preorder(root, Children::Named, |node, _| {
        if matches!(node.kind(), "function_item" | "function_signature_item") {
            if matches_name.is_some() {
                return ControlFlow::Break(());
            }
            let Some(declared) = node
                .child_by_field_name("name")
                .and_then(|node| node.utf8_text(&source).ok())
            else {
                return ControlFlow::Break(());
            };
            matches_name = Some(
                normalize_identifier(LangId::Rust, declared)
                    == normalize_identifier(LangId::Rust, name),
            );
        }
        ControlFlow::Continue(Walk::Descend)
    });
    result
        .is_continue()
        .then_some(matches_name.unwrap_or(false))
}

/// `Type::method` 形式の名前でも、シグネチャ行では末尾の識別子だけを照合する。
fn bare_symbol_name(symbol_name: &str, lang: LangId) -> &str {
    symbol_name
        .rsplit(|c: char| !is_identifier_char(c, lang))
        .find(|part| !part.is_empty())
        .unwrap_or(symbol_name)
}

/// 識別子を構成する文字か。JS/TS/TSX は `$` も識別子の文字 (`$config` / `config$`) なので、
/// 区切りとして扱うと `$config` が `config` に化けて一致しなくなる。
fn is_identifier_char(c: char, lang: LangId) -> bool {
    c == '_'
        || c.is_alphanumeric()
        || (c == '$' && matches!(lang, LangId::Javascript | LangId::Typescript | LangId::Tsx))
}

/// ヒューリスティック: 関数定義キーワードを含む行をシグネチャと判定する。
///
/// 言語固有キーワード ("fn ", "def " 等) はそのままマッチ（十分に特異的）。
/// 型キーワード ("void", "int" 等) と修飾子 ("public", "static" 等) は
/// `(` を含む行のみマッチ（関数定義は通常括弧を含むため）。
pub(crate) fn is_signature_line(line: &str) -> bool {
    // 言語固有の関数定義キーワード（十分に特異的なのでそのままマッチ）
    let lang_keywords = ["fn ", "def ", "function ", "func ", "fun "];
    if lang_keywords.iter().any(|kw| line.contains(kw)) {
        return true;
    }

    // Xojo: `Function X(...)`, `Sub X(...)`, `Event X(...)` で宣言する。
    // 言語仕様上 case-insensitive のため、行頭から 40 バイト範囲を ASCII case-insensitive で
    // 走査する (ホットパスのため中間 String を確保しない)。
    // Xojo の identifier は ASCII のみなので bytes 単位の比較で十分。
    let bytes = line.as_bytes();
    let head = &bytes[..bytes.len().min(40)];
    let xojo_keywords: [&[u8]; 3] = [b"function ", b"sub ", b"event "];
    if xojo_keywords
        .iter()
        .any(|kw| head.windows(kw.len()).any(|w| w.eq_ignore_ascii_case(kw)))
    {
        return true;
    }

    // 型キーワードと修飾子は `(` を含む行のみマッチ（関数定義の確度を上げる）
    let needs_paren_keywords = [
        "void ",
        "int ",
        "string ",
        "bool ",
        "public ",
        "private ",
        "protected ",
        "static ",
        "async ",
    ];
    line.contains('(') && needs_paren_keywords.iter().any(|kw| line.contains(kw))
}

/// 指定ファイルの diff 変更行(+/-)にシンボル名が出現するか確認する。
///
/// 全変更行にシンボル名が存在しない場合、変更はボディのみ
/// （例: 内部の JSX/ロジック変更）であり、呼び出し元に影響しない。
pub(crate) fn is_symbol_in_changed_lines(
    diff_input: &str,
    file_path: &str,
    symbol_name: &str,
    lang_id: LangId,
) -> bool {
    FileDiffLines::new(diff_input, file_path).any(|line| {
        matches!(
            line,
            FileDiffLine::Body(HunkBodyLine::Added(content) | HunkBodyLine::Removed(content))
                if line_has_identifier(content, symbol_name, lang_id)
        )
    })
}

/// 行を識別子境界 (非英数+アンダースコア以外) で分割し、`symbol` と一致する
/// トークンが含まれるか判定する。
///
/// `text_contains` 系の substring 判定だと汎用名 (`e` / `row` / `setting` 等) が
/// 長い識別子 (`PhoneEvent`, `arrow`, `mySetting` 等) の部分一致で常に true となり、
/// cross-file 影響分析の対象が爆発して impact Pass2 のメモリが線形に膨らんでいた。
/// 識別子境界で分割してから比較することで false-positive を排除する。
fn line_has_identifier(line: &str, symbol: &str, lang: LangId) -> bool {
    let target = normalize_identifier(lang, symbol);
    identifiers(line, lang).any(|tok| normalize_identifier(lang, tok).as_ref() == target.as_ref())
}

/// 行を識別子境界で分けたトークン。
fn identifiers(line: &str, lang: LangId) -> impl Iterator<Item = &str> {
    line.split(move |c: char| !is_identifier_char(c, lang))
        .filter(|s| !s.is_empty())
}

/// old/new signature のトップレベル引数の個数が同じかを返す。
/// どちらかの個数を数えられない (括弧が見つからない等) 場合は保守的に false
/// (= arity が変わった扱いで blocking 維持)。
pub(crate) fn same_top_level_arity(old_sig: &str, new_sig: &str) -> bool {
    match (
        top_level_param_count(old_sig),
        top_level_param_count(new_sig),
    ) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// signature 文字列の最初の `(...)` 内トップレベル引数個数を数える。
/// generics / ネスト括弧のカンマは深さ追跡で除外する (`fn f(a: HashMap<K, V>)` は 1)。
fn top_level_param_count(sig: &str) -> Option<usize> {
    let open = sig.find('(')?;
    let mut depth = 0usize;
    let mut count = 0usize;
    let mut has_any = false;
    for ch in sig[open..].chars() {
        match ch {
            '(' | '<' | '[' | '{' => depth += 1,
            ')' | '>' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break;
                }
            }
            ',' if depth == 1 => count += 1,
            c if !c.is_whitespace() && depth >= 1 => has_any = true,
            _ => {}
        }
    }
    Some(if has_any { count + 1 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    // 関数定義キーワードを含む行はシグネチャ行と判定される
    #[test]
    fn is_signature_line_detects_fn() {
        assert!(is_signature_line(
            "    pub fn process_data(x: i32) -> bool {"
        ));
        assert!(is_signature_line("def handle_request(self):"));
        assert!(is_signature_line("function calculate() {"));
    }

    #[test]
    fn rust_signature_lines_match_the_declared_function_name() {
        for line in [
            "fn apply(text: &str) -> u8 {",
            "fn apply(value: text) -> u8 {",
            "fn apply(value: u8) -> text {",
            "fn apply(callback: fn(text: &str)) -> u8 {",
            "#[doc = \"fn text\"] fn apply(text: &str) -> u8 {",
            "/* fn text() */ fn apply(text: &str) -> u8 {",
            "impl S { fn apply(text: &str) -> u8 {} }",
        ] {
            let lines = vec![line.to_owned()];
            assert!(
                find_signature_in_lines(&lines, "text", LangId::Rust).is_none(),
                "{line}"
            );
            assert!(
                find_signature_in_lines(&lines, "apply", LangId::Rust).is_some(),
                "{line}"
            );
        }
        for name in ["text", "r#text"] {
            let line = "pub const fn r#text(text: u8) -> u8 {".to_owned();
            assert_eq!(
                find_signature_in_lines(std::slice::from_ref(&line), name, LangId::Rust),
                Some(line)
            );
        }
    }

    /// 識別子で引く索引は、名前ごとに変更行を順に調べたときの最初の行を返す (数字は行の番号)。
    #[test]
    fn signature_lines_return_the_first_match_for_each_name() {
        for (lang, source, expected) in [
            (
                LangId::Rust,
                "    let apply = 1;\nfn other(apply: u8) {\n  pub fn apply(text: u8) {\n\
                 fn apply(text: u8, more: u8) {\nfn r#match() {\nfn broken(\n",
                vec![
                    ("apply", Some(2)),
                    ("S::apply", Some(2)),
                    ("other", Some(1)),
                    ("text", None),
                    ("match", Some(4)),
                    ("r#match", Some(4)),
                    ("broken", Some(5)),
                    ("missing", None),
                ],
            ),
            (
                LangId::Javascript,
                "  fmt(value);\nfunction $fmt(value) {\nfunction fmt(value, $fmt) {\n",
                vec![("$fmt", Some(1)), ("fmt", Some(2)), ("value", Some(1))],
            ),
            (
                LangId::Python,
                "convert(1)\ndef convert_all(convert):\n    def convert(self, a):\n",
                vec![
                    ("convert", Some(1)),
                    ("Rates.convert", Some(1)),
                    ("convert_all", Some(1)),
                    ("self", Some(2)),
                    ("missing", None),
                ],
            ),
            (
                LangId::Xojo,
                "Sub DoThing(value As Integer)\nFunction dothing() As Integer\n",
                vec![
                    ("DOTHING", Some(0)),
                    ("integer", Some(0)),
                    ("missing", None),
                ],
            ),
        ] {
            let lines: Vec<String> = source.lines().map(str::to_owned).collect();
            let index = SignatureLines::new(&lines, lang);
            for (name, line) in expected {
                assert_eq!(
                    index.find(name),
                    line.map(|line: usize| lines[line].trim()),
                    "{lang:?}: {name}"
                );
            }
        }
    }

    #[test]
    fn rust_signature_lines_keep_complete_raw_and_qualified_unicode_names() {
        for name in ["e\u{301}", "é"] {
            for declared in [name.to_owned(), format!("r#{name}")] {
                let line = format!("pub fn {declared}(&self, value: u8) {{");
                for target in [
                    name.to_owned(),
                    format!("r#{name}"),
                    format!("S::{name}"),
                    format!("S::r#{name}"),
                    format!("<S as Trait>::{name}"),
                ] {
                    assert_eq!(
                        find_signature_in_lines(std::slice::from_ref(&line), &target, LangId::Rust),
                        Some(line.clone()),
                        "{declared}: {target}"
                    );
                }
            }
        }
        let lines = vec!["pub fn e\u{301}(&self) {".to_owned()];
        assert!(find_signature_in_lines(&lines, "e", LangId::Rust).is_none());
        let parameter = vec!["pub fn apply(e\u{301}: u8) {".to_owned()];
        assert!(find_signature_in_lines(&parameter, "e\u{301}", LangId::Rust).is_none());
    }

    /// detect_signature_changes は hunk 本体先頭の `+++ b/x` (追加行コンテンツ) で
    /// in_file を誤切替せず、後続の signature 変更を取りこぼさない (FN 回帰防止)。
    #[test]
    fn detect_signature_changes_body_line_looks_like_header() {
        // hunk old=1,new=2。本体先頭に `+++ b/x`、その後に foo の signature 変更。
        let diff = "--- a/lib.rs\n+++ b/lib.rs\n@@ -1,1 +1,2 @@\n+++ b/x\n-fn foo(a: i32) {}\n+fn foo(a: i32, b: i32) {}\n";
        let affected = vec![AffectedSymbol {
            qualified_name: None,
            change_evidence: None,
            name: "foo".to_string(),
            kind: "function".to_string(),
            change_type: "modified".to_string(),
        }];
        let changes = detect_signature_changes(diff, "lib.rs", &affected, LangId::Rust);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].name, "foo");
    }

    /// is_symbol_in_changed_lines も hunk 本体の `+++ b/x` を追加行として扱い、
    /// in_file を誤切替せず、本体先頭以降の参照を取りこぼさない。
    #[test]
    fn is_symbol_in_changed_lines_body_line_looks_like_header() {
        let diff = "--- a/lib.rs\n+++ b/lib.rs\n@@ -1,1 +1,2 @@\n+++ b/x\n-let v = bar;\n+let v = bar();\n";
        assert!(is_symbol_in_changed_lines(
            diff,
            "lib.rs",
            "bar",
            LangId::Rust
        ));
    }

    // Xojo の Function/Sub/Event 宣言は case-insensitive に判定される
    #[test]
    fn is_signature_line_xojo_keywords() {
        assert!(is_signature_line(
            "\t\tFunction Greet(name as String = \"\") As String"
        ));
        assert!(is_signature_line("\tSub DoThing(value as Integer)"));
        assert!(is_signature_line("    Event Triggered(code as Integer)"));
        // 大文字混在でも OK
        assert!(is_signature_line(
            "  FUNCTION Compute(x as Double) as Double"
        ));
    }

    // Xojo キーワードを後段 (40 バイト位置以降) に含む通常コード行は誤検出しない
    // (バイト先頭 40 バイトに ASCII 大小無視で完全一致するキーワードがある場合のみ true)
    #[test]
    fn is_signature_line_xojo_keyword_not_at_head_is_rejected() {
        // 41 文字目以降にキーワードが現れる行は signature ではない
        let leading = " ".repeat(41);
        let line = format!("{leading}Function NotASig() As Integer");
        assert!(!is_signature_line(&line));
        // 行頭が `i` で始まる通常代入は誤検出しない (Xojo `i` ではない)
        assert!(!is_signature_line("    items = function_call()"));
    }

    // 通常のコード行はシグネチャ行と判定されない
    #[test]
    fn is_signature_line_rejects_normal_code() {
        assert!(!is_signature_line("    let x = 42;"));
        assert!(!is_signature_line("    x += 1"));
    }

    // 修飾子のみの行（括弧なし）はシグネチャ行と判定されない
    #[test]
    fn is_signature_line_modifier_without_paren() {
        assert!(!is_signature_line("    public class Foo {"));
        assert!(!is_signature_line("    static final int X = 1;"));
        assert!(!is_signature_line("    async { task.await }"));
    }

    // 修飾子 + 括弧を含む行はシグネチャ行と判定される
    #[test]
    fn is_signature_line_modifier_with_paren() {
        assert!(is_signature_line("    public void doSomething(int x) {"));
        assert!(is_signature_line("    static int compute(float y) {"));
        assert!(is_signature_line("    async fetchData(url: string) {"));
    }

    // 型キーワード + 括弧を含む行はシグネチャ行と判定される
    #[test]
    fn is_signature_line_type_with_paren() {
        assert!(is_signature_line("    void process(int x) {"));
        assert!(is_signature_line("    int calculate(float y) {"));
        assert!(is_signature_line("    bool validate(string s) {"));
    }

    // 型キーワードのみで括弧なしの行はシグネチャ行と判定されない
    #[test]
    fn is_signature_line_type_without_paren() {
        assert!(!is_signature_line("    void* ptr = nullptr;"));
        assert!(!is_signature_line("    int count = 0;"));
        assert!(!is_signature_line("    bool flag = true;"));
    }

    // 変更行にシンボル名が含まれる場合 true を返す
    #[test]
    fn is_symbol_in_changed_lines_present() {
        let diff = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,3 @@\n-fn old_func() {}\n+fn new_func() {}";
        assert!(is_symbol_in_changed_lines(
            diff,
            "src/lib.rs",
            "old_func",
            LangId::Rust
        ));
        assert!(is_symbol_in_changed_lines(
            diff,
            "src/lib.rs",
            "new_func",
            LangId::Rust
        ));
    }

    /// JS/TS/TSX では `$` も識別子の文字。行を英数字と `_` 以外で分けると `$config` が
    /// `config` という語になり、`$config` の変更行に名前が無いと判定していた。
    #[test]
    fn js_ts_dollar_is_part_of_identifier() {
        let diff = "--- a/src/config.ts\n+++ b/src/config.ts\n@@ -1 +1 @@\n-export const $config = { a: 1, b: 2 };\n+export const $config = { a: 1 };\n";
        let trailing = "--- a/src/config.ts\n+++ b/src/config.ts\n@@ -1 +1 @@\n-export const config$ = 1;\n+export const config$ = 2;\n";
        let template = "--- a/src/config.ts\n+++ b/src/config.ts\n@@ -1 +1 @@\n-const s = `${config}`;\n+const s = `${config}!`;\n";
        for lang in [LangId::Javascript, LangId::Typescript, LangId::Tsx] {
            assert!(is_symbol_in_changed_lines(
                diff,
                "src/config.ts",
                "$config",
                lang
            ));
            assert!(is_symbol_in_changed_lines(
                trailing,
                "src/config.ts",
                "config$",
                lang
            ));
            // `$` を含む別の識別子の一部とは一致させない。
            assert!(!is_symbol_in_changed_lines(
                diff,
                "src/config.ts",
                "config",
                lang
            ));
            assert!(!is_symbol_in_changed_lines(
                trailing,
                "src/config.ts",
                "config",
                lang
            ));
            // 対照: テンプレートリテラルの `${config}` は従来どおり `config` に一致する。
            assert!(is_symbol_in_changed_lines(
                template,
                "src/config.ts",
                "config",
                lang
            ));
            // シグネチャ行の照合も `$` を含む名前で行う。
            let lines = vec!["function $fmt(a, b) {".to_string()];
            assert!(find_signature_in_lines(&lines, "$fmt", lang).is_some());
            assert!(find_signature_in_lines(&lines, "fmt", lang).is_none());
        }
        // 対照: JS/TS 以外は従来どおり `$` を区切りとして扱う (PHP の `$format` は `format`)。
        let php = "--- a/a.php\n+++ b/a.php\n@@ -1 +1 @@\n-$format = 1;\n+$format = 2;\n";
        assert!(is_symbol_in_changed_lines(
            php,
            "a.php",
            "format",
            LangId::Php
        ));
    }

    // 変更行にシンボル名が含まれない場合 false を返す
    #[test]
    fn is_symbol_in_changed_lines_absent() {
        let diff = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,3 @@\n-fn old_func() {}\n+fn new_func() {}";
        assert!(!is_symbol_in_changed_lines(
            diff,
            "src/lib.rs",
            "other_func",
            LangId::Rust
        ));
    }

    // 定義行でシンボル名が `.` の直後に来る形 (Ruby の特異メソッド `def self.create`) でも
    // シグネチャ変更を検出する。`line_has_identifier` に「`.` 直後はプロパティ位置なので
    // 不採用」という規則を入れると、`def self.create(a)` → `def self.create(a, b)` の
    // 必須引数追加 (破壊的変更) が完全に無検出になる。プロパティ位置の除外は共有ヘルパーでは
    // なく呼び出し元限定で行う必要がある (Issue 2026-07-27-namespace-object-impact-granularity
    // の実装検討で踏んだ検出漏れの回帰防止)
    #[test]
    fn ruby_singleton_method_signature_change_is_detected() {
        let diff = "\
--- a/svc.rb
+++ b/svc.rb
@@ -1,5 +1,5 @@
 class Svc
-  def self.create(a)
+  def self.create(a, b)
     a
   end
 end";
        assert!(
            is_symbol_in_changed_lines(diff, "svc.rb", "create", LangId::Ruby),
            "`def self.create` の変更行はシンボル `create` の変更として扱う"
        );
        let affected = vec![AffectedSymbol {
            qualified_name: None,
            change_evidence: None,
            name: "create".to_string(),
            kind: "method".to_string(),
            change_type: "modified".to_string(),
        }];
        let changes = detect_signature_changes(diff, "svc.rb", &affected, LangId::Ruby);
        assert_eq!(changes.len(), 1, "必須引数追加を検出すべき");
        assert!(changes[0].old_signature.contains("create(a)"));
        assert!(changes[0].new_signature.contains("create(a, b)"));
    }

    // detect_signature_changes がシグネチャ変更を正しく検出する
    #[test]
    fn detect_signature_changes_detects_change() {
        let diff = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
-pub fn greet() -> String {
+pub fn greet(name: &str) -> String {
     \"hello\".to_string()
 }";
        let affected = vec![AffectedSymbol {
            qualified_name: None,
            change_evidence: None,
            name: "greet".to_string(),
            kind: "function".to_string(),
            change_type: "modified".to_string(),
        }];
        let changes = detect_signature_changes(diff, "src/lib.rs", &affected, LangId::Rust);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].name, "greet");
        assert!(changes[0].old_signature.contains("greet()"));
        assert!(changes[0].new_signature.contains("greet(name: &str)"));
    }

    // シグネチャが同一の場合は変更として報告しない
    #[test]
    fn detect_signature_changes_ignores_same_sig() {
        let diff = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
-fn greet() {
+fn greet() {
     // 変更はボディのみ
 }";
        let affected = vec![AffectedSymbol {
            qualified_name: None,
            change_evidence: None,
            name: "greet".to_string(),
            kind: "function".to_string(),
            change_type: "modified".to_string(),
        }];
        let changes = detect_signature_changes(diff, "src/lib.rs", &affected, LangId::Rust);
        assert!(changes.is_empty());
    }

    // 対象名を prefix に持つ別関数の変更はシグネチャ変更として扱わない
    #[test]
    fn detect_signature_changes_ignores_prefix_function_names() {
        let diff = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
-fn detect_api_changes_skips_module_declaration() {
+fn detect_api_changes_modified_includes_multiline_signature_change() {
 }";
        let affected = vec![AffectedSymbol {
            qualified_name: None,
            change_evidence: None,
            name: "detect_api_changes".to_string(),
            kind: "function".to_string(),
            change_type: "modified".to_string(),
        }];
        let changes = detect_signature_changes(diff, "src/lib.rs", &affected, LangId::Rust);
        assert!(
            changes.is_empty(),
            "prefix が一致するだけの別関数を detect_api_changes のシグネチャ変更として扱わない"
        );
    }

    // 非関数シンボル（struct 等）はスキップされる
    #[test]
    fn detect_signature_changes_skips_non_function() {
        let diff = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
-struct Foo { x: i32 }
+struct Foo { x: i32, y: i32 }";
        let affected = vec![AffectedSymbol {
            qualified_name: None,
            change_evidence: None,
            name: "Foo".to_string(),
            kind: "struct".to_string(),
            change_type: "modified".to_string(),
        }];
        let changes = detect_signature_changes(diff, "src/lib.rs", &affected, LangId::Rust);
        assert!(changes.is_empty());
    }

    // 異なるファイルの diff は無視される
    #[test]
    fn detect_signature_changes_wrong_file() {
        let diff = "\
--- a/src/other.rs
+++ b/src/other.rs
@@ -1,3 +1,3 @@
-fn greet() {
+fn greet(x: i32) {";
        let affected = vec![AffectedSymbol {
            qualified_name: None,
            change_evidence: None,
            name: "greet".to_string(),
            kind: "function".to_string(),
            change_type: "modified".to_string(),
        }];
        let changes = detect_signature_changes(diff, "src/lib.rs", &affected, LangId::Rust);
        assert!(changes.is_empty());
    }

    /// 削除ファイル (`+++ /dev/null`) の本文行を、直前ファイルの解析結果へ混入させないこと。
    ///
    /// 旧実装は `in_file` を `+++ b/` 一致時にしか更新しなかったため、削除ファイルの新側
    /// ヘッダ (`+++ /dev/null`) がどちらの分岐にも当たらず、`in_file` が直前ファイルの
    /// `true` のまま残っていた。同じ責務の state machine は `diff.rs` が `--- ` と未認識の
    /// `+++ ` でリセットしており、`signature.rs` の 2 箇所だけが欠落していた。
    ///
    /// 影響は 2 経路。(a) `is_symbol_in_changed_lines` が真を返し、body-only 変更の
    /// cross-file skip が突破されて blocking な "Unresolved impacts found" へ昇格する。
    /// (b) `detect_signature_changes` が削除ファイルの `-` 行を old signature として拾い、
    /// 対象ファイルに存在しない偽のシグネチャ変更を報告する。
    /// どちらもモジュール移動リファクタで日常的に成立する。
    #[test]
    fn detect_signature_changes_ignores_deleted_file_body() {
        let deleted_block = "\
--- a/src/gone.rs
+++ /dev/null
@@ -1,3 +0,0 @@
-fn greet(x: i32) {
-    moved();
-}";
        let affected = vec![AffectedSymbol {
            qualified_name: None,
            change_evidence: None,
            name: "greet".to_string(),
            kind: "function".to_string(),
            change_type: "modified".to_string(),
        }];

        // (a) 対象ファイルは本体のみ変更 (+/- 行に `greet` は出ない)。
        let body_only = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
 fn greet() {
-    body_before();
+    body_after();
 }";
        // (b) 対象ファイルは `greet` を新規追加 (`-` 側に signature が無い)。
        let pure_add = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,0 +1,3 @@
+fn greet(name: &str) {
+    body();
+}";

        // 削除ファイルが対象ファイルの前後どちらに来ても成立すること。
        for (label, target) in [("pure-add", pure_add), ("body-only", body_only)] {
            for (order, diff) in [
                ("対象 → 削除", format!("{target}\n{deleted_block}")),
                ("削除 → 対象", format!("{deleted_block}\n{target}")),
            ] {
                let changes =
                    detect_signature_changes(&diff, "src/lib.rs", &affected, LangId::Rust);
                assert!(
                    changes.is_empty(),
                    "{label}/{order}: 削除ファイルの `-` 行を対象ファイルの signature 変更にしないこと: {changes:?}"
                );
                assert!(
                    !is_symbol_in_changed_lines(&diff, "src/lib.rs", "moved", LangId::Rust),
                    "{label}/{order}: 削除ファイル本文だけに出る識別子を対象ファイルの変更行に数えないこと"
                );
            }
        }

        // 対照 1: 対象ファイル自身の signature 変更は引き続き検出する。
        let real_change = format!(
            "{}\n{}",
            "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
-fn greet() {
+fn greet(name: &str) {
     body();
 }",
            deleted_block
        );
        let changes = detect_signature_changes(&real_change, "src/lib.rs", &affected, LangId::Rust);
        assert_eq!(
            changes.len(),
            1,
            "対象ファイル自身の signature 変更は引き続き検出すること: {changes:?}"
        );
        assert!(changes[0].old_signature.contains("greet()"));
        assert!(changes[0].new_signature.contains("greet(name: &str)"));

        // 対照 2: 対象ファイル自身の変更行に出る識別子は引き続き真を返す。
        assert!(
            is_symbol_in_changed_lines(
                &format!("{body_only}\n{deleted_block}"),
                "src/lib.rs",
                "body_after",
                LangId::Rust
            ),
            "対象ファイル自身の変更行にある識別子は引き続き数えること"
        );
    }

    /// 空白を含むパスでは git がヘッダ行末に TAB を付ける (`+++ b/src/my util.ts\t`)。
    /// TAB ごとパスとして比べると対象ファイルの変更行が 1 行も読まれず、シグネチャ変更も
    /// 「名前が変更行に出る」判定も落ちていた。
    #[test]
    fn signature_detection_reads_header_paths_with_git_tab_suffix() {
        let diff = "--- a/src/my util.ts\t\n+++ b/src/my util.ts\t\n@@ -1,3 +1,3 @@\n-export function helper(a: number): number {\n+export function helper(a: number, b: number): number {\n   return a;\n }\n";
        let affected = vec![AffectedSymbol {
            qualified_name: None,
            change_evidence: None,
            name: "helper".to_string(),
            kind: "function".to_string(),
            change_type: "modified".to_string(),
        }];
        let changes =
            detect_signature_changes(diff, "src/my util.ts", &affected, LangId::Typescript);
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert!(is_symbol_in_changed_lines(
            diff,
            "src/my util.ts",
            "helper",
            LangId::Typescript
        ));
        // 対照: 別ファイルの変更は拾わない。
        assert!(!is_symbol_in_changed_lines(
            diff,
            "src/my",
            "helper",
            LangId::Typescript
        ));
    }

    /// arity 比較: generics / ネスト括弧内のカンマはトップレベル引数として数えない。
    #[test]
    fn same_top_level_arity_ignores_nested_commas() {
        // 型のみ変更 (arity 1 のまま)
        assert!(same_top_level_arity(
            "pub fn my_system(r: Res<u32>)",
            "pub fn my_system(r: Option<Res<u32>>)"
        ));
        // generics 内カンマは数えない
        assert!(same_top_level_arity(
            "fn f(a: HashMap<K, V>)",
            "fn f(a: BTreeMap<K, V>)"
        ));
        // 引数追加 (arity 1 → 2) は不一致
        assert!(!same_top_level_arity(
            "fn f(a: u32)",
            "fn f(a: u32, b: bool)"
        ));
        // 引数なし ↔ あり
        assert!(!same_top_level_arity("fn f()", "fn f(a: u32)"));
        assert!(same_top_level_arity("fn f()", "fn f()"));
        // ネスト fn 型 / 戻り値の `->` に惑わされない
        assert!(same_top_level_arity(
            "fn f(cb: fn(u32) -> bool) -> Vec<u8>",
            "fn f(cb: fn(i64) -> bool) -> Vec<u8>"
        ));
        // 括弧が無い signature は保守的に不一致 (blocking 維持)
        assert!(!same_top_level_arity("const X: u32", "const X: u64"));
    }

    /// シグネチャ比較用の変更行は、同じファイルの最後の区間だけを使う (最後の区間が空でも集め直す)。
    /// 識別子の出現は全区間から探す。削除ファイル (`+++ /dev/null`) の行は直前の対象に混ぜない。
    #[test]
    fn changed_line_texts_use_the_last_section_but_identifier_search_uses_all() {
        let reappearing = concat!(
            "--- a/a.rs\n",
            "+++ b/a.rs\n",
            "@@ -1 +1 @@\n",
            "-fn a() {}\n",
            "+fn a(x: u8) {}\n",
            "--- a/a.rs\n",
            "+++ b/a.rs\n",
        );
        assert_eq!(
            collect_changed_line_texts(reappearing, "a.rs"),
            (Vec::<String>::new(), Vec::<String>::new())
        );
        assert!(is_symbol_in_changed_lines(
            reappearing,
            "a.rs",
            "a",
            LangId::Rust
        ));

        let with_deleted_file = concat!(
            "--- a/a.rs\n",
            "+++ b/a.rs\n",
            "@@ -1 +1 @@\n",
            "-fn a() {}\n",
            "+fn a(x: u8) {}\n",
            "--- a/gone.rs\n",
            "+++ /dev/null\n",
            "@@ -1 +0,0 @@\n",
            "-fn gone() {}\n",
        );
        assert_eq!(
            collect_changed_line_texts(with_deleted_file, "a.rs"),
            (
                vec!["fn a() {}".to_string()],
                vec!["fn a(x: u8) {}".to_string()]
            )
        );
        assert!(!is_symbol_in_changed_lines(
            with_deleted_file,
            "a.rs",
            "gone",
            LangId::Rust
        ));

        // CRLF の `\r` は落とし、改行の無い末尾の `\r` は残す (`str::lines` と同じ)。
        let trailing_cr = "--- a/r.rs\n+++ b/r.rs\n@@ -1 +1 @@\n-old\r\n+new\r";
        assert_eq!(
            collect_changed_line_texts(trailing_cr, "r.rs"),
            (vec!["old".to_string()], vec!["new\r".to_string()])
        );
    }
}
