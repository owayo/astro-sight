//! Rust の参照解析。
//!
//! 関数名と struct フィールド名が衝突したときの誤マッチ除外と、identifier ノードと
//! しては現れない serde 系属性文字列 (`#[serde(serialize_with = "path::fn")]`) の
//! 参照源抽出を持つ。

use tree_sitter::Node;

use crate::language::LangId;

/// `cfg_attr` の引数木かを判定する。入れ子の `cfg_attr` も許す。
fn is_cfg_attr_arguments(ancestors: &[Node<'_>], source: &[u8]) -> bool {
    let mut path = ancestors.iter().rev().copied();
    let Some(mut tree) = path.next() else {
        return false;
    };
    for parent in path {
        if parent.kind() == "attribute" {
            return parent
                .named_child(0)
                .and_then(|name| name.utf8_text(source).ok())
                == Some("cfg_attr");
        }
        if parent.kind() != "token_tree"
            || tree
                .prev_sibling()
                .and_then(|name| name.utf8_text(source).ok())
                != Some("cfg_attr")
        {
            return false;
        }
        tree = parent;
    }
    false
}

/// `cfg` 条件の識別子は Rust のシンボル参照ではなく設定キーなので除外する。
///
/// tree-sitter は他のマクロの引数内にある `cfg!(...)` を `macro_invocation` にせず、
/// `identifier`・`!`・`token_tree` に分ける。引数木の直前の兄弟を見ることで
/// その形も扱う。`cfg_attr` は最初の引数だけが条件なので、直下のカンマまでに
/// 限る。後続の `derive(Trait)` は実際のシンボル参照として残す。
pub(crate) fn is_rust_cfg_condition_identifier(
    node: Node<'_>,
    ancestors: &[Node<'_>],
    source: &[u8],
) -> bool {
    for (index, &tree) in ancestors.iter().enumerate().rev() {
        if tree.kind() != "token_tree" {
            continue;
        }
        let Some(previous) = tree.prev_sibling() else {
            continue;
        };
        let (name_node, is_macro) = if previous.kind() == "!" {
            (previous.prev_sibling(), true)
        } else {
            (Some(previous), false)
        };
        let Some(name) = name_node.and_then(|n| n.utf8_text(source).ok()) else {
            continue;
        };
        let is_attribute = ancestors[..index].last().is_some_and(|parent| {
            parent.kind() == "attribute"
                || (parent.kind() == "token_tree"
                    && is_cfg_attr_arguments(&ancestors[..index], source))
        });
        if !is_macro && !is_attribute {
            continue;
        }
        match name {
            "cfg" => return true,
            "cfg_attr" if !is_macro => {
                let mut cursor = tree.walk();
                return tree
                    .children(&mut cursor)
                    .find(|child| child.kind() == ",")
                    .is_some_and(|comma| node.end_byte() <= comma.start_byte());
            }
            _ => {}
        }
    }
    false
}

/// Rust の識別子が「構造体フィールドの名前位置」かどうかを判定する。
///
/// `pub fn redact()` のような関数名と struct field 名 (`pub redact: bool`) が衝突した場合、
/// `cfg.output.redact` のフィールドアクセスや struct 宣言/初期化が関数の呼び出し位置として
/// 誤マッチして impact 分析にノイズを生む (Issue: 2026-05-21-redact-impact-triage)。
///
/// 関数への参照ではないことが構造的に明らかな以下のケースで true を返す:
/// - `field_declaration` の field_identifier (struct のフィールド宣言)
/// - `field_initializer` の field 側 field_identifier (`Config { redact: ... }`)
/// - `field_pattern` の field_identifier (destructuring `let Cfg { redact: v } = ...`)
/// - 省略形のパターンの `shorthand_field_identifier` (`let Cfg { redact, .. } = ...`)
/// - `field_expression` の field_identifier で、祖先 `call_expression.function` でないもの
///   (純粋なフィールドアクセス `obj.redact`)
///
/// 一方、メソッド呼び出し (`obj.method()`) の `method` 部は `field_identifier` ノードだが
/// 親 `field_expression` がさらに親 `call_expression` の `function` フィールドに位置するため
/// 関数参照として残す。turbofish 付きの `obj.method::<T>()` は `call_expression >
/// generic_function > field_expression` と `generic_function` を 1 段挟むので、これも
/// メソッド参照として残す (フィールドは型引数を取れないため、`generic_function` の
/// `function` 位置にある `field_expression` は常にメソッド名)。
///
/// **`shorthand_field_initializer` (`Config { redact }`) はここに含めない。** shorthand の
/// 識別子は `Config { redact: redact }` の**値側**、つまりスコープ内の名前を読む式であり、
/// `struct Table { handler: fn() }` に対する `Table { handler }` は `fn handler` への
/// 正真正銘の参照になる。除外すると fn ポインタ表・レジストリに登録された公開関数が
/// dead-code に出るという最悪方向の誤りになる (JS/TS で
/// `shorthand_property_identifier` を参照として数え、束縛側の
/// `shorthand_property_identifier_pattern` は数えない判断と同じ形)。ローカル束縛が
/// 同名を隠している場合は関数への参照ではなくなるが、その取りこぼしは
/// 「参照を過大に数える = dead と断定しない」保守側に倒れる。
///
/// この述語を参照集合から落とすかは sink 側の `EXCLUDES_NON_CALLABLE_FIELDS` が決める。
/// `refs` の出力は「識別子の出現」を返す契約なので落とさない。
pub(crate) fn is_rust_struct_field_non_callable(node: Node<'_>) -> bool {
    match node.kind() {
        "field_identifier" => {
            let Some(parent) = node.parent() else {
                return false;
            };
            match parent.kind() {
                // `pub redact: bool` の name
                "field_declaration" => true,
                // `Config { redact: ... }` の field 部
                "field_initializer" => parent
                    .child_by_field_name("field")
                    .is_some_and(|n| n.id() == node.id()),
                // `let Cfg { redact: v } = ...` の destructuring 中の field name 部
                // (`field_pattern` の field_identifier は常に name 役割で、pattern 部は別ノード)
                "field_pattern" => true,
                // `obj.redact` または `obj.redact()` の field 部
                "field_expression" => {
                    let Some(grand) = parent.parent() else {
                        // 祖先なし → 純粋なフィールドアクセスとして除外
                        return true;
                    };
                    // method call (`obj.method()`) の `method` 部は関数参照として残す。
                    // `obj.method::<T>()` は祖父が `generic_function` になるので同様に残す
                    // (落とすと turbofish でしか呼ばれないメソッドが dead に出る)。
                    let is_method_ref =
                        matches!(grand.kind(), "call_expression" | "generic_function")
                            && grand
                                .child_by_field_name("function")
                                .is_some_and(|n| n.id() == parent.id());
                    !is_method_ref
                }
                _ => false,
            }
        }
        // `let Cfg { redact, .. } = c` / `Cfg { redact } =>` の省略形のパターン。
        // フィールド名であると同時にローカルへの束縛で、同名の関数への参照ではない。
        "shorthand_field_identifier" => true,
        _ => false,
    }
}

/// closure のパラメータが束縛している名前の識別子か (束縛位置・closure 本体の使用の両方)。
///
/// `refs` は名前一致だけで参照を数えるため、`|(_, tail)| tail` のようにローカル束縛が
/// 同名の関数をシャドーイングしていると、本番参照ゼロの関数が「参照あり」に見える。
/// これは dead-code の fail-open (死蔵コードを live と誤認) になる。
/// 実例では 7 件の参照のうち本番参照が 0 件だった。
///
/// スコープを closure に限定するのは、`let` shadowing / match arm / `for` ループまで
/// 広げると宣言順と scope boundary の追跡が必要になり、判定の確度が落ちるため。
/// closure は「パラメータが body 全体をシャドーイングする」ことが構文だけで確定する。
pub(crate) fn is_rust_closure_bound_identifier(
    node: Node<'_>,
    name: &str,
    source: &[u8],
    cache: &RustPatternBindingCache,
) -> bool {
    // 修飾参照・メソッド名・型位置はローカル束縛にシャドーイングされない。
    // 先に弾くことで、祖先走査とパターン再走査のコストも大半の識別子で回避する。
    if !is_rust_shadowable_value_identifier(node) {
        return false;
    }
    let mut current = node;
    while let Some(parent) = current.parent() {
        if parent.kind() == "closure_expression"
            && let Some(params) = parent.child_by_field_name("parameters")
            && rust_pattern_binds_name(params, name, source, cache)
        {
            return true;
        }
        current = parent;
    }
    false
}

/// closure 束縛によるシャドーイングの対象になり得る識別子か。
///
/// 対象外にするもの (いずれも同名のローカル束縛があっても外側シンボルを指し続ける。
/// 除外すると live symbol を dead と誤判定する逆向きの事故になる):
/// - `crate::tail()` / `Type::tail()` の `scoped_identifier` 構成要素
/// - `obj.tail()` のメソッド名 (`field_identifier` — kind で弾かれる)
/// - 型位置の識別子 (`type_identifier` / ジェネリック引数 — kind と親で弾かれる)
/// - `tail!()` のマクロ名 — マクロは値とは別の名前空間で、値束縛にシャドーイングされない
pub(crate) fn is_rust_shadowable_value_identifier(node: Node<'_>) -> bool {
    is_rust_shadowable_value_identifier_under(node, node.parent())
}

/// [`is_rust_shadowable_value_identifier`] の、`node` の親 `parent` を呼び出し元が持っているときの形
/// (`Node::parent` は木の根から下り直すので、祖先の列を持つ走査は親を渡す)。
pub(crate) fn is_rust_shadowable_value_identifier_under(
    node: Node<'_>,
    parent: Option<Node<'_>>,
) -> bool {
    if node.kind() != "identifier" {
        return false;
    }
    let Some(parent) = parent else {
        return false;
    };
    !matches!(
        parent.kind(),
        "scoped_identifier"
            | "scoped_type_identifier"
            | "scoped_use_list"
            | "generic_type"
            | "type_arguments"
            | "type_binding"
            | "macro_invocation"
            | "macro_definition"
            | "attribute"
    )
}

/// Rust のパターンノードが `name` を束縛しているか。
///
/// binding だと構文上確定できる位置だけを辿る。`tuple_struct_pattern` / `struct_pattern`
/// の `type:` と `field_pattern` の `name:` は型名・フィールド名であって束縛ではないので
/// 辿らない。未知のパターン種別は辿らず `false` を返す (= 参照として残す安全側。
/// 束縛の取りこぼしは従来どおりの過大計上に戻るだけだが、逆に非束縛を束縛と誤れば
/// 本物の参照を消してしまう)。
///
/// パターンは `((((x,),),),)` のように任意に深く入れ子にできるので、再帰ではなく明示スタックで
/// 辿る (入れ子 1 段ごとに再帰するとスタックを使い切ってプロセスごと落ちる)。子は逆順に積み、
/// 再帰で辿った場合と同じ順に調べて、最初に束縛が見つかった時点で終える。
pub(crate) fn rust_pattern_binds_name(
    node: Node<'_>,
    name: &str,
    source: &[u8],
    cache: &RustPatternBindingCache,
) -> bool {
    let matches_name = |n: Node<'_>| n.utf8_text(source).is_ok_and(|text| text == name);
    let mut stack = vec![node];
    while let Some(node) = stack.pop() {
        let first = stack.len();
        let binds = match node.kind() {
            // `|tail|` / `|(_, tail)|` の束縛位置。
            //
            // パターン中の bare identifier は必ずしも束縛ではない — 単位構造体 (`|Unit| ()`)
            // や定数 (`|MAX| ()`) との照合も同じノードになり、こちらは束縛ではなく参照。
            "identifier" => {
                matches_name(node) && rust_pattern_name_is_binding(node, name, source, cache)
            }
            // `Foo { tail }` の shorthand。フィールド名は常に束縛なので命名規約の制約は不要
            "shorthand_field_identifier" => matches_name(node),
            // `Foo(tail)` / `Foo { .. }` の `type:` は型参照なので飛ばす
            "tuple_struct_pattern" | "struct_pattern" => {
                let type_node = node.child_by_field_name("type");
                let mut cursor = node.walk();
                stack.extend(
                    node.children(&mut cursor)
                        .filter(|child| type_node.is_none_or(|t| t.id() != child.id())),
                );
                false
            }
            // `Foo { key: tail }` は `pattern:` 側だけが束縛。shorthand なら `name:` が束縛
            "field_pattern" => match node.child_by_field_name("pattern") {
                Some(pattern) => {
                    stack.push(pattern);
                    false
                }
                None => node
                    .child_by_field_name("name")
                    .is_some_and(|n| n.kind() == "shorthand_field_identifier" && matches_name(n)),
            },
            // `|tail: u8|` は `parameter pattern: (identifier) type: (primitive_type)`
            "parameter" => {
                stack.extend(node.child_by_field_name("pattern"));
                false
            }
            // 束縛を包むだけのパターン。子をそのまま辿る
            "closure_parameters" | "tuple_pattern" | "slice_pattern" | "reference_pattern"
            | "ref_pattern" | "mut_pattern" | "captured_pattern" | "or_pattern" => {
                let mut cursor = node.walk();
                stack.extend(node.children(&mut cursor));
                false
            }
            _ => false,
        };
        if binds {
            return true;
        }
        stack[first..].reverse();
    }
    false
}

/// パターン中の bare identifier が「束縛」か「定数・単位構造体パターン」かを判定する。
///
/// Rust の単一 identifier パターンは名前解決後に const / static / 単位構造体 /
/// enum variant を指し得る (irrefutable path pattern)。`non_snake_case` /
/// `non_upper_case_globals` は lint であって強制ではないため、命名規約だけでは
/// 証明できない — `#![allow(non_upper_case_globals)] pub const tail: () = ();` に対する
/// `|tail: ()| ()` は束縛ではなく定数パターンで、束縛と誤れば本物の参照を消す。
///
/// 束縛と確定できない次のケースは束縛と判定しない (= 参照として残す安全側):
/// - 先頭の実文字が大文字 (慣習上ほぼ確実に定数・単位構造体・enum variant)
/// - 同一ファイル内に同名の const / static / 単位構造体 / 名前付き `use` がある
/// - 同一ファイルに glob import (`use foo::*;`) がある — 持ち込まれる名前が AST に
///   現れないため、ファイル内の情報だけでは定数パターンでないと確定できない
/// - ファイルルートを辿れない (判定不能)
///
/// **扱えない範囲**: 別ファイルにしか宣言が無く名前付き `use` も glob も無い経路
/// (`crate::other::tail` をフルパスで書かずに使うことは Rust ではできないので実害は
/// 限定的)、マクロ展開で生成される `const` (展開後の AST は持たない)。これらは
/// 束縛と誤判定して参照を消す可能性が残る。ファイル横断の名前解決が要るため
/// 現状の走査範囲では扱わない。
fn rust_pattern_name_is_binding(
    node: Node<'_>,
    name: &str,
    source: &[u8],
    cache: &RustPatternBindingCache,
) -> bool {
    if !rust_pattern_name_is_binding_style(node, source) {
        return false;
    }
    let Some(root) = rust_file_root(node) else {
        return false;
    };
    !cache.declares_non_binding_name(root, name, source)
}

/// `rust_file_declares_non_binding_name` の名前別メモ。
///
/// 判定は closure 配下の同名識別子ごとに走るため、素朴に呼ぶと
/// 「大きな closure 内で同じパラメータを多数使う」ケースでファイル全走査が
/// 参照数だけ繰り返され最悪 O(N²) になる。
///
/// **寿命は 1 回の walk (= 1 ファイル) に閉じる**。`source` のポインタや長さを
/// キーにした thread_local だと、allocator / mmap が同サイズの次ファイルへ同じ
/// アドレスを再利用したときに前ファイルの判定を誤用し、「glob import が無い」と
/// 記録された結果を glob import のあるファイルで使ってしまう (今回塞いだ経路が
/// そのまま復活する)。walk のスコープに持たせれば ABA を構造的に排除できる。
#[derive(Default)]
pub(crate) struct RustPatternBindingCache {
    results: std::cell::RefCell<std::collections::HashMap<String, bool>>,
}

impl RustPatternBindingCache {
    fn declares_non_binding_name(&self, root: Node<'_>, name: &str, source: &[u8]) -> bool {
        if let Some(hit) = self.results.borrow().get(name) {
            return *hit;
        }
        let result = rust_file_declares_non_binding_name(root, name, source);
        self.results.borrow_mut().insert(name.to_string(), result);
        result
    }
}

/// パターン中の識別子が「束縛の命名規約」に従っているか (先頭の実文字が大文字でない)。
fn rust_pattern_name_is_binding_style(node: Node<'_>, source: &[u8]) -> bool {
    node.utf8_text(source).is_ok_and(|text| {
        // 先頭の `_` は「未使用」を示す接頭辞で名前空間を変えないため読み飛ばす。
        // `_Unit` のような leading underscore 付きの単位構造体パターンを束縛と誤れば
        // 本物の参照を消す (先頭 1 文字だけを見ると `_` が小文字扱いになる)。
        // すべて `_` の名前は実文字が無いので束縛と判定しない (安全側)。
        text.chars()
            .find(|c| *c != '_')
            .is_some_and(|first| !first.is_uppercase())
    })
}

/// `node` が属するファイルのルート (`source_file`) を返す。
fn rust_file_root(node: Node<'_>) -> Option<Node<'_>> {
    let mut current = node;
    while let Some(parent) = current.parent() {
        current = parent;
    }
    (current.kind() == "source_file").then_some(current)
}

/// 同一ファイル内に `name` を「パターン位置で束縛ではなくする」宣言があるか。
///
/// const / static / 単位構造体 (body を持たない `struct X;`) はパターン位置で
/// 定数パターンになる。名前付き `use` で持ち込まれた名前も同様 (外部の const /
/// unit struct / enum variant かもしれず、ファイル内では確定できない)。
/// **glob import (`use foo::*;`) はファイル内に該当名が一切現れないまま定数を
/// 持ち込むため、存在するだけで全ての名前について判定を諦める** (テストモジュールの
/// `use super::*;` で広く該当するが、安全側 = 従来どおりの過大計上に戻るだけ)。
/// いずれかに該当したら束縛判定を諦める (fail-closed)。
///
/// ファイル全体を辿るので、子 1 段ごとに再帰すると深い式を持つファイル 1 つで
/// スタックが溢れる (refs / impact / dead-code の件数集計ごと落ちていた)。反復で辿る。
pub(crate) fn rust_file_declares_non_binding_name(
    root: Node<'_>,
    name: &str,
    source: &[u8],
) -> bool {
    use crate::engine::tree_walk::{Children, any_node};
    any_node(root, Children::All, |node| match node.kind() {
        // `use foo::*;` は持ち込む名前が AST に現れないため、対象名が定数パターン
        // でないことを確定できない。
        "use_wildcard" => true,
        "const_item" | "static_item" => {
            node.child_by_field_name("name")
                .and_then(|n| n.utf8_text(source).ok())
                == Some(name)
        }
        // 単位構造体 (`struct X;`) だけがパターン位置で定数パターンになる。
        // フィールドを持つ struct はパターンに `X { .. }` / `X(..)` が要る。
        "struct_item" => {
            node.child_by_field_name("body").is_none()
                && node
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(source).ok())
                    == Some(name)
        }
        // `use foo::tail;` で持ち込まれた名前は外部の const / unit struct / variant
        // かもしれず、ファイル内では確定できない。
        "use_declaration" => node.utf8_text(source).is_ok_and(|text| {
            text.split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|seg| seg == name)
        }),
        _ => false,
    })
}

/// Rust の属性引数で文字列値を識別子/パス参照として解釈すべきキー。
/// serde 系の `#[serde(serialize_with = "path::to::fn")]` 形式を想定する。
const RUST_ATTR_STRING_REF_KEYS: &[&str] = &[
    "serialize_with",
    "deserialize_with",
    "with",
    "skip_serializing_if",
    "try_from",
    "from",
    "into",
    // `#[serde(default = "default_port")]` の関数は serde の derive が呼ぶ。数えないと
    // 属性からしか使われない関数を dead と報告する (消すとコンパイルできない)。
    // 値の無い `#[serde(default)]` は文字列を持たないので影響しない。
    "default",
];

/// `string_content` ノードが Rust の serde 系属性値として現れるかを判定する。
/// 構造: `attribute > token_tree > identifier "=" string_literal > string_content`
fn is_rust_attribute_ref_string(node: Node<'_>, source: &[u8]) -> bool {
    let Some(string_literal) = node.parent() else {
        return false;
    };
    if string_literal.kind() != "string_literal" {
        return false;
    }
    let Some(token_tree) = string_literal.parent() else {
        return false;
    };
    if token_tree.kind() != "token_tree" {
        return false;
    }

    // token_tree の直下兄弟で `identifier "=" string_literal` の並びを検出する。
    let mut cursor = token_tree.walk();
    let mut prev_prev: Option<Node> = None;
    let mut prev: Option<Node> = None;
    for child in token_tree.children(&mut cursor) {
        if child.id() == string_literal.id() {
            let Some(eq) = prev else {
                return false;
            };
            if eq.kind() != "=" {
                return false;
            }
            let Some(key) = prev_prev else {
                return false;
            };
            // `default` は Rust の文脈依存キーワードで、token tree の中では `identifier` では
            // なく無名のキーワードトークンになる。無名のトークンもテキストで照合する。
            if key.kind() != "identifier" && key.is_named() {
                return false;
            }
            let Ok(key_text) = key.utf8_text(source) else {
                return false;
            };
            return RUST_ATTR_STRING_REF_KEYS.contains(&key_text);
        }
        prev_prev = prev;
        prev = Some(child);
    }
    false
}

/// "Option::is_none" を [("Option", 0), ("is_none", 8)] のように (segment, byte offset) で分割する。
pub(crate) fn split_path_segments(text: &str) -> Vec<(&str, usize)> {
    let mut results = Vec::new();
    let mut offset = 0usize;
    for seg in text.split("::") {
        if !seg.is_empty() {
            results.push((seg, offset));
        }
        offset += seg.len() + 2; // "::"
    }
    results
}

/// Rust 属性の string_content から (segment, row, col) を列挙する。
/// 非 Rust やパターンに合わない場合は空 Vec を返す。
pub(crate) fn rust_attr_string_ref_segments<'a>(
    node: Node<'_>,
    source: &'a [u8],
    lang_id: LangId,
) -> Vec<(&'a str, usize, usize)> {
    if lang_id != LangId::Rust || node.kind() != "string_content" {
        return Vec::new();
    }
    if !is_rust_attribute_ref_string(node, source) {
        return Vec::new();
    }
    let Ok(text) = node.utf8_text(source) else {
        return Vec::new();
    };
    let base = node.start_position();
    split_path_segments(text)
        .into_iter()
        .map(|(seg, off)| (seg, base.row, base.column + off))
        .collect()
}

