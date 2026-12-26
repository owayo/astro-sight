//! API シグネチャの抽出と正規化。言語別の binding shape と Tauri / TypeScript の正規化を含む。

use super::signature_tokens::{SigTokens, destructured_pattern_text, signature_tokens_in_range};
use super::*;

/// シンボルの種類に応じた API シグネチャを抽出する。
/// 関数/メソッド → 宣言行、struct/enum/trait/interface/class → 1 行にした見出し (`type_contract`)。
///
/// 本体（メソッド本体や private フィールド）の変更でクラス全体の API 変更として
/// 再検出されるのを避けるため、メンバーの集約はしない。メソッドの変更は method シンボル単独で、値を持つ
/// メンバーと列挙子の変更は、残った利用の影響 (`impact::removed::fields`) として検出される。
/// Rust と TypeScript は、公開のメンバーもシグネチャに並べる。
///
/// function / method の場合は tree-sitter ノードで「宣言開始から body 直前まで」を
/// 抽出し、whitespace を正規化して signature とする。これにより `where` 句や複数行
/// generics で先頭行が同一でも引数列が変わったケース (Issue
/// 2026-05-14-rename-and-multiline-signature) を検出できる。
/// 関数/メソッドノードの body 開始 byte を返す。tree-sitter の "body" フィールドを優先し、
/// 取得できない grammar (tree-sitter-kotlin 0.3.5 の `function_declaration` は
/// `fields: []` でフィールド名を持たず、body は `function_body` 型の直接子) では直接の
/// named child から既知の body ノード kind を fallback で探す。body を持たない宣言
/// (Swift protocol requirement / Rust trait fn / Kotlin abstract fun) では None を返し、
/// 呼び出し側が `end_byte()` (= 宣言全体 = 署名のみ) に倒す。
/// これを入れないと body フィールドを持たない言語で「関数全体」が署名になり、
/// body のみ変更が api.mod に誤検出される (Kotlin body-only 変更の false positive 対策)。
pub(crate) fn function_body_start_byte(node: tree_sitter::Node<'_>) -> Option<usize> {
    if let Some(body) = node.child_by_field_name("body") {
        return Some(body.start_byte());
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find(|child| {
            matches!(
                child.kind(),
                "function_body" | "block" | "statement_block" | "compound_statement"
            )
        })
        .map(|child| child.start_byte())
}

/// 1 つのファイルの宣言の signature を続けて作るときに共有する材料。ほかの構文木には使わない。
pub(crate) struct SignatureFile<'a> {
    lines: &'a [&'a str],
    overloads: super::ts_class_api::OverloadIndex,
}

impl<'a> SignatureFile<'a> {
    pub(crate) fn new(lines: &'a [&'a str]) -> Self {
        Self {
            lines,
            overloads: Default::default(),
        }
    }
}

/// body が無い (interface method / abstract 等) や node 取得失敗時は先頭行を fallback。
pub(crate) fn extract_api_signature(
    sym: &crate::models::symbol::Symbol,
    root: tree_sitter::Node<'_>,
    source: &[u8],
    file: &SignatureFile<'_>,
    lang_id: crate::language::LangId,
) -> String {
    extract_api_signature_with_original(sym, root, source, file, lang_id, None)
}

