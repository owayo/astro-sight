use tree_sitter::Node;

use crate::language::LangId;
use crate::models::location::Range;

use super::node_for_symbol_range;

/// Rust のシンボルが trait impl ブロックに属しているかを判定する。
/// trait impl メソッドは trait dispatch 経由で呼ばれるため、cross-file refs
/// 検索では caller を追跡できず、dead-code 判定でスキップする必要がある。
pub(crate) fn is_trait_impl_method_rust(root: Node, symbol_range: &Range) -> bool {
    let Some(node) = node_for_symbol_range(root, symbol_range) else {
        return false;
    };

    let mut parent = node.parent();
    while let Some(p) = parent {
        if p.kind() == "impl_item" {
            return p.child_by_field_name("trait").is_some();
        }
        parent = p.parent();
    }
    false
}

/// C/C++ で、実関数の本体ブロック (compound_statement) の内側にネストして出現する
/// function_definition かどうかを判定する。
///
/// tree-sitter-cpp はマクロ呼び出し `BOOST_FOREACH(...) { ... }` 等を function_definition
/// として誤パースすることがあり、それらは実関数 body の内側に偽の関数定義として現れる。
/// トップレベル / namespace / class・struct 直下の本物の定義は、祖先が translation_unit /
/// declaration_list / field_declaration_list であって compound_statement ではないため
/// false を返す。GNU C の nested function を見逃す程度の false negative は許容する。
pub(crate) fn is_cpp_nested_function(root: Node, symbol_range: &Range) -> bool {
    let Some(node) = node_for_symbol_range(root, symbol_range) else {
        return false;
    };
    let mut parent = node.parent();
    while let Some(p) = parent {
        if p.kind() == "compound_statement" {
            return true;
        }
        parent = p.parent();
    }
    false
}

/// C/C++ の struct/class/union/enum が本体 (フィールド/列挙子リスト) を持たない前方宣言かを
/// 判定する。
///
/// `struct st_mysql;` や `typedef struct st_mysql MYSQL;` の `st_mysql`、`enum E : int;` の
/// ような opaque タグ / 前方宣言は「定義」ではなく宣言であり、dead-code (未使用定義の検出) や
/// API 変更の対象にすべきではない。本体 (field_declaration_list / enumerator_list) を持つ
/// 定義のみを残すために使う (Issue #11: typedef underlying tag の dead 誤検出対策)。
pub(crate) fn is_cpp_forward_declaration(root: Node, symbol_range: &Range) -> bool {
    let Some(node) = node_for_symbol_range(root, symbol_range) else {
        return false;
    };
    // symbol_range は specifier (struct_specifier 等) を指すこともあれば、name identifier を
    // 指すこともある。specifier ノードを特定する。
    let specifier = if is_cpp_type_specifier_kind(node.kind()) {
        Some(node)
    } else {
        node.parent()
            .filter(|p| is_cpp_type_specifier_kind(p.kind()))
    };
    match specifier {
        Some(s) => !cpp_specifier_has_body(s),
        None => false,
    }
}

fn is_cpp_type_specifier_kind(kind: &str) -> bool {
    matches!(
        kind,
        "struct_specifier" | "class_specifier" | "union_specifier" | "enum_specifier"
    )
}

/// C/C++ の型 specifier が本体 (field_declaration_list / enumerator_list) を持つか判定する。
fn cpp_specifier_has_body(specifier: Node) -> bool {
    let mut cursor = specifier.walk();
    for child in specifier.children(&mut cursor) {
        if matches!(child.kind(), "field_declaration_list" | "enumerator_list") {
            return true;
        }
    }
    false
}