/// Rust: 宣言の `name` フィールドと一致する識別子だけを `Definition` とみなす。
///
/// 旧実装は汎用の parent/grandparent 走査 (`is_ancestor_kind_definition_context`) で、
/// 親が定義ノードでありさえすれば無条件に def としていた。tree-sitter-rust では
/// 戻り値型・型注釈・型エイリアスの右辺がいずれも定義ノードの**直接の子**なので、
/// これらが軒並み def に化けていた:
///
/// ```text
/// pub fn make() -> Outcome {}   // function_item の return_type
/// pub const C: Outcome = ...;   // const_item の type
/// pub type Alias = Outcome;     // type_item の type (右辺)
/// impl Runner for Engine {}     // impl_item の trait / type
/// ```
///
/// 実測では定義 1 箇所の型に対し `refs` が def を 5 件返し、`impl Trait for Type` の
/// 両識別子が def 扱いになることで**実装されている trait が dead-code に出た**
/// (live を dead と断定する最悪方向の誤り)。JS/TS・Go・Java・C#・Swift・Kotlin・
/// Python で同型の誤判定を潰した判定 (`is_name_field_definition_context` ほか) の
/// Rust 版にあたる。
///
/// `impl_item` は **name フィールドを持たない** ため常に false を返す。`impl` 行に
/// 現れる trait 名も型名も「既存の宣言を名指しする参照」であって定義位置ではない。
/// これにより `impl` されているだけの型・trait が参照ありと数えられるが、これは
/// 「参照を過大に数える = dead と断定しない」保守側であり、他言語で基底クラス位置を
/// Reference として数えている扱いとも揃う。
///
/// grandparent 経由の救済は入れない。Rust の定義ノードは `impl_item` を除き全て
/// `name` を直接子に持つことを `astro-sight ast --full` で確認済みで、grandparent を
/// 許すと supertrait (`trait Child: Parent` の `trait_bounds` 経由) や型引数が
/// 再び def に化けるリスクだけが残る。
///
/// 関数パラメータ (`parameters > parameter`) と struct フィールド
/// (`field_declaration_list > field_declaration`)、enum バリアント
/// (`enum_variant_list > enum_variant`) は親も祖父も定義ノードにならないため、
/// 旧実装でも本実装でも Reference のまま (既存挙動を変えない)。
pub(crate) fn is_rust_definition_context(node: Node<'_>, definition_kinds: &[&str]) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    if !definition_kinds.contains(&parent.kind()) {
        return false;
    }
    // impl_item は宣言名を持たない (trait: / type: のみ) ため def 位置が存在しない。
    if parent.kind() == "impl_item" {
        return false;
    }
    parent
        .child_by_field_name("name")
        .is_some_and(|name| name.id() == node.id())
}