/// [`extract_api_signature`] で、`root`・`source` が TS の `stripInternal` を当てたファイルなら、
/// 当てる前のファイルを `original` に渡す (enum のメンバーの値は消える前の宣言から求める)。
pub(crate) fn extract_api_signature_with_original(
    sym: &crate::models::symbol::Symbol,
    root: tree_sitter::Node<'_>,
    source: &[u8],
    file: &SignatureFile<'_>,
    lang_id: crate::language::LangId,
    original: Option<(tree_sitter::Node<'_>, &[u8])>,
) -> String {
    use crate::models::symbol::SymbolKind;
    let typescript = matches!(
        lang_id,
        crate::language::LangId::Typescript | crate::language::LangId::Tsx
    );
    if lang_id == crate::language::LangId::Java
        && let Some(signature) = crate::engine::symbols::java_type_header(root, source, sym)
    {
        return signature;
    }
    // TypeScript のクラスと enum は、宣言ファイルに出る公開の形 (クラスのフィールド・アクセサ・
    // コンストラクタなど、enum のメンバーと値) を signature にする (Issue #286)。
    if typescript
        && sym.kind == SymbolKind::Class
        && let Some(signature) = super::ts_class_api::class_signature(sym, root, source)
    {
        return signature;
    }
    if typescript
        && sym.kind == SymbolKind::Enum
        && let Some(signature) = super::ts_class_api::enum_signature(sym, root, source, original)
    {
        return signature;
    }
    if matches!(
        lang_id,
        crate::language::LangId::Typescript | crate::language::LangId::Tsx
    ) && matches!(
        sym.kind,
        SymbolKind::Type | SymbolKind::Trait | SymbolKind::Interface
    ) && let Some(signature) =
        super::ts_signature::type_members::declaration_signature(sym, root, source)
    {
        return signature;
    }
    // Rust の構造体は、先頭行ではなく公開の形 (公開フィールドと、外から構築できるか) を
    // signature にする。フィールドの変更が API 差分に現れるようにする (Issue #270)。
    if lang_id == crate::language::LangId::Rust
        && sym.kind == SymbolKind::Struct
        && let Some(signature) = super::rust_struct_api::struct_signature(sym, root, source)
    {
        return signature;
    }
    // Rust の enum も、variant とそのフィールド・discriminant・`#[non_exhaustive]`・`#[repr]` の
    // 公開の形を signature にする (Issue #276)。
    if lang_id == crate::language::LangId::Rust
        && sym.kind == SymbolKind::Enum
        && let Some(signature) = super::rust_enum_api::enum_signature(sym, root, source)
    {
        return signature;
    }
    // Rust の union も、公開フィールドと `#[repr]` の公開の形を signature にする (Issue #277)。
    if lang_id == crate::language::LangId::Rust
        && sym.kind == SymbolKind::Union
        && let Some(signature) = super::rust_union_api::union_signature(sym, root, source)
    {
        return signature;
    }
    if matches!(sym.kind, SymbolKind::Function | SymbolKind::Method) {
        let start = tree_sitter::Point {
            row: sym.range.start.line,
            column: sym.range.start.column,
        };
        let end = tree_sitter::Point {
            row: sym.range.end.line,
            column: sym.range.end.column,
        };
        if let Some(node) = root.descendant_for_point_range(start, end) {
            // lambda は式本体も値の契約に含める。文字列内部の空白は保持し、
            // def との置換はメタデータも変わるため互換変更へ降格しない。
            if lang_id == crate::language::LangId::Python
                && crate::engine::python_callable::lambda_binding_name(node).is_some()
            {
                return crate::engine::python_signature::normalize_signature_range(
                    node,
                    source,
                    node.byte_range(),
                )
                .unwrap_or_else(|| node.utf8_text(source).unwrap_or("").to_owned());
            }
            if let Some(signature) = bound_function_signature(node, source, lang_id) {
                return signature;
            }
            let mut cur = node;
            loop {
                match cur.kind() {
                    "function_item"
                    | "function_declaration"
                    | "generator_function_declaration"
                    | "function_definition"
                    | "method_declaration"
                    | "constructor_declaration"
                    | "method_definition"
                    | "function_signature_item"
                    // TypeScript の `declare function`。
                    | "function_signature"
                    // Swift protocol requirement (body なしの宣言)。複数行 requirement でも
                    // 先頭行 fallback でなく AST から signature 全体を抽出する (codex 指摘)。
                    | "protocol_function_declaration" => {
                        // TypeScript の関数・メソッドにオーバーロードの宣言があれば、宣言ファイルに
                        // 出るのはそちらで、実装の宣言は出ない (Issue #286)。
                        if typescript
                            && matches!(cur.kind(), "function_declaration" | "method_definition")
                        {
                            let overloads = file.overloads.declarations(cur, source);
                            if !overloads.is_empty()
                                && let Some(signature) =
                                    super::ts_class_api::overloads_signature(&overloads, source)
                            {
                                return signature;
                            }
                        }
                        let s = cur.start_byte();
                        let e =
                            function_body_start_byte(cur).unwrap_or_else(|| cur.end_byte());
                        if lang_id == crate::language::LangId::Rust
                            && let Some(block) = crate::engine::rust_signature::foreign::Block::for_function(cur, source)
                            && let Some(signature) = block.signature(cur)
                        {
                            return signature;
                        }
                        // 分割代入の引数は、型注釈がないと束縛の形から公開型が決まる。
                        if matches!(
                            lang_id,
                            crate::language::LangId::Typescript | crate::language::LangId::Tsx
                        ) {
                            return normalize_typescript_destructure_signature(cur, source, s, e);
                        }
                        // Tauri command (`#[tauri::command]` / `#[command]`) の自動注入型引数
                        // (AppHandle / State / Window 等) は実行時に Tauri が注入し JS 側 invoke()
                        // の引数には現れないため、signature 比較から除外する
                        // (Issue 2026-05-29-swift-sidecar-api-mod パターンB)。
                        if lang_id == crate::language::LangId::Rust
                            && let Some(sig) =
                                normalize_rust_tauri_command_signature(cur, source, s, e)
                        {
                            return crate::engine::rust_signature::normalize_rust_signature_text(
                                &sig,
                            )
                            .unwrap_or(sig);
                        }
                        if lang_id == crate::language::LangId::Rust
                            && let Some(sig) = crate::engine::rust_signature::normalize_rust_parameter_binding_signature(
                                cur, source, s, e,
                            )
                        {
                            return sig;
                        }
                        if let Some(bytes) = source.get(s..e) {
                            if lang_id == crate::language::LangId::Python {
                                let sig = crate::engine::python_signature::normalize_function_header(cur, source)
                                    .unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned());
                                return with_python_binding_decorators(cur, source, sig);
                            }
                            let sig = normalize_signature_whitespace(bytes);
                            return sig;
                        }
                        break;
                    }
                    _ => {}
                }
                match cur.parent() {
                    Some(p) => cur = p,
                    None => break,
                }
            }
        }
    }

    // 値バインディング (const / let / var / static) は **宣言全体**を signature にする。
    //
    // 先頭行 fallback だと、prettier が整形した
    // `export const config = {\n  google: {\n    bgColor: "..."\n  }\n};` の signature が
    // `export const config = {` になり、**中身をどう変えても signature が変わらない**。
    // `collect_modified_symbols` は `old_sig != new_sig` でしか api.mod 候補を作らないため、
    // 参照されている member の削除・改名・値の差し替えが api.mod にも
    // compatible_modified にも一切現れず、**完全に沈黙する** (実測: 利用中の
    // `providerConfig.google.bgColor` を `bgClass` に改名した diff が exit 0。同じ変更を
    // 1 行に畳むと blocking な api.mod になる = 整形の違いだけで検出が反転していた)。
    // object literal を複数行で書くのは prettier / biome の既定なので、実質
    // 「TS/JS の exported const は member 変更を検出できない」状態だった。
    //
    // 対象は JS/TS/TSX と Rust に限る (object member 互換判定と const 値変更判定が
    // 効くのはこの範囲。他言語の signature 出力は不変)。
    //
    // 単位は `lexical_declaration` 全体ではなく **declarator 1 個**にする。
    // `const a = 1, b = 2;` で宣言全体を使うと、`b` だけを変えても `a` の signature が
    // 変わって api.mod に出る (無関係なシンボルの誤検出)。宣言 keyword と `export` は
    // `const` → `let` のような可視性・可変性の変化を捉えるため prefix として付ける。
    if matches!(sym.kind, SymbolKind::Variable | SymbolKind::Constant)
        && matches!(
            lang_id,
            crate::language::LangId::Javascript
                | crate::language::LangId::Typescript
                | crate::language::LangId::Tsx
                | crate::language::LangId::Rust
        )
        && let Some(sig) = value_binding_signature(sym, root, source)
    {
        return sig;
    }

    // 型は、折り返しとコメントを除いて 1 行にした見出しを signature にする。先頭行だけだと、2 行目より後ろの
    // 引数や基底の変更を見落とし、折り返しただけの変更を別の宣言とみなす。値を持つメンバーと列挙子の変更は、
    // `impact` が残った利用で判定する。Python の `total=` の判定 (`python_contract.rs`) も、この字面を読む。
    if is_type_symbol(sym.kind, lang_id) {
        let (start, end) = (&sym.range.start, &sym.range.end);
        let range = (
            tree_sitter::Point::new(start.line, start.column),
            tree_sitter::Point::new(end.line, end.column),
        );
        if let Some(header) = crate::engine::type_contract::header(lang_id, root, source, range) {
            return header.display();
        }
    }

    // フォールバック: 先頭行のみ
    file.lines
        .get(sym.range.start.line)
        .unwrap_or(&"")
        .trim()
        .to_string()
}

/// クラスのフィールドや Go の変数に関数を入れた宣言 `node` の、関数の本体の手前まで。
fn bound_function_signature(
    node: tree_sitter::Node<'_>,
    source: &[u8],
    lang: crate::language::LangId,
) -> Option<String> {
    use crate::engine::callable_contract::{bound_function, function_variable_name};
    function_variable_name(node, lang)?;
    let body = bound_function(node, lang)?.child_by_field_name("body")?;
    let (start, end) = (node.start_byte(), body.start_byte());
    Some(match lang {
        crate::language::LangId::Typescript | crate::language::LangId::Tsx => {
            normalize_typescript_destructure_signature(node, source, start, end)
        }
        _ => normalize_signature_whitespace(source.get(start..end)?),
    })
}

/// 見出しを signature にする型か。Rust と TypeScript は、公開の形を並べた専用の signature を持つ。Zig の型は
/// 変数に入れる。
pub(crate) fn is_type_symbol(
    kind: crate::models::symbol::SymbolKind,
    lang: crate::language::LangId,
) -> bool {
    use crate::language::LangId;
    use crate::models::symbol::SymbolKind;
    match kind {
        SymbolKind::Class
        | SymbolKind::Enum
        | SymbolKind::Interface
        | SymbolKind::Struct
        | SymbolKind::Trait
        | SymbolKind::Union => !matches!(lang, LangId::Rust | LangId::Tsx | LangId::Typescript),
        SymbolKind::Constant | SymbolKind::Variable => lang == LangId::Zig,
        SymbolKind::Type => lang == LangId::Go,
        _ => false,
    }
}

