//! identifier が定義コンテキストにあるかの言語別判定。
//!
//! 言語ごとの分岐は本モジュールの [`is_definition_context`] /
//! [`definition_node_kinds`] に集約する。文法差が大きく判定が長くなる C/C++・PHP・
//! Ruby・Rust は言語別サブモジュールへ分け、そこに当該言語の参照解析ヘルパー
//! (case 折りたたみ規則・文字列由来の synthetic 参照源) も同居させる。
//!
//! [`definition_node_kinds`] は `LangId` を全列挙し `_` catch-all を置かない。
//! 汎用スライスの流用や grammar の改称に追随できていない場合、エラーにならず
//! 「1 つもマッチせず参照が 0 件」という静かな壊れ方をするため。

pub(crate) mod bash;
pub(crate) mod cpp;
pub(crate) mod php;
pub(crate) mod ruby;
pub(crate) mod rust;
pub(crate) mod rust_format;

use tree_sitter::Node;

use crate::engine::callable_contract::function_variable_name;
use crate::language::LangId;

use cpp::{is_cpp_definition_context, is_cpp_standalone_forward_declaration_tag_name};
use php::is_php_definition_context;
use ruby::is_ruby_definition_context;
use rust::is_rust_definition_context;

/// この identifier ノードが定義コンテキストにあるかを判定する。`ancestors` は `node` の祖先 (根 → 親の順)。
/// `Node::parent` は木の根から下り直すので、走査の持つ列を使う。
///
/// `LangId` を全列挙し `_` catch-all を置かない。言語追加時にコンパイルエラーで
/// 「どの判定に載せるか」を必ず決めさせるため (`definition_node_kinds` と同じ方針)。
pub(crate) fn is_definition_context(
    node: Node<'_>,
    ancestors: &[Node<'_>],
    definition_kinds: &[&str],
    lang_id: LangId,
) -> bool {
    // クラスの `onTick = (step) => …` と、Go の `var Scale = func(…)`。
    if let Some(&parent) = ancestors.last()
        && function_variable_name(parent, lang_id) == Some(node)
    {
        return true;
    }
    match lang_id {
        LangId::Ruby => is_ruby_definition_context(node, ancestors),
        LangId::Php => is_php_definition_context(node, ancestors.last().copied()),
        // 分割代入の束縛 (`const { a: { b: bb }, c = x, ...rest } = obj` の bb / rest) は
        // 宣言の name から 2 段以上離れるため name フィールド判定だけでは届かず、
        // 自分自身への参照として数えられて dead を見逃していた (深さ 1 の `const [x] = ..`
        // だけが def になる非対称もあった)。default 値・computed key の識別子は参照のまま。
        LangId::Typescript | LangId::Tsx | LangId::Javascript => {
            is_name_field_definition_context(node, ancestors, definition_kinds)
                || crate::engine::js_binding_pattern::is_declarator_pattern_binding(node, ancestors)
        }
        LangId::Python => is_python_definition_context(node, ancestors, definition_kinds),
        LangId::Zig => is_zig_definition_context(node, ancestors, definition_kinds),
        LangId::C | LangId::Cpp => is_cpp_definition_context(node, ancestors),
        LangId::Go => is_go_definition_context(node, ancestors, definition_kinds),
        LangId::Java | LangId::CSharp => {
            is_name_field_definition_context(node, ancestors, definition_kinds)
        }
        LangId::Swift => is_swift_definition_context(node, ancestors, definition_kinds),
        LangId::Kotlin => is_kotlin_definition_context(node, ancestors, definition_kinds),
        LangId::Rust => is_rust_definition_context(node, ancestors, definition_kinds),
        // 未移行: 汎用の parent/grandparent 走査。型注釈位置の識別子を def と誤判定する
        // 既知の欠陥を持つが、言語ごとに実ノード名とフィールド構成を確認するまで倒さない。
        LangId::Bash | LangId::Xojo => {
            is_ancestor_kind_definition_context(ancestors, definition_kinds)
        }
    }
}

/// 未移行言語向けの汎用判定 (親または祖父が定義ノードなら def)。
///
/// 型注釈位置 (戻り値型・基底クラス) の識別子を祖父ノード経由で def と誤判定するため、
/// 言語ごとの実ノード名を確認しながら順次 name 一致方式へ置き換えていく。
fn is_ancestor_kind_definition_context(ancestors: &[Node<'_>], definition_kinds: &[&str]) -> bool {
    let Some(&parent) = ancestors.last() else {
        return false;
    };
    if definition_kinds.contains(&parent.kind()) {
        return true;
    }
    let mut outer = ancestors.iter().rev();
    outer
        .nth(1)
        .is_some_and(|grandparent| definition_kinds.contains(&grandparent.kind()))
}

pub(crate) fn is_ignored_identifier_context(
    node: Node<'_>,
    ancestors: &[Node<'_>],
    lang_id: LangId,
) -> bool {
    match lang_id {
        LangId::C | LangId::Cpp => is_cpp_standalone_forward_declaration_tag_name(node, ancestors),
        // shorthand の束縛パターン (`{ x }`) は変数宣言の束縛位置だけを定義として出し、
        // それ以外 (関数パラメータ・`for (const { x } of ..)`・代入式 `({ x } = obj)`) は
        // 従来どおり参照にも定義にも数えない。参照として数えると、無関係な関数の
        // パラメータ名で dead-code が fail-open する。
        LangId::Javascript | LangId::Typescript | LangId::Tsx => {
            node.kind() == "shorthand_property_identifier_pattern"
                && !crate::engine::js_binding_pattern::is_declarator_pattern_binding(
                    node, ancestors,
                )
        }
        _ => false,
    }
}

/// 定義ノードが `name` フィールドを持つ文法で、識別子が「宣言の `name` フィールド」
/// であるときだけ `Definition` とみなす。JS/TS/TSX・Go・Java・C# が使う
/// (Swift は `name` フィールドが宣言名と戻り値型で重複するため専用の
/// [`is_swift_definition_context`])。
///
/// 単純な parent/grandparent 走査では `function parseExcel(): ExcelParseResult {}` の
/// `ExcelParseResult` (戻り値型) や `class A extends B {}` の `B` が grandparent
/// `function_declaration` / `class_declaration` 等にぶら下がって def と誤判定される。
/// これにより dead-code 判定で「型が ref されているのに def しか見つからない」状況が
/// 発生する (例: `excel-service.ts` で戻り値型 `ExcelParseResult` が dead 扱いになる)。
/// PHP と同じく `name` フィールドの一致を要求し、return_type / extends_clause 等の中の
/// 識別子は ref として分類する。
///
/// 各言語で戻り値型・基底クラスがぶら下がる位置 (`astro-sight ast` で確認済み):
/// - Go: `function_declaration` / `method_declaration` の `result:` が直接子
/// - Java: `method_declaration` の `type:` が直接子、`class_declaration` の
///   `superclass:` は `superclass` ノードを挟む
/// - C#: `method_declaration` の `returns:` が直接子、`class_declaration` の基底型は
///   `base_list` を挟む
fn is_name_field_definition_context(
    node: Node<'_>,
    ancestors: &[Node<'_>],
    definition_kinds: &[&str],
) -> bool {
    let Some(&parent) = ancestors.last() else {
        return false;
    };

    // parent が定義ノード: name フィールド一致を要求
    if definition_kinds.contains(&parent.kind()) {
        if let Some(name_node) = parent.child_by_field_name("name")
            && name_node.id() == node.id()
        {
            return true;
        }
        return false;
    }

    // grandparent が定義ノード: parent 経由で name フィールドに到達するときのみ def 扱い
    // (例: `variable_declarator > identifier` の identifier は def、
    //      `function_declaration > return_type > type_identifier` は ref)
    //
    // `computed_property_name` だけは除外する。`name_node.id() == parent.id()` は
    // 分割代入パターンのように「束縛を包むノード」を想定した条件だが、
    // `class A { [SOME_KEY]() {} }` の method_definition も name フィールドが
    // computed_property_name になるため該当してしまう。これは束縛を包むノードではなく
    // **定数を読む式**なので、中の識別子は Reference。
    // (同じ class の `[OTHER_KEY] = 2` は field_definition 側の経路を通り元から ref)
    if let Some(grandparent) = ancestors.iter().rev().nth(1)
        && definition_kinds.contains(&grandparent.kind())
        && parent.kind() != "computed_property_name"
        && let Some(name_node) = grandparent.child_by_field_name("name")
        && (name_node.id() == node.id() || name_node.id() == parent.id())
    {
        return true;
    }
    false
}

/// `parent` の最初の identifier 系の子が `node` かどうかを返す。
///
/// `name` フィールドを持たない宣言ノード (Kotlin の各宣言、Go の `package_clause`) で
/// 宣言名の位置を特定する。素朴な `name` 一致判定だけだと、これらの宣言名そのものが
/// def から漏れて「定義が 1 つも無い」という逆向きの誤りになる。
fn first_identifier_child_matches(parent: Node<'_>, node: Node<'_>) -> bool {
    let mut cursor = parent.walk();
    for child in parent.children(&mut cursor) {
        if is_identifier_kind(child.kind()) {
            return child.id() == node.id();
        }
    }
    false
}

/// Go: 宣言の `name` フィールド一致を要求する。
///
/// `package_clause` (`package main` の `main`) だけは `name` フィールドを持たず
/// `package_identifier` が直接ぶら下がるため、最初の identifier 子を名前位置とする
/// (Zig の `variable_declaration` と同型の例外)。
fn is_go_definition_context(
    node: Node<'_>,
    ancestors: &[Node<'_>],
    definition_kinds: &[&str],
) -> bool {
    if let Some(&parent) = ancestors.last()
        && parent.kind() == "package_clause"
    {
        return first_identifier_child_matches(parent, node);
    }
    is_name_field_definition_context(node, ancestors, definition_kinds)
}

/// Swift: 宣言名は「`name` フィールドのうち identifier 系のノード」で判定する。
///
/// tree-sitter-swift の `function_declaration` は関数名と戻り値型の**双方**を `name`
/// フィールドで返す。`enum_entry` は複数の case 名を `name` として返す。
/// すべての `name` を調べ、identifier 系だけを定義にする (戻り値型は
/// `user_type` で identifier 系ではない)。
fn is_swift_definition_context(
    node: Node<'_>,
    ancestors: &[Node<'_>],
    definition_kinds: &[&str],
) -> bool {
    if is_swift_property_pattern_binding(node, ancestors) {
        return true;
    }
    let Some(&parent) = ancestors.last() else {
        return false;
    };
    if !definition_kinds.contains(&parent.kind()) {
        return false;
    }
    let mut cursor = parent.walk();
    parent
        .children_by_field_name("name", &mut cursor)
        .any(|child| is_identifier_kind(child.kind()) && child.id() == node.id())
}

/// プロパティ宣言の `name: (pattern ...)` が束縛する識別子だけを def にする。
/// タプルのラベルや型注釈・初期化子は pattern の束縛位置ではない。
fn is_swift_property_pattern_binding(node: Node<'_>, ancestors: &[Node<'_>]) -> bool {
    if node.kind() != "simple_identifier" {
        return false;
    }
    let mut outer = ancestors.iter().rev();
    let Some(mut pattern) = outer.next() else {
        return false;
    };
    if pattern.kind() != "pattern" {
        return false;
    }
    if let Some(bound) = pattern.child_by_field_name("bound_identifier") {
        if bound.id() != node.id() {
            return false;
        }
    } else if pattern.named_child_count() != 1
        || pattern
            .named_child(0)
            .is_none_or(|child| child.id() != node.id())
    {
        return false;
    }

    for parent in outer {
        if parent.kind() == "pattern" {
            pattern = parent;
            continue;
        }
        if !matches!(
            parent.kind(),
            "property_declaration" | "protocol_property_declaration"
        ) {
            return false;
        }
        let mut cursor = parent.walk();
        return parent
            .children_by_field_name("name", &mut cursor)
            .any(|name| name.id() == pattern.id());
    }
    false
}

/// Kotlin: tree-sitter-kotlin の宣言ノードは `name` フィールドを持たず、最初の
/// identifier 系の子が宣言名になる (`class_declaration (modifiers) (type_identifier)` /
/// `function_declaration (simple_identifier) …`)。
///
/// 戻り値型は `function_declaration` 直下の `user_type` を挟むため parent が定義ノードに
/// ならず ref に落ちる。継承 (`class Impl : Base()`) も `delegation_specifier >
/// constructor_invocation > user_type` と深いため従来から ref で、本判定でも変わらない。
fn is_kotlin_definition_context(
    node: Node<'_>,
    ancestors: &[Node<'_>],
    definition_kinds: &[&str],
) -> bool {
    let Some(&parent) = ancestors.last() else {
        return false;
    };
    if !definition_kinds.contains(&parent.kind()) {
        return false;
    }
    first_identifier_child_matches(parent, node)
}

/// Python: 宣言の `name` フィールドと、`parameters` 直下の bare パラメータ名だけを
/// `Definition` とみなす。
///
/// 汎用の parent/grandparent 走査では、型注釈位置の識別子が祖父ノード経由で def と
/// 誤判定される:
/// - `def f() -> Base:` → `function_definition > type > identifier` (祖父が定義ノード)
/// - `class Derived(Base):` → `class_definition > argument_list > identifier` (同上)
///
/// これらが def になると参照として数えられないため、dead-code で「基底クラス」
/// 「戻り値型でしか使われないクラス」が dead と報告され、`api.add` の `refs_internal`
/// も過小になる。JS/TS・Zig と同じく name フィールド一致を要求し、型注釈位置は ref
/// として分類する。
///
/// パラメータ名 (`def f(x)` の `x`) は宣言なので def のまま維持する。型付き
/// パラメータ (`def f(x: int)` の `x`) は `typed_parameter` を挟むため従来から def に
/// ならず、この非対称は本修正の対象外 (揃えるなら Python の binding 分類を
/// まとめて再設計する必要がある)。
///
/// `global x` / `nonlocal x` / `except E as e` / walrus / match capture /
/// lambda 引数 / PEP 695 の型パラメータは、いずれも parent・grandparent が定義ノードに
/// ならないため従来どおり ref のまま (本修正で分類は変わらない)。
fn is_python_definition_context(
    node: Node<'_>,
    ancestors: &[Node<'_>],
    definition_kinds: &[&str],
) -> bool {
    let Some(&parent) = ancestors.last() else {
        return false;
    };

    // `def foo` / `class Foo` の名前位置のみ def。return_type や superclasses は ref。
    if definition_kinds.contains(&parent.kind()) {
        return parent
            .child_by_field_name("name")
            .is_some_and(|name| name.id() == node.id());
    }

    if definition_kinds.contains(&"function_definition")
        && crate::engine::python_callable::lambda_binding_name(parent)
            .is_some_and(|name| name.id() == node.id())
    {
        return true;
    }

    // `def f(x)` の直接パラメータ。`parameters` フィールド経由であることまで確認する。
    if parent.kind() == "parameters"
        && let Some(function) = ancestors.iter().rev().nth(1)
        && function.kind() == "function_definition"
        && function
            .child_by_field_name("parameters")
            .is_some_and(|params| params.id() == parent.id())
    {
        return true;
    }

    false
}

/// Zig: 宣言の「名前位置」にある identifier だけを `Definition` とみなす。
///
/// tree-sitter-zig の AST では:
/// - `variable_declaration` は `name` フィールドが無く、`const` / `var` トークンの直後の
///   identifier が変数名
/// - `function_declaration` は `name`/`type`/`body` フィールドあり (戻り値型は `type`)
/// - `test_declaration` は最初の identifier/string が テスト名
/// - `struct_declaration` / `enum_declaration` 等は `name` フィールドあり
///
/// 単純な parent/grandparent 走査では `const Foo = bar()` の `bar` (右辺) や
/// `fn foo() ReturnType { ... }` の `ReturnType` (戻り値型) が def 誤判定される。
/// 各定義種別ごとに「名前位置」を厳密に判定し、それ以外の identifier は ref として返す。
///
/// tree-sitter-zig は文レベルの代入 (`counter += 1;` / `x = 5;` / `a, b = .{..};`) も
/// `variable_declaration` へ alias する (`_variable_declaration_expression_statement`)。
/// 代入先は既存変数への参照なので、「最初の identifier 子」で判定すると代入先が def に化け、
/// 書き込みでしか使われない変数が dead に出る。宣言は必ず `const` / `var` トークンの
/// 直後に名前を置く (`_variable_declaration_header`) ため、直前の兄弟トークンで判定する
/// (`extern "c" var x` / `a, const b = ..` の分割代入も同じ規則で扱える)。
fn is_zig_definition_context(
    node: Node<'_>,
    ancestors: &[Node<'_>],
    definition_kinds: &[&str],
) -> bool {
    let Some(&parent) = ancestors.last() else {
        return false;
    };
    if !definition_kinds.contains(&parent.kind()) {
        return false;
    }

    // 1. name フィールドが定義されている種別 (function_declaration, struct_declaration,
    //    enum_declaration, union_declaration) は name 一致を要求
    if let Some(name_node) = parent.child_by_field_name("name") {
        return name_node.id() == node.id();
    }

    // 2. variable_declaration は `const` / `var` トークン直後の identifier だけが名前位置。
    //    代入文 (`counter += 1;`) の代入先や右辺の identifier は ref として扱う。
    //    間に挟まり得る行コメント (`var // note\n x`、extras) は読み飛ばす。
    if parent.kind() == "variable_declaration" {
        if node.kind() != "identifier" {
            return false;
        }
        let mut prev = node.prev_sibling();
        while let Some(comment) = prev.filter(|p| p.kind() == "comment") {
            prev = comment.prev_sibling();
        }
        return prev.is_some_and(|prev| matches!(prev.kind(), "const" | "var"));
    }

    // 3. test_declaration は最初の identifier (or string) 子がテスト名。
    //    それ以降の identifier は ref として扱う。
    if parent.kind() == "test_declaration" {
        let mut cursor = parent.walk();
        for child in parent.children(&mut cursor) {
            if matches!(child.kind(), "identifier" | "string") {
                return child.id() == node.id();
            }
        }
    }

    false
}

/// 言語ごとの定義ノード種別を返す。
/// 静的スライスを返すことで毎回の Vec アロケーションを回避する。
pub(crate) fn definition_node_kinds(lang_id: LangId) -> &'static [&'static str] {
    match lang_id {
        LangId::Rust => &[
            "function_item",
            "function_signature_item", // trait メソッド宣言（ボディなし）
            "struct_item",
            "enum_item",
            "union_item",
            "trait_item",
            "impl_item",
            "const_item",
            "static_item",
            "type_item",
            "mod_item",
        ],
        LangId::C => &["function_definition", "struct_specifier", "enum_specifier"],
        LangId::Cpp => &[
            "function_definition",
            "struct_specifier",
            "class_specifier",
            "enum_specifier",
            "namespace_definition",
        ],
        LangId::Python => &["function_definition", "class_definition"],
        LangId::Javascript => &[
            "function_declaration",
            "generator_function_declaration",
            "class_declaration",
            "method_definition",
            "variable_declarator",
        ],
        LangId::Typescript | LangId::Tsx => &[
            "function_declaration",
            "generator_function_declaration",
            "class_declaration",
            "abstract_class_declaration",
            "method_definition",
            // `declare function` と、オーバーロードの宣言。
            "function_signature",
            "interface_declaration",
            "type_alias_declaration",
            "enum_declaration",
            "variable_declarator",
        ],
        LangId::Go => &[
            "package_clause",
            "function_declaration",
            "method_declaration",
            "type_spec",
            // `type Alias = Other` は type_spec ではなく type_alias
            "type_alias",
        ],
        LangId::Php => &[
            "function_definition",
            "class_declaration",
            "method_declaration",
            "interface_declaration",
            "enum_declaration",
            "trait_declaration",
        ],
        LangId::Java => &[
            "constructor_declaration",
            "method_declaration",
            "class_declaration",
            "record_declaration",
            "interface_declaration",
            "enum_declaration",
        ],
        LangId::Kotlin => &[
            "function_declaration",
            "class_declaration",
            "object_declaration",
        ],
        LangId::Swift => &[
            "function_declaration",
            "class_declaration",
            "protocol_declaration",
            "property_declaration",
            "protocol_property_declaration",
            "typealias_declaration",
            "enum_entry",
            "protocol_function_declaration",
        ],
        LangId::CSharp => &[
            "namespace_declaration",
            "method_declaration",
            "class_declaration",
            "record_declaration",
            "struct_declaration",
            "interface_declaration",
            "enum_declaration",
        ],
        LangId::Bash => &["function_definition"],
        LangId::Ruby => &[
            "method",
            "singleton_method",
            "class",
            "module",
            "assignment",
        ],
        LangId::Zig => &[
            "function_declaration",
            "variable_declaration",
            "test_declaration",
            "struct_declaration",
            "enum_declaration",
            "union_declaration",
        ],
        LangId::Xojo => &[
            "class_declaration",
            "module_declaration",
            "interface_declaration",
            "structure_declaration",
            "enum_declaration",
            "sub_declaration",
            "function_declaration",
            "constructor_declaration",
            "destructor_declaration",
            "event_declaration",
            "delegate_declaration",
            "simple_property_declaration",
            "computed_property_declaration",
            "const_declaration",
            "field_declaration",
            "declare_declaration",
        ],
    }
}

/// identifier ノードかどうかを判定する。
pub(crate) fn is_identifier_kind(kind: &str) -> bool {
    matches!(
        kind,
        "identifier"
            | "type_identifier"
            | "field_identifier"
            | "property_identifier"
            // JS/TS の object literal shorthand (`{ handler }`) は値の読み出し = 参照。
            // レジストリ / DI / `export default { setup, data }` / `module.exports = { a, b }`
            // は JS/TS で最も一般的な参照形なのに、ここに無いせいで walk_refs の
            // identifier ガードに弾かれ、生きているシンボルが dead-code に出ていた。
            | "shorthand_property_identifier"
            // 束縛側 (`const { x } = obj` の x) は変数宣言の束縛位置のときだけ定義として
            // 出し、それ以外の文脈は `is_ignored_identifier_context` が除外する
            // (束縛を参照として数えると dead-code が fail-open する)。
            | "shorthand_property_identifier_pattern"
            // JS/TS の private 名 (`#load() {}` / `this.#load()` / `#n in obj`)。ノードの
            // テキストは `#` を含むので `refs --name '#load'` だけに一致し、公開名 `load`
            // とは取り違えない。ここに無いと定義も呼び出しもあるのに 0 件を返していた。
            | "private_property_identifier"
            // Rust の構造体パターンの省略形 (`let Cfg { zeta, .. } = c` / `Cfg { zeta } =>`)
            // のフィールド名。非省略形 (`Cfg { zeta: z }`) の `field_identifier` と同じく
            // `refs` の出現として返す (フィールド名を変えるときは省略形も書き換えが要る)。
            // impact / dead-code の判定面では `is_rust_struct_field_non_callable` が外す。
            | "shorthand_field_identifier"
            | "simple_identifier"
            | "namespace_identifier"
            | "package_identifier"
            | "name"
            | "qualified_name"
            | "word"
            | "constant"
    )
}