/// C/C++ の dead-code liveness 補助情報を集める。
///
/// `(シンボル名, 追加 liveness 名のリスト)` を返す。dead 候補の生存判定で、元のシンボル名に
/// 加えてこれらの追加名のいずれかが参照されていれば live とみなすために使う (Issue #11/#12)。
///
/// - enum 型: enum 名 → 列挙子名のリスト (列挙子のいずれかが参照されていれば enum は live)
/// - typedef struct/union/enum: underlying tag 名 → alias 名 (alias が参照されていれば tag は live)
pub(crate) fn collect_cpp_dead_liveness_aliases(
    root: Node<'_>,
    source: &[u8],
    lang_id: LangId,
) -> Vec<(String, Vec<String>)> {
    if !matches!(lang_id, LangId::C | LangId::Cpp) {
        return Vec::new();
    }
    let mut result = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "enum_specifier" => {
                if let Some(name_node) = node.child_by_field_name("name")
                    && let Ok(enum_name) = name_node.utf8_text(source)
                {
                    let enumerators = collect_cpp_enumerator_names(node, source);
                    if !enumerators.is_empty() {
                        result.push((enum_name.to_string(), enumerators));
                    }
                }
            }
            "type_definition" => {
                if let Some(pair) = extract_cpp_typedef_tag_aliases(node, source) {
                    result.push(pair);
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    result
}

/// enum_specifier の body から列挙子名を集める。
fn collect_cpp_enumerator_names(enum_specifier: Node<'_>, source: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    let Some(body) = enum_specifier.child_by_field_name("body") else {
        return names;
    };
    let mut cursor = body.walk();
    for child in body.children(&mut cursor) {
        if child.kind() == "enumerator"
            && let Some(name_node) = child.child_by_field_name("name")
            && let Ok(n) = name_node.utf8_text(source)
        {
            names.push(n.to_string());
        }
    }
    names
}

/// type_definition から `(underlying tag 名, alias 名リスト)` を抽出する。
/// type フィールドが struct/union/enum specifier で name (tag) を持つ場合のみ Some。
fn extract_cpp_typedef_tag_aliases(
    type_definition: Node<'_>,
    source: &[u8],
) -> Option<(String, Vec<String>)> {
    let type_node = type_definition.child_by_field_name("type")?;
    if !matches!(
        type_node.kind(),
        "struct_specifier" | "union_specifier" | "enum_specifier"
    ) {
        return None;
    }
    let tag_name = type_node
        .child_by_field_name("name")?
        .utf8_text(source)
        .ok()?
        .to_string();
    // 複数 declarator (`typedef struct S {} A, *B;`) の全 alias 名を集める (codex 指摘 2)。
    let mut aliases = Vec::new();
    let mut cursor = type_definition.walk();
    for decl in type_definition.children_by_field_name("declarator", &mut cursor) {
        if let Some(alias) = cpp_declarator_name(decl, source) {
            aliases.push(alias);
        }
    }
    if aliases.is_empty() {
        return None;
    }
    Some((tag_name, aliases))
}

/// typedef の declarator から alias 名を取り出す (pointer/array declarator を剥がす)。
///
/// 宣言子は `typedef struct s ****p;` のように任意に深く入れ子にできるので、
/// 1 段ごとに再帰せずループで剥がす。
fn cpp_declarator_name(decl: Node<'_>, source: &[u8]) -> Option<String> {
    let mut decl = decl;
    loop {
        match decl.kind() {
            "type_identifier" | "identifier" => {
                return decl.utf8_text(source).ok().map(|s| s.to_string());
            }
            _ => decl = decl.child_by_field_name("declarator")?,
        }
    }
}

/// C/C++ の関数名の祖先 `ancestors` (根から親まで) から、本体を持つ `function_definition` の位置を探す。
/// pointer_declarator / reference_declarator / qualified_identifier を経由する。
/// 宣言 (`declaration` / `field_declaration` / `parameter_declaration`) に先に
/// 到達した場合は本体を持たない宣言なので `None` を返す (シンボル非採用)。
pub(super) fn cpp_enclosing_function_definition(ancestors: &[Node<'_>]) -> Option<usize> {
    for (index, outer) in ancestors.iter().enumerate().rev() {
        match outer.kind() {
            "function_definition" => return Some(index),
            // 純粋仮想関数 (`virtual int f() = 0;`) は、本体のある定義がどこにも無い。
            "field_declaration" => {
                return cpp_is_pure_virtual_declaration(*outer).then_some(index);
            }
            "declaration" | "parameter_declaration" => return None,
            _ => {}
        }
    }
    None
}

/// 関数の宣言 `field_declaration` が、純粋仮想関数 (`= 0`) か。
fn cpp_is_pure_virtual_declaration(field_declaration: Node<'_>) -> bool {
    field_declaration
        .child_by_field_name("default_value")
        .is_some_and(|value| value.kind() == "number_literal")
}

/// 本体の無い `struct x`・`class x`・`enum x` が、変数・引数・戻り値などの型として書いたものか。
/// 前方宣言 (`struct x;`・`typedef struct x x;`・`template <class T> class x;`) は宣言として残す。
/// `parent` は `specifier` の親。
pub(super) fn cpp_is_type_use(specifier: Node<'_>, parent: Option<Node<'_>>) -> bool {
    if specifier.child_by_field_name("body").is_some() {
        return false;
    }
    let Some(parent) = parent else {
        return false;
    };
    let is_type = parent.child_by_field_name("type") == Some(specifier);
    is_type
        && match parent.kind() {
            "type_definition" => false,
            // 宣言子が無ければ、型だけの宣言になる。
            "declaration" | "field_declaration" => {
                parent.child_by_field_name("declarator").is_some()
            }
            _ => true,
        }
}

/// C++ のクラス外定義の宣言子 (`a::b::C::name`) の、末尾の名前。デストラクター・演算子・テンプレート引数の
/// 付いた名前は `None`。
pub(super) fn cpp_qualified_declarator_name(
    qualified: Node<'_>,
) -> Option<(Node<'_>, Option<Node<'_>>)> {
    let mut node = qualified;
    let mut owner = None;
    while node.kind() == "qualified_identifier" {
        owner = node.child_by_field_name("scope");
        node = node.child_by_field_name("name")?;
    }
    (node.kind() == "identifier").then_some((node, owner))
}

/// C++: メソッドの可視性を `access_specifier` から判定する。
/// クラス/構造体の外 (namespace / global スコープの自由関数・クラス外定義) は公開扱い。
/// `class` のデフォルトは private、`struct` のデフォルトは public。
/// 直近の `public:` / `protected:` 配下は公開、`private:` 配下は非公開。
pub(super) fn is_exported_cpp(node: Node<'_>, source: &[u8]) -> bool {
    // メソッド定義 (function_definition) を起点にする。純粋仮想関数は本体が無く、`node` が宣言になる。
    let mut method = node;
    while method.kind() != "function_definition" && node.kind() != "field_declaration" {
        match method.parent() {
            Some(p) => method = p,
            None => return true, // 関数定義が見つからない → 保守的に公開
        }
    }
    // 直近の囲い specifier (class/struct) を探す。access_specifier は
    // field_declaration_list の直接子なので、走査中に「parent が
    // field_declaration_list である祖先」(直接メンバなら method 自身、template
    // メンバなら template_declaration) を member_anchor として保持する。
    // method 自身から prev_sibling を辿ると template メンバで access_specifier に
    // 届かず class デフォルト private に誤判定する。
    let mut cur = method;
    let mut member_anchor = method;
    let default_public = loop {
        match cur.parent() {
            Some(p) => match p.kind() {
                "class_specifier" => break false, // class: default private
                "struct_specifier" => break true, // struct: default public
                // union も struct と同じく default public。列挙しないと union のメンバが
                // translation_unit まで抜けて `None => return true` に落ち、
                // access_specifier の走査自体が行われず `private:` 配下も公開扱いになる。
                "union_specifier" => break true,
                _ => {
                    if p.kind() == "field_declaration_list" {
                        member_anchor = cur;
                    }
                    cur = p;
                }
            },
            None => return true, // クラス外 (自由関数・クラス外定義) は公開
        }
    };
    // member_anchor の直前の兄弟を遡って直近の access_specifier を探す
    let mut sibling = member_anchor.prev_sibling();
    while let Some(s) = sibling {
        if s.kind() == "access_specifier" {
            let txt = s.utf8_text(source).unwrap_or("");
            return txt.starts_with("public") || txt.starts_with("protected");
        }
        sibling = s.prev_sibling();
    }
    default_public
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;

    /// 修正前の再帰版 (浅い入力でだけ使う参照実装)。
    fn cpp_declarator_name_recursive(decl: Node<'_>, source: &[u8]) -> Option<String> {
        match decl.kind() {
            "type_identifier" | "identifier" => decl.utf8_text(source).ok().map(|s| s.to_string()),
            _ => decl
                .child_by_field_name("declarator")
                .and_then(|d| cpp_declarator_name_recursive(d, source)),
        }
    }

    /// typedef の alias 名の取り出しは、ループ版と再帰版で一致する
    /// (ポインタ・配列・関数ポインタ・括弧の宣言子を含む)。
    #[test]
    fn cpp_declarator_name_matches_recursive_version() {
        let source = "typedef struct s { int v; } s_t, *s_p, **s_pp, s_arr[3], (*s_fn)(int), *(*s_nested)[2];\n\
                      typedef enum { RED } color_t, *color_p;\n\
                      typedef int (*cb_t)(void);\n";
        for lang in [LangId::C, LangId::Cpp] {
            let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
            let root = tree.root_node();
            let mut cursor = root.walk();
            let mut compared = 0;
            for definition in root.named_children(&mut cursor) {
                let mut inner = definition.walk();
                for decl in definition.children_by_field_name("declarator", &mut inner) {
                    assert_eq!(
                        cpp_declarator_name(decl, source.as_bytes()),
                        cpp_declarator_name_recursive(decl, source.as_bytes()),
                        "{lang:?}: {:?}",
                        decl.utf8_text(source.as_bytes())
                    );
                    compared += 1;
                }
            }
            assert_eq!(compared, 9, "{lang:?}");
        }
    }

    /// typedef の宣言子が深く入れ子になっていても (`typedef struct node {..} ****…p;`)、
    /// alias 名の取り出しがスタックを使い切らない。子プロセスの 256 KiB のスタックで
    /// 2 万段のポインタ宣言子を辿って alias を見つける (再帰版はここで溢れて子プロセスごと落ちる)。
    #[test]
    fn cpp_declarator_name_handles_deep_pointer_declarators() {
        crate::engine::tree_walk::run_deep_test_isolated(
            module_path!(),
            "cpp_declarator_name_handles_deep_pointer_declarators",
            || {
                let source = format!(
                    "typedef struct node {{ int v; }} {}node_p;\n",
                    "*".repeat(20_000)
                );
                let tree = parser::parse_source(source.as_bytes(), LangId::C).unwrap();
                assert_eq!(
                    collect_cpp_dead_liveness_aliases(
                        tree.root_node(),
                        source.as_bytes(),
                        LangId::C
                    ),
                    vec![("node".to_string(), vec!["node_p".to_string()])]
                );
            },
        );
    }
}