/// Python の関数 signature (`def` 〜 body 直前) の前に、呼び出し方 (束縛) を変える
/// デコレータ (`@property` / `@cached_property` / `@staticmethod` / `@classmethod`) を
/// 外側から順に付ける。
///
/// `function_definition` は `def` から始まるため、デコレータだけの変更 (メソッドに
/// `@property` を付ける = 呼び出し側の `u.name()` が TypeError になる) が signature に
/// 現れず api.mod から沈黙していた。束縛を変えないデコレータ (`@lru_cache` 等) まで
/// 入れると、呼び出し互換な付け外しが blocking になるため対象を絞る。
/// 該当デコレータが無ければ従来の signature をそのまま返す。
fn with_python_binding_decorators(
    fn_node: tree_sitter::Node<'_>,
    source: &[u8],
    sig: String,
) -> String {
    let decorators = python_binding_decorators(fn_node, source);
    if decorators.is_empty() {
        return sig;
    }
    let mut out = String::new();
    for decorator in decorators {
        out.push_str(decorator.signature_token());
        out.push(' ');
    }
    out.push_str(&sig);
    out
}

/// 宣言テキストから comment トークンを取り除いたうえで空白正規化する。
///
/// 値バインディングの signature は初期化子を含む item 全体から作るため、素朴に
/// テキストを取るとコメントまで signature の一部になる。その結果 **コメントを直しただけで
/// `api.mod` に載り Stop hook が blocking する** (実測: コードを 1 文字も変えず
/// `/// 一覧表` と配列内の `// 最初の要素` を書き換えただけで `modified` 1 件 / exit 1)。
/// さらに [`normalize_signature_whitespace`] が改行を潰すので、行コメント以降が 1 行へ
/// 連なり後段の shape 抽出 (`extract_binding_shape`) が parse に失敗する。失敗は
/// fail-closed なので、本来なら非 blocking な `const_value_changes` へ降格できる
/// 純粋な値変更まで blocking 側に残っていた (Issue: 2026-09-16-const-array-append)。
///
/// **コメントは削るのではなく空白 1 個へ置換する。** 削るとトークンが連結して
/// `foo/*c*/bar` が `foobar` になり、別物の signature が一致してしまう
/// (`ts_signature.rs` の「トークン境界は保つ」と同じ規約)。
///
/// `keep_doc_comments` は **JS/TS 専用**。`/** @type {string} */ ("x")` のような JSDoc は
/// 型アサーションとして実際に型契約を持つため、落とすと型変更を見逃す fail-open になる。
/// Rust の `///` / `//!` は型契約を持たないので落として良い (そもそも tree-sitter-rust では
/// doc comment と属性は `const_item` の**外側**に出るため範囲に入らない)。
///
/// 文字列リテラル中の `//` は comment ノードではないので AST ベースの本判定では誤爆しない
/// (テキスト置換で実装すると `"https://example.test/a//b"` を壊す)。
pub(super) fn normalize_signature_dropping_comments(
    node: tree_sitter::Node<'_>,
    source: &[u8],
    keep_doc_comments: bool,
) -> Option<String> {
    normalize_signature_eliding(node, source, keep_doc_comments, &[])
}

/// [`normalize_signature_dropping_comments`] に加え、`elided` の各範囲 (関数本体) を
/// `{}` に置き換える。範囲内のコメントは本体ごと消える。
fn normalize_signature_eliding(
    node: tree_sitter::Node<'_>,
    source: &[u8],
    js: bool,
    elided: &[(usize, usize)],
) -> Option<String> {
    use crate::engine::tree_walk::{Children, Walk, walk_preorder};
    use std::ops::ControlFlow;

    let bytes = source.get(node.byte_range())?;
    let mut out = String::new();
    let mut pos = node.start_byte();
    // 本体の範囲も前順に並ぶので、内部の文字列・コメントは本体ごと飛ばせる。
    let mut bodies = elided.iter().copied().peekable();
    let result = walk_preorder(node, Children::All, |current, _| {
        let range = current.byte_range();
        let literal = js && super::signature_tokens::js_literal_text(current.kind());
        let text = if bodies.next_if_eq(&(range.start, range.end)).is_some() {
            "{}"
        } else if literal {
            let Ok(text) = current.utf8_text(source) else {
                return ControlFlow::Break(());
            };
            text
        } else if matches!(current.kind(), "comment" | "line_comment" | "block_comment") {
            if js && source[range.clone()].starts_with(b"/**") {
                return ControlFlow::Continue(Walk::Skip);
            }
            " "
        } else {
            return ControlFlow::Continue(Walk::Descend);
        };
        append_header_text(&mut out, &source[pos..range.start]);
        if literal {
            out.push_str(text);
        } else {
            append_header_text(&mut out, text.as_bytes());
        }
        pos = range.end;
        ControlFlow::Continue(Walk::Skip)
    });
    if result.is_break() {
        return None;
    }
    if pos == node.start_byte() {
        return Some(normalize_signature_whitespace(bytes));
    }
    append_header_text(&mut out, &source[pos..node.end_byte()]);
    out.truncate(out.trim_end().len());
    Some(out)
}

/// 値バインディング 1 個 (`export const X = ...` / `const X: T = ...` / `static X: T = ...`)
/// の宣言テキストを正規化して返す。
///
/// JS/TS では declarator 単位で切り出し、宣言 keyword (`const` / `let` / `var`) と
/// `export` を prefix として補う。Rust は `const_item` / `static_item` が 1 名前 1 item
/// なので item 全体をそのまま使う。
///
/// どちらの経路でもコメントトークンは signature から落とす
/// ([`normalize_signature_dropping_comments`])。
fn value_binding_signature(
    sym: &crate::models::symbol::Symbol,
    root: tree_sitter::Node<'_>,
    source: &[u8],
) -> Option<String> {
    let start = tree_sitter::Point {
        row: sym.range.start.line,
        column: sym.range.start.column,
    };
    let end = tree_sitter::Point {
        row: sym.range.end.line,
        column: sym.range.end.column,
    };
    let mut cur = root.descendant_for_point_range(start, end)?;
    loop {
        match cur.kind() {
            // Rust: 1 item = 1 名前なので item 全体で良い。
            // doc comment と属性は item の外側に出るため、落とすのは初期化子中の
            // 行コメント / ブロックコメントだけになる。
            "const_item" | "static_item" => {
                return normalize_signature_dropping_comments(cur, source, false);
            }
            "variable_declarator" => {
                // 分割代入の束縛は「その名前へ至る経路 + 初期化子」だけを signature にする
                // (`destructured_binding_body`)。単純でないパターンは None が返り、
                // declarator 全体へ倒す。
                // 関数値 (`= () => {..}` 等) は本体を省く (`js_function_value_body_spans`)。
                // JS/TS は JSDoc (`/** @type {...} */`) が型アサーションとして効くので残す。
                let body = match sym
                    .name_range
                    .as_ref()
                    .and_then(|name_range| destructured_binding_body(cur, name_range, source))
                {
                    Some(body) => body,
                    None => {
                        let mut elided = Vec::new();
                        if let Some(value) = cur.child_by_field_name("value") {
                            js_function_value_body_spans(value, source, &mut elided);
                        }
                        normalize_signature_eliding(cur, source, true, &elided)?
                    }
                };
                let mut prefix = String::new();
                // 宣言 keyword と export を辿って補う。
                let mut ancestor = cur.parent();
                while let Some(node) = ancestor {
                    match node.kind() {
                        "lexical_declaration" | "variable_declaration" => {
                            // 最初の匿名トークンが `const` / `let` / `var`。
                            if let Some(kw) = node.child(0)
                                && let Some(text) = source.get(kw.start_byte()..kw.end_byte())
                            {
                                prefix
                                    .insert_str(0, &format!("{} ", String::from_utf8_lossy(text)));
                            }
                        }
                        "export_statement" => prefix.insert_str(0, "export "),
                        // 宣言より外側は signature に関係しない。
                        "program" | "statement_block" => break,
                        _ => {}
                    }
                    ancestor = node.parent();
                }
                let mut sig = prefix;
                // body は normalize_signature_dropping_comments で正規化済み。
                sig.push_str(&body);
                return Some(sig);
            }
            _ => {}
        }
        cur = cur.parent()?;
    }
}

/// 値バインディングの初期化子のうち、**バインディングの値そのものである関数**の本体範囲を
/// 集める (signature から `{}` に置き換える)。
///
/// 値バインディングの signature は宣言全体なので、`export const Button = () => {..}` の
/// JSX を 1 文字直しただけで blocking な api.mod になっていた (同じ変更を
/// `export function Button` で書けば本体を除いた宣言だけが signature なので何も出ない)。
/// アロー関数コンポーネントが主流の React では本体編集のたびに Stop hook が止まる。
/// 関数宣言と揃えて、次の位置の関数本体だけを省く:
/// - 値そのものが関数 (括弧・`as`・`satisfies`・`!` で包まれていても辿る)
/// - React の HOC `memo` / `forwardRef` (`React.*` 含む) の引数の関数
///   (描画ロジックで、コンポーネントの契約は引数と型引数に現れる)
/// - オブジェクトリテラルのメンバーの関数 (メソッド・`key: () => ..`)。キーの追加・削除や
///   関数から値への差し替えは本体を省いても signature に残る
///
/// 任意の呼び出しの引数 (`create((set) => ({ .. }))` / `compute(() => 1)`) は辿らない。
/// コールバックの中身がストアの形や値そのものを決める (= 契約) ことがあるため。
/// 本体だけの変更は分類側で、互換性未検証の callback_body_changes として報告する。
///
/// 括弧の入れ子やオブジェクトの入れ子の深さだけ辿るので、再帰ではなく明示的なスタックで
/// 処理する (括弧 5 万段の `export const DEEP = ((…1…));` で main スレッドのスタックが溢れ、
/// dead-code / review が exit 134 で落ちていた)。範囲の並びは、子を左から順に辿る再帰版と同じ。
fn js_function_value_body_spans(
    value: tree_sitter::Node<'_>,
    source: &[u8],
    out: &mut Vec<(usize, usize)>,
) {
    /// まだ処理していない値と、出力順を保つために積んでおく本体範囲。
    enum Work<'tree> {
        Value(tree_sitter::Node<'tree>),
        Span(usize, usize),
    }
    let mut stack = vec![Work::Value(value)];
    while let Some(work) = stack.pop() {
        let value = match work {
            Work::Span(start, end) => {
                out.push((start, end));
                continue;
            }
            Work::Value(value) => value,
        };
        match value.kind() {
            "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression" => {
                if let Some(inner) = value.named_child(0) {
                    stack.push(Work::Value(inner));
                }
            }
            "arrow_function" | "function_expression" | "generator_function" => {
                if let Some(body) = value.child_by_field_name("body") {
                    out.push((body.start_byte(), body.end_byte()));
                }
            }
            "call_expression" => {
                if value
                    .child_by_field_name("function")
                    .is_some_and(|callee| is_react_component_hoc(callee, source))
                    && let Some(args) = value.child_by_field_name("arguments")
                {
                    let mut cursor = args.walk();
                    let args: Vec<_> = args.named_children(&mut cursor).collect();
                    // 左の引数から処理されるよう、逆順に積む。
                    stack.extend(args.into_iter().rev().map(Work::Value));
                }
            }
            "object" => {
                let mut cursor = value.walk();
                let mut members = Vec::new();
                for member in value.named_children(&mut cursor) {
                    match member.kind() {
                        "method_definition" => {
                            if let Some(body) = member.child_by_field_name("body") {
                                members.push(Work::Span(body.start_byte(), body.end_byte()));
                            }
                        }
                        "pair" => {
                            if let Some(member_value) = member.child_by_field_name("value") {
                                members.push(Work::Value(member_value));
                            }
                        }
                        _ => {}
                    }
                }
                stack.extend(members.into_iter().rev());
            }
            _ => {}
        }
    }
}

/// 呼び出し先が React の `memo` / `forwardRef` (`React.memo` / `React.forwardRef` を含む) か。
fn is_react_component_hoc(callee: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    let is_hoc_name =
        |node: tree_sitter::Node<'_>| matches!(node.utf8_text(source), Ok("memo" | "forwardRef"));
    match callee.kind() {
        "identifier" => is_hoc_name(callee),
        "member_expression" => {
            callee
                .child_by_field_name("object")
                .is_some_and(|object| object.utf8_text(source).ok() == Some("React"))
                && callee
                    .child_by_field_name("property")
                    .is_some_and(is_hoc_name)
        }
        _ => false,
    }
}

/// 分割代入の束縛 1 つ分の signature 本体 (`<経路パターン>[: 型] = <初期化子>`) を作る。
///
/// declarator 全体を signature にすると、兄弟の束縛を消しただけで生き残った束縛の
/// signature まで変わり、契約が変わっていない束縛が blocking な api.mod に載る
/// (`export const { auth, signOut } = NextAuth()` から `signOut` を消すと `auth` も
/// 「変更」になる)。そこで「その名前へ至る経路」だけを残したパターンへ正規化する。
/// 配列は位置が契約なので穴で添字を保つ (`[first, second]` → `[, second]` は同一、
/// `[second]` は添字 1 → 0 の変更として検出する)。
///
/// 兄弟の差分を捨ててよいのは、パターンが評価を伴わない単純な束縛だけでできている
/// ときに限る。default 値 (`{ a = f() }`)・computed key (`{ [k()]: v }`) は兄弟の評価が
/// 副作用を持ちうるうえ、rest (`{ a, ...rest }`) は兄弟の集合で中身が決まる。これらを
/// 1 つでも含むパターンは None を返し、呼び出し側が declarator 全体を signature にする
/// (= 兄弟の変更でも api.mod に倒す保守側)。
fn destructured_binding_body(
    declarator: tree_sitter::Node<'_>,
    name_range: &crate::models::location::Range,
    source: &[u8],
) -> Option<String> {
    let pattern = declarator.child_by_field_name("name")?;
    if !matches!(pattern.kind(), "object_pattern" | "array_pattern")
        || pattern_has_non_static_element(pattern)
    {
        return None;
    }
    let mut target = None;
    let _ = crate::engine::js_binding_pattern::visit_pattern_bindings(pattern, &mut |binding| {
        if crate::models::location::Range::from(binding.range()) == *name_range {
            target = Some(binding);
            return std::ops::ControlFlow::Break(());
        }
        std::ops::ControlFlow::Continue(())
    });
    let mut body = binding_path_text(pattern, target?, source)?;
    if let Some(ty) = declarator.child_by_field_name("type") {
        body.push_str(&normalize_signature_dropping_comments(ty, source, true)?);
    }
    if let Some(value) = declarator.child_by_field_name("value") {
        body.push_str(" = ");
        body.push_str(&normalize_signature_dropping_comments(value, source, true)?);
    }
    Some(body)
}

/// パターンに default 値・computed key・rest を含むか (= 束縛ごとの正規化が安全でない)。
fn pattern_has_non_static_element(pattern: tree_sitter::Node<'_>) -> bool {
    let mut stack = vec![pattern];
    while let Some(node) = stack.pop() {
        if matches!(
            node.kind(),
            "assignment_pattern"
                | "object_assignment_pattern"
                | "computed_property_name"
                | "rest_pattern"
        ) {
            return true;
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    false
}

/// `node` (パターン) から束縛 `target` へ至る経路だけを残したパターン文字列を作る。
/// 例: `{ a, b: { c } }` の `c` → `{ b: { c } }`、`[x, , y]` の `y` → `[, , y]`。
///
/// 分割代入の入れ子は入力次第で深くなるため、再帰せずループで `target` まで降りながら
/// 経路の各段 (object のキー / 配列の添字) を記録し、最後に内側から外側へ組み立てる。
fn binding_path_text(
    node: tree_sitter::Node<'_>,
    target: tree_sitter::Node<'_>,
    source: &[u8],
) -> Option<String> {
    enum Step {
        /// `{ key: <内側> }`
        Pair(String),
        /// `[` + 添字ぶんの `, ` + `<内側>]`
        Index(usize),
    }
    let text = |n: tree_sitter::Node<'_>| n.utf8_text(source).ok().map(str::to_string);
    let contains = |outer: tree_sitter::Node<'_>| {
        outer.start_byte() <= target.start_byte() && target.end_byte() <= outer.end_byte()
    };
    let mut steps = Vec::new();
    let mut node = node;
    let innermost = loop {
        if node.id() == target.id() {
            break text(node)?;
        }
        let mut cursor = node.walk();
        match node.kind() {
            "object_pattern" => {
                let child = node
                    .named_children(&mut cursor)
                    .find(|child| contains(*child))?;
                match child.kind() {
                    "shorthand_property_identifier_pattern" => {
                        break format!("{{ {} }}", text(child)?);
                    }
                    "pair_pattern" => {
                        steps.push(Step::Pair(text(child.child_by_field_name("key")?)?));
                        node = child.child_by_field_name("value")?;
                    }
                    _ => return None,
                }
            }
            "array_pattern" => {
                // 添字 = 対象要素より前の `,` の数 (穴 `[, x]` も 1 要素として数える)。
                let mut index = 0usize;
                let mut next = None;
                for child in node.children(&mut cursor) {
                    if child.kind() == "," {
                        index += 1;
                    } else if child.is_named() && contains(child) {
                        next = Some(child);
                        break;
                    }
                }
                steps.push(Step::Index(index));
                node = next?;
            }
            _ => return None,
        }
    };
    Some(
        steps
            .into_iter()
            .rev()
            .fold(innermost, |inner, step| match step {
                Step::Pair(key) => format!("{{ {key}: {inner} }}"),
                Step::Index(index) => format!("[{}{inner}]", ", ".repeat(index)),
            }),
    )
}

#[derive(PartialEq, Eq)]
enum BindingShapeText {
    Legacy(String),
    Tokens(SigTokens),
}

/// 公開 const の単純リテラル。正規表現を container の scalar 葉へ広げない。
#[derive(Clone, Copy, PartialEq, Eq)]
enum JsConstLiteralKind {
    Scalar(super::static_const::ScalarKind),
    RegExp,
}

/// 値バインディング (const / static / export const) の宣言から抽出した shape 情報。
/// initializer (= 右辺) を除いた宣言の骨格と、value-only 変更を安全に判定するための補助情報。
pub(crate) struct BindingShape {
    /// initializer を除いた宣言 (名前・型・visibility・binding kind を含む)。
    shape: BindingShapeText,
    /// 不変バインディング (Rust `const` / 非 mut `static`、TS/JS `const`) なら true。
    /// mutable (`static mut` / `let` / `var`) は false。
    is_const_binding: bool,
    /// 型注釈を持つなら true (TS の型注釈なし initializer の安全判定に使う)。
    has_type_annotation: bool,
    /// initializer が単純リテラル (正規表現・置換なし template を含む) なら true。
    /// 関数 / object / array / call 等の複雑な式は false。
    initializer_is_simple_literal: bool,
    /// TS/JS の単純リテラルの種類 (Rust では None)。型注釈がないと推論される公開型は
    /// 値の種類で決まるため、種類が変わる変更 (`30` → `"30s"`) を値だけの変更と区別する。
    js_literal_kind: Option<JsConstLiteralKind>,
    /// リテラルだけの算術式・文字列連結の結果型。literal 型との変化は別に扱う。
    js_binary_kind: Option<super::static_const::ScalarKind>,
}

/// `node` を起点に、指定 kind のいずれかに最初に一致する子孫ノードを深さ優先で探す。
/// signature 文字列は単一宣言なので export_statement 等のラップを潜るために使う。
pub(crate) fn find_first_descendant_of_kinds<'a>(
    node: tree_sitter::Node<'a>,
    kinds: &[&str],
) -> Option<tree_sitter::Node<'a>> {
    // 一致しなければ木全体を辿るので、再帰せず木の深さに依存しない前順の走査で辿る。
    match crate::engine::tree_walk::walk_preorder(
        node,
        crate::engine::tree_walk::Children::Named,
        |node, _| {
            if kinds.contains(&node.kind()) {
                std::ops::ControlFlow::Break(node)
            } else {
                std::ops::ControlFlow::Continue(crate::engine::tree_walk::Walk::Descend)
            }
        },
    ) {
        std::ops::ControlFlow::Break(found) => Some(found),
        std::ops::ControlFlow::Continue(()) => None,
    }
}

/// value 手前で切った宣言テキストを正規化する。末尾に残る `=` と前後・連続空白を畳む。
pub(crate) fn normalize_binding_shape_text(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    let trimmed = s.trim_end();
    // value の直前で切ると末尾に `= ` が残るため取り除く。
    let without_eq = trimmed
        .strip_suffix('=')
        .map(str::trim_end)
        .unwrap_or(trimmed);
    without_eq.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// signature 文字列を AST パースし、値バインディングなら initializer を除いた shape を返す。
/// 対象外 (関数 / 型 / バインディング以外) や抽出失敗時は None を返し、呼び出し側は保守的に
/// 従来どおり api.mod へ倒す (codex 設計合意: テキストの `=` 分割ではなく AST ベース)。
pub(crate) fn extract_binding_shape(
    sig: &str,
    lang_id: crate::language::LangId,
) -> Option<BindingShape> {
    // lexer-only 言語は tree-sitter を持たないため対象外。
    if lang_id.is_lexer_only() {
        return None;
    }
    let source = sig.as_bytes();
    let tree = parser::parse_source(source, lang_id).ok()?;
    let root = tree.root_node();
    match lang_id {
        crate::language::LangId::Rust => {
            let decl = find_first_descendant_of_kinds(root, &["const_item", "static_item"])?;
            extract_rust_binding_shape(decl, source)
        }
        crate::language::LangId::Typescript
        | crate::language::LangId::Tsx
        | crate::language::LangId::Javascript => {
            let decl = find_first_descendant_of_kinds(
                root,
                &["lexical_declaration", "variable_declaration"],
            )?;
            extract_js_binding_shape(decl, source)
        }
        _ => None,
    }
}

/// Rust の const_item / static_item から shape を抽出する。
pub(crate) fn extract_rust_binding_shape(
    node: tree_sitter::Node<'_>,
    source: &[u8],
) -> Option<BindingShape> {
    // static mut は mutable_specifier を子に持つ。const は常に不変。
    let mut cursor = node.walk();
    let is_mut = node
        .children(&mut cursor)
        .any(|c| c.kind() == "mutable_specifier");
    let value = node.child_by_field_name("value");
    let has_type_annotation = node.child_by_field_name("type").is_some();
    let shape_end = value
        .map(|v| v.start_byte())
        .unwrap_or_else(|| node.end_byte());
    let shape_bytes = source.get(node.start_byte()..shape_end)?;
    let initializer_is_simple_literal = value.map(rust_value_is_scalar).unwrap_or(false);
    Some(BindingShape {
        shape: BindingShapeText::Legacy(normalize_binding_shape_text(shape_bytes)),
        is_const_binding: !is_mut,
        has_type_annotation,
        initializer_is_simple_literal,
        js_literal_kind: None,
        js_binary_kind: None,
    })
}

/// TS/JS の lexical_declaration / variable_declaration から shape を抽出する。
pub(crate) fn extract_js_binding_shape(
    node: tree_sitter::Node<'_>,
    source: &[u8],
) -> Option<BindingShape> {
    // binding kind (`const` / `let` / `var`) を最初の anonymous child から判定する。
    let mut decl_cursor = node.walk();
    let binding_kw = node
        .children(&mut decl_cursor)
        .find(|c| matches!(c.kind(), "const" | "let" | "var"))
        .map(|c| c.kind());
    let is_const_binding = binding_kw == Some("const");

    // 複数 declarator (`const a = 1, b = 2;`) は shape 抽出が壊れるため対象外。
    let mut declarators = Vec::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "variable_declarator" {
            declarators.push(child);
        }
    }
    if declarators.len() != 1 {
        return None;
    }
    let declarator = declarators[0];
    // 分割代入 (`const { a } = obj`) は値の変更で各束縛の型も中身も変わりうるため、
    // 値のみの変更 (const_value_changes) へ降格させない。単純な束縛だけを対象にする。
    if declarator
        .child_by_field_name("name")
        .is_none_or(|name| name.kind() != "identifier")
    {
        return None;
    }
    let value = declarator.child_by_field_name("value");
    let has_type_annotation = declarator.child_by_field_name("type").is_some();

    // export の token も保持し、型リテラル内部の空白変更を消さない。
    let statement = node
        .parent()
        .filter(|parent| parent.kind() == "export_statement")
        .unwrap_or(node);
    let shape_end = value
        .map(|value| value.start_byte())
        .unwrap_or_else(|| declarator.end_byte());
    let js_literal_kind = value.and_then(|value| js_const_literal_kind(value, source));
    Some(BindingShape {
        shape: BindingShapeText::Tokens(signature_tokens_in_range(
            statement,
            source,
            statement.start_byte(),
            shape_end,
        )?),
        is_const_binding,
        has_type_annotation,
        initializer_is_simple_literal: js_literal_kind.is_some(),
        js_literal_kind,
        js_binary_kind: value
            .and_then(|value| super::static_const::js_static_binary_kind(value, source)),
    })
}

/// Rust の値ノードが scalar literal かを判定する (型注釈なし経路の安全弁、誤検出側に倒す)。
pub(crate) fn rust_value_is_scalar(value: tree_sitter::Node<'_>) -> bool {
    matches!(
        value.kind(),
        "integer_literal"
            | "float_literal"
            | "string_literal"
            | "raw_string_literal"
            | "char_literal"
            | "boolean_literal"
    )
}

/// JS/TS の公開 const に限り、正規表現と静的 template も値の種類として比較する。
fn js_const_literal_kind(
    value: tree_sitter::Node<'_>,
    source: &[u8],
) -> Option<JsConstLiteralKind> {
    if value.has_error() || value.is_missing() {
        return None;
    }
    match value.kind() {
        "regex" => Some(JsConstLiteralKind::RegExp),
        "template_string" => {
            let mut cursor = value.walk();
            value
                .named_children(&mut cursor)
                .all(|child| super::js_const::is_template_text(child, source))
                .then_some(JsConstLiteralKind::Scalar(
                    super::static_const::ScalarKind::String,
                ))
        }
        _ => super::static_const::js_scalar_literal_kind(value, source)
            .map(JsConstLiteralKind::Scalar),
    }
}

/// old/new signature が「const / 非 mut static / export const の値のみ変更 (shape 不変)」かを
/// 判定する。true なら api.mod ではなく const_value_changes (informational) に振り分ける。
///
/// gate: (1) kind が value binding (constant/variable)、(2) 言語が Rust/TS/TSX/JS、
/// (3) 両者が不変バインディング、(4) shape 一致、(5) TS で型注釈なしなら同種の単純リテラルか静的な二項式。
/// いずれか外れる / 抽出失敗時は false を返し、保守的に api.mod へ倒す。
pub(crate) fn is_const_value_only_change(
    old_sig: &str,
    new_sig: &str,
    kind: &str,
    lang_id: crate::language::LangId,
) -> bool {
    // 値バインディングの kind のみ (Rust const/static="constant"、TS/JS const="variable")。
    if !matches!(kind, "constant" | "variable") {
        return false;
    }
    if !matches!(
        lang_id,
        crate::language::LangId::Rust
            | crate::language::LangId::Typescript
            | crate::language::LangId::Tsx
            | crate::language::LangId::Javascript
    ) {
        return false;
    }
    let (Some(old), Some(new)) = (
        extract_binding_shape(old_sig, lang_id),
        extract_binding_shape(new_sig, lang_id),
    ) else {
        return false;
    };
    // mutable バインディング (static mut / let / var) は demote しない。
    if !old.is_const_binding || !new.is_const_binding {
        return false;
    }
    // shape (名前・型・visibility・binding kind) が変われば破壊的変更の可能性 → api.mod。
    if old.shape != new.shape {
        return false;
    }
    // TS/JS で型注釈がない場合、関数 / object / array / call initializer は shape 推定が
    // 危険なため、同種の単純リテラルか、結果型が同じ静的な二項式のときだけ demote する。
    // 型注釈がないと公開型は値から推論されるため、種類 (number / string / RegExp / ...) が
    // 変わる変更は値だけの変更ではない (`30` → `"30s"` で `TIMEOUT * 1000` が TS2362)。
    // 正規表現の pattern / flags の動作差は既存の strict const policy で扱う。
    if matches!(
        lang_id,
        crate::language::LangId::Typescript
            | crate::language::LangId::Tsx
            | crate::language::LangId::Javascript
    ) {
        let both_typed = old.has_type_annotation && new.has_type_annotation;
        let both_literals = old.initializer_is_simple_literal
            && new.initializer_is_simple_literal
            && old.js_literal_kind.is_some()
            && old.js_literal_kind == new.js_literal_kind;
        let both_binary_expressions =
            old.js_binary_kind.is_some() && old.js_binary_kind == new.js_binary_kind;
        if !both_typed && !both_literals && !both_binary_expressions {
            return false;
        }
    }
    true
}

/// Tauri command の自動注入型 (実行時に Tauri が注入し JS-facing な invoke() 引数に現れない型)。
/// `Channel<T>` は JS 側から渡す引数なので含めない (signature 差分の対象に残す)。
pub(crate) const TAURI_INJECTED_TYPES: &[&str] = &[
    "AppHandle",
    "Window",
    "Webview",
    "WebviewWindow",
    "State",
    "Request",
    "CommandScope",
    "GlobalScope",
];

/// Rust の型ノードから base 名 (パス・参照・ジェネリクスを剥がした末尾型名) を取り出す。
pub(crate) fn rust_type_base_name(mut ty: tree_sitter::Node<'_>, source: &[u8]) -> Option<String> {
    // `&&…T` の入れ子は入力次第で深くなるため、再帰せずループで内側の型へ辿る。
    loop {
        match ty.kind() {
            "type_identifier" => return ty.utf8_text(source).ok().map(str::to_string),
            // tauri::AppHandle → name 子 'AppHandle'
            "scoped_type_identifier" => {
                return ty
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(source).ok())
                    .map(str::to_string);
            }
            // State<'_, T> → base 'State'
            // &State<...> / &AppHandle → 内側の型
            "generic_type" | "reference_type" => ty = ty.child_by_field_name("type")?,
            _ => return None,
        }
    }
}

/// function_item が Tauri command 属性 (`#[tauri::command]` / `#[command]`) を持つか判定する。
/// Rust では属性は function_item の前方兄弟 (attribute_item) に並ぶ。
pub(crate) fn rust_fn_has_tauri_command_attr(
    fn_node: tree_sitter::Node<'_>,
    source: &[u8],
) -> bool {
    let mut sib = fn_node.prev_sibling();
    while let Some(s) = sib {
        match s.kind() {
            "attribute_item" => {
                if let Ok(text) = s.utf8_text(source) {
                    let inner = text
                        .trim_start_matches("#[")
                        .trim_start_matches("#![")
                        .trim_end_matches(']')
                        .trim();
                    if inner == "tauri::command"
                        || inner.starts_with("tauri::command(")
                        || inner == "command"
                        || inner.starts_with("command(")
                    {
                        return true;
                    }
                }
            }
            // 属性とコメントは読み飛ばし、それ以外に到達したら属性列の終端
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        sib = s.prev_sibling();
    }
    false
}

/// Tauri command 関数の signature から自動注入型引数を除外して返す。
/// Tauri command でなければ None を返し、呼び出し側で通常の signature 抽出にフォールバックする。
pub(crate) fn normalize_rust_tauri_command_signature(
    fn_node: tree_sitter::Node<'_>,
    source: &[u8],
    s: usize,
    e: usize,
) -> Option<String> {
    if !rust_fn_has_tauri_command_attr(fn_node, source) {
        return None;
    }
    let params = fn_node.child_by_field_name("parameters")?;
    let mut kept: Vec<String> = Vec::new();
    let mut cursor = params.walk();
    for child in params.named_children(&mut cursor) {
        match child.kind() {
            "parameter" => {
                let injected = child
                    .child_by_field_name("type")
                    .and_then(|t| rust_type_base_name(t, source))
                    .is_some_and(|n| TAURI_INJECTED_TYPES.contains(&n.as_str()));
                if !injected && let Ok(t) = child.utf8_text(source) {
                    kept.push(t.to_string());
                }
            }
            "self_parameter" => {
                if let Ok(t) = child.utf8_text(source) {
                    kept.push(t.to_string());
                }
            }
            _ => {}
        }
    }
    let prefix = source.get(s..params.start_byte())?;
    let suffix = source.get(params.end_byte()..e)?;
    let rebuilt = format!(
        "{}({}){}",
        String::from_utf8_lossy(prefix),
        kept.join(", "),
        String::from_utf8_lossy(suffix)
    );
    Some(normalize_signature_whitespace(rebuilt.as_bytes()))
}

/// 注釈付きの object pattern は束縛を畳み、注釈がなければ呼び出し側の型を決めるキーと既定値を残す。
pub(crate) fn normalize_typescript_destructure_signature(
    fn_node: tree_sitter::Node<'_>,
    source: &[u8],
    start_byte: usize,
    end_byte: usize,
) -> String {
    let header = source.get(start_byte..end_byte).unwrap_or_default();
    let Some(params) = fn_node.child_by_field_name("parameters") else {
        return normalize_signature_whitespace(header);
    };
    // 引数や戻り値の注釈から束縛を参照し得る場合は、ローカル名もそのまま残す。
    let standalone = params
        .named_children(&mut params.walk())
        .filter(|n| !n.is_extra())
        .count()
        == 1
        && fn_node.child_by_field_name("type_parameters").is_none()
        && fn_node.child_by_field_name("return_type").is_none_or(|ty| {
            ty.named_child(0)
                .is_some_and(|inner| inner.kind() == "predefined_type")
        });
    let mut signature = String::new();
    let mut pos = start_byte;
    for param in params.named_children(&mut params.walk()) {
        let pattern = match param.kind() {
            "object_pattern" => param,
            "optional_parameter" | "required_parameter" => {
                match param.child_by_field_name("pattern") {
                    Some(node) if node.kind() == "object_pattern" => node,
                    _ => continue,
                }
            }
            _ => continue,
        };
        if pattern.start_byte() < pos || pattern.end_byte() > end_byte {
            return String::from_utf8_lossy(header).into_owned();
        }
        append_header_text(&mut signature, &source[pos..pattern.start_byte()]);
        if param.child_by_field_name("type").is_some() {
            signature.push_str("{}");
        } else if standalone
            && param.child_by_field_name("value").is_none()
            && let Some(shape) = super::ts_signature::inferred_parameter_pattern(pattern, source)
        {
            signature.push_str(&shape);
        } else {
            signature.push_str(&destructured_pattern_text(pattern, source));
        }
        pos = pattern.end_byte();
    }
    if pos == start_byte {
        return normalize_signature_whitespace(header);
    }
    append_header_text(&mut signature, &source[pos..end_byte]);
    signature.truncate(signature.trim_end().len());
    signature
}

/// パターンの前後だけ空白をまとめる。パターン内の式を再度空白で分割しない。
fn append_header_text(signature: &mut String, bytes: &[u8]) {
    for ch in String::from_utf8_lossy(bytes).chars() {
        if !ch.is_whitespace() {
            signature.push(ch);
        } else if !signature.is_empty() && !signature.ends_with(' ') {
            signature.push(' ');
        }
    }
}

/// signature bytes を whitespace で分割して 1 つの space で結合し正規化する。
/// 改行・タブ・連続スペース・末尾の `{` 直前空白を一括で潰す。
pub(crate) fn normalize_signature_whitespace(bytes: &[u8]) -> String {
    crate::engine::normalize_whitespace(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 反復化する前の再帰版。結果 (範囲と並び) が変わっていないことを確かめる参照実装。
    fn recursive_body_spans(
        value: tree_sitter::Node<'_>,
        source: &[u8],
        out: &mut Vec<(usize, usize)>,
    ) {
        match value.kind() {
            "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression" => {
                if let Some(inner) = value.named_child(0) {
                    recursive_body_spans(inner, source, out);
                }
            }
            "arrow_function" | "function_expression" | "generator_function" => {
                if let Some(body) = value.child_by_field_name("body") {
                    out.push((body.start_byte(), body.end_byte()));
                }
            }
            "call_expression" => {
                if value
                    .child_by_field_name("function")
                    .is_some_and(|callee| is_react_component_hoc(callee, source))
                    && let Some(args) = value.child_by_field_name("arguments")
                {
                    let mut cursor = args.walk();
                    for arg in args.named_children(&mut cursor) {
                        recursive_body_spans(arg, source, out);
                    }
                }
            }
            "object" => {
                let mut cursor = value.walk();
                for member in value.named_children(&mut cursor) {
                    match member.kind() {
                        "method_definition" => {
                            if let Some(body) = member.child_by_field_name("body") {
                                out.push((body.start_byte(), body.end_byte()));
                            }
                        }
                        "pair" => {
                            if let Some(member_value) = member.child_by_field_name("value") {
                                recursive_body_spans(member_value, source, out);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// 明示スタックの反復版は、再帰版と同じ範囲を同じ並びで返す。
    #[test]
    fn function_value_body_spans_match_recursive_version() {
        for source in [
            "export const A = () => { return 1; };",
            "export const B = ((async () => { return 2; }) as Fn)!;",
            "export const C = memo(forwardRef(function C(p, r) { return p; }), compare);",
            "export const D = React.memo((p) => <div>{p.x}</div>);",
            "export const E = { a() { return 1; }, b: () => 2, c: { d: function () { return 3; }, e() {} }, f: 1, g: create(() => 4) };",
            "export const F = compute(() => 1);",
            "export const G = ((({ m() {}, n: (() => { return 5; }) })) satisfies T);",
            "export const H = [() => 1];",
            "export const I = 1;",
        ] {
            let lang = crate::language::LangId::Tsx;
            let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
            let declarator =
                find_first_descendant_of_kinds(tree.root_node(), &["variable_declarator"])
                    .expect("declarator");
            let value = declarator.child_by_field_name("value").expect("value");
            let mut iterative = Vec::new();
            js_function_value_body_spans(value, source.as_bytes(), &mut iterative);
            let mut recursive = Vec::new();
            recursive_body_spans(value, source.as_bytes(), &mut recursive);
            assert_eq!(iterative, recursive, "{source}");
        }
    }

    /// 修正前の再帰と同じ形の参照実装 (浅い入力でだけ使う)。
    fn binding_path_text_recursive(
        node: tree_sitter::Node<'_>,
        target: tree_sitter::Node<'_>,
        source: &[u8],
    ) -> Option<String> {
        let text = |n: tree_sitter::Node<'_>| n.utf8_text(source).ok().map(str::to_string);
        let contains = |outer: tree_sitter::Node<'_>| {
            outer.start_byte() <= target.start_byte() && target.end_byte() <= outer.end_byte()
        };
        if node.id() == target.id() {
            return text(node);
        }
        let mut cursor = node.walk();
        match node.kind() {
            "object_pattern" => {
                let child = node
                    .named_children(&mut cursor)
                    .find(|child| contains(*child))?;
                match child.kind() {
                    "shorthand_property_identifier_pattern" => {
                        Some(format!("{{ {} }}", text(child)?))
                    }
                    "pair_pattern" => {
                        let key = text(child.child_by_field_name("key")?)?;
                        let inner = binding_path_text_recursive(
                            child.child_by_field_name("value")?,
                            target,
                            source,
                        )?;
                        Some(format!("{{ {key}: {inner} }}"))
                    }
                    _ => None,
                }
            }
            "array_pattern" => {
                let mut index = 0usize;
                for child in node.children(&mut cursor) {
                    if child.kind() == "," {
                        index += 1;
                    } else if child.is_named() && contains(child) {
                        let inner = binding_path_text_recursive(child, target, source)?;
                        return Some(format!("[{}{inner}]", ", ".repeat(index)));
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// ループ版が、浅い分割代入のすべての (パターン, 対象) の組で再帰版と同じ文字列を返す。
    #[test]
    fn binding_path_text_matches_recursive_version() {
        let src = "const { a, b: { c, d: [e, , f] }, g: [h, { i }] } = obj;\n\
                   const [j, , [k, { l: m }], , n] = list;\nconst { o: p = 1, [q]: r, ...s } = x;\n";
        let tree =
            parser::parse_source(src.as_bytes(), crate::language::LangId::Typescript).unwrap();
        let mut patterns = Vec::new();
        let mut nodes = Vec::new();
        let _: std::ops::ControlFlow<()> = crate::engine::tree_walk::walk_preorder(
            tree.root_node(),
            crate::engine::tree_walk::Children::All,
            |node, _| {
                if matches!(node.kind(), "object_pattern" | "array_pattern") {
                    patterns.push(node);
                }
                nodes.push(node);
                std::ops::ControlFlow::Continue(crate::engine::tree_walk::Walk::Descend)
            },
        );
        let mut paths = 0;
        for pattern in &patterns {
            for target in &nodes {
                let expected = binding_path_text_recursive(*pattern, *target, src.as_bytes());
                assert_eq!(
                    binding_path_text(*pattern, *target, src.as_bytes()),
                    expected,
                    "{} -> {}",
                    pattern.to_sexp(),
                    target.to_sexp()
                );
                paths += usize::from(expected.is_some());
            }
        }
        assert!(paths > 20, "経路を作れる組も比べる: {paths}");
    }

    /// 修正前の再帰と同じ形の参照実装 (浅い入力でだけ使う)。
    fn find_first_descendant_of_kinds_recursive<'a>(
        node: tree_sitter::Node<'a>,
        kinds: &[&str],
    ) -> Option<tree_sitter::Node<'a>> {
        if kinds.contains(&node.kind()) {
            return Some(node);
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if let Some(found) = find_first_descendant_of_kinds_recursive(child, kinds) {
                return Some(found);
            }
        }
        None
    }

    /// 修正前の再帰と同じ形の参照実装 (浅い入力でだけ使う)。
    fn rust_type_base_name_recursive(ty: tree_sitter::Node<'_>, source: &[u8]) -> Option<String> {
        match ty.kind() {
            "type_identifier" => ty.utf8_text(source).ok().map(str::to_string),
            "scoped_type_identifier" => ty
                .child_by_field_name("name")
                .and_then(|n| n.utf8_text(source).ok())
                .map(str::to_string),
            "generic_type" | "reference_type" => ty
                .child_by_field_name("type")
                .and_then(|t| rust_type_base_name_recursive(t, source)),
            _ => None,
        }
    }

    /// 反復版の木の探索と型名の取り出しが、浅い入力のすべての部分木で再帰版と一致する。
    #[test]
    fn descendant_search_and_rust_type_base_name_match_recursive_version() {
        let ts = "export const { a } = obj, b = 1;\nlet c;\nexport function f() { var d = () => { const e = 1; }; }\n";
        let rust = "#[tauri::command]\nfn cmd(a: &&State<'_, T>, b: tauri::AppHandle, c: Vec<&mut X>, d: &[u8], e: (A, B), f: &mut Option<Y>) {}\n\
                    pub const K: &'static str = \"\";\nstatic S: u8 = 0;\n";
        for (src, lang, kind_sets) in [
            (
                ts,
                crate::language::LangId::Typescript,
                vec![
                    vec!["lexical_declaration", "variable_declaration"],
                    vec!["variable_declarator"],
                    vec!["arrow_function", "statement_block"],
                    vec!["missing"],
                ],
            ),
            (
                rust,
                crate::language::LangId::Rust,
                vec![
                    vec!["const_item", "static_item"],
                    vec!["parameter"],
                    vec!["missing"],
                ],
            ),
        ] {
            let tree = parser::parse_source(src.as_bytes(), lang).unwrap();
            let mut base_names = 0;
            let _: std::ops::ControlFlow<()> = crate::engine::tree_walk::walk_preorder(
                tree.root_node(),
                crate::engine::tree_walk::Children::All,
                |node, _| {
                    for kinds in &kind_sets {
                        assert_eq!(
                            find_first_descendant_of_kinds(node, kinds).map(|n| n.id()),
                            find_first_descendant_of_kinds_recursive(node, kinds).map(|n| n.id()),
                            "{kinds:?}: {}",
                            node.to_sexp()
                        );
                    }
                    let expected = rust_type_base_name_recursive(node, src.as_bytes());
                    assert_eq!(rust_type_base_name(node, src.as_bytes()), expected);
                    base_names += usize::from(expected.is_some());
                    std::ops::ControlFlow::Continue(crate::engine::tree_walk::Walk::Descend)
                },
            );
            if lang == crate::language::LangId::Rust {
                assert!(base_names >= 6, "型名を取り出せる場合も比べる");
            }
        }
    }
}
