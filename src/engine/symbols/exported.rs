use tree_sitter::Node;

use crate::language::LangId;
use crate::models::location::Range;

use super::cpp::is_exported_cpp;
use super::{is_js_function_body, node_for_symbol_range};

/// 指定範囲のシンボルがエクスポートされているか（ファイル外から参照可能か）を判定する。
///
/// エクスポートのセマンティクスが明確でない言語（Java、Python、C 等）では、
/// 偽陰性を避けるため保守的に `true` を返す。
pub fn is_symbol_exported(
    root: Node,
    source: &[u8],
    lang_id: LangId,
    symbol_range: &Range,
) -> bool {
    is_symbol_exported_among(
        root,
        source,
        lang_id,
        symbol_range,
        &NamedExports::default(),
    )
}

/// JS/TS のファイルが `export { name }` で公開するローカル名。初めて要るときに 1 度だけ集める。
#[derive(Default)]
pub(crate) struct NamedExports(std::cell::OnceCell<std::collections::HashSet<String>>);

impl NamedExports {
    /// `export { foo } from "./b"` は別モジュールの forwarding (re-export) であり、
    /// このファイルでの foo のローカル定義 export ではないため対象外。
    fn contains(&self, root: Node, source: &[u8], target_name: &str) -> bool {
        self.0
            .get_or_init(|| {
                let mut names = std::collections::HashSet::new();
                visit_js_ts_export_clause_specifiers(root, source, |spec| {
                    if !spec.has_source {
                        names.insert(spec.local_name.to_owned());
                    }
                });
                names
            })
            .contains(target_name)
    }
}

/// 同じファイルの多くのシンボルを続けて判定するときの [`is_symbol_exported`]。`named_exports` は
/// `root` の木にだけ使う。
pub(crate) fn is_symbol_exported_among(
    root: Node,
    source: &[u8],
    lang_id: LangId,
    symbol_range: &Range,
    named_exports: &NamedExports,
) -> bool {
    let Some(node) = node_for_symbol_range(root, symbol_range) else {
        return true; // 保守的: ノード未検出時はエクスポートと判定
    };

    match lang_id {
        LangId::Typescript | LangId::Tsx | LangId::Javascript => {
            is_exported_js_ts(node, source, root, named_exports)
        }
        LangId::Rust => is_exported_rust(node, source),
        LangId::Go => is_exported_go(node, source),
        LangId::Java | LangId::Kotlin => is_exported_jvm(node, source, lang_id),
        LangId::Zig => is_exported_zig(node, source),
        LangId::Python => is_exported_python(node, source, root),
        LangId::Php => is_exported_php(node, source),
        LangId::Swift => is_exported_swift(node, source),
        // C++ はクラスメソッドの可視性 (public/protected/private) を判定する。
        // 非公開メソッドの変更を API 差分の偽陽性にしないため。自由関数・クラス外
        // 定義は public 扱い。
        LangId::Cpp => is_exported_cpp(node, source),
        _ => true, // 未対応言語 (C 等) は保守的にエクスポートと判定
    }
}

/// PHP: `method_declaration` の `visibility_modifier` が `protected` / `private` なら非公開。
///
/// さらに以下のケースも「公開 API として dead-code 判定する対象ではない」ため非公開扱いする:
/// - `abstract public function foo();` — 子クラスでの実装が必須。abstract 宣言自体を
///   dead として報告してもユーザは削除できない
/// - `interface X { public function foo(); }` 内の method 宣言 — implementer 側が
///   必ず提供するので宣言そのものは削除対象にならない
///
/// その他:
/// - トップレベル `function_definition` は PHP では常に `public` 扱い (visibility キーワード
///   自体を書けない)
/// - `class_declaration` / `interface_declaration` / `trait_declaration` / `enum_declaration`
///   は名前空間スコープで常に public (PHP には "package-private" に相当する概念がない)
fn is_exported_php(node: Node, source: &[u8]) -> bool {
    let Some(decl) = find_enclosing_declaration(node) else {
        return true;
    };
    if decl.kind() != "method_declaration" {
        return true;
    }

    // interface 配下の method 宣言は implementer 依存のため dead 対象外。
    // method_declaration -> declaration_list -> interface_declaration
    if let Some(parent) = decl.parent()
        && let Some(grand) = parent.parent()
        && grand.kind() == "interface_declaration"
    {
        return false;
    }

    // method の modifier をまとめて確認 (abstract は visibility と同列の存在で、
    // どちらか先でも後でも構わない)
    let mut cursor = decl.walk();
    for child in decl.children(&mut cursor) {
        match child.kind() {
            "abstract_modifier" => return false,
            "visibility_modifier" => {
                if let Ok(text) = child.utf8_text(source) {
                    let vis = text.trim();
                    if vis == "private" || vis == "protected" {
                        return false;
                    }
                }
            }
            _ => {}
        }
    }
    true
}

/// Swift: 外部公開 API は `public` / `open` 明示宣言のみ。デフォルト (internal) や
/// `private` / `fileprivate` は同一モジュール内のみ可視で外部 API ではないため非公開扱い。
/// これにより sidecar / executable に同梱される internal 型 (例: `enum DetectionError`) を
/// api 差分に出さない (Issue 2026-05-29-swift-sidecar-api-mod パターンD)。
fn is_exported_swift(node: Node, source: &[u8]) -> bool {
    let Some(decl) = find_enclosing_declaration(node) else {
        return true; // 保守的: 宣言未検出はエクスポート扱い
    };
    match swift_explicit_visibility(decl, source) {
        Some(is_pub) => is_pub,
        // 明示修飾子なし (デフォルト internal)。ただし public extension のメンバは
        // デフォルト public なので、コンテナが public extension のときだけ公開扱いにする。
        None => swift_default_member_is_public(decl, source),
    }
}

/// Swift 宣言ノードの明示 visibility_modifier を返す。public/open → Some(true)、
/// private/fileprivate/internal → Some(false)、明示なし → None。
fn swift_explicit_visibility(decl: Node, source: &[u8]) -> Option<bool> {
    let mut cursor = decl.walk();
    for child in decl.children(&mut cursor) {
        if child.kind() == "modifiers" {
            let mut mc = child.walk();
            for m in child.children(&mut mc) {
                if m.kind() == "visibility_modifier"
                    && let Ok(text) = m.utf8_text(source)
                {
                    let vis = text.trim();
                    return Some(vis == "public" || vis == "open");
                }
            }
        }
    }
    None
}

/// 明示修飾子のない Swift メンバが public 既定となるコンテナ (public/open extension) 配下かを
/// 判定する。public extension のメンバはデフォルト public。struct/class/enum 配下や top-level は
/// internal 既定なので false。protocol requirement は find_enclosing_declaration が
/// protocol_declaration を直接返すため、本関数ではなく明示 visibility 経路で判定される。
fn swift_default_member_is_public(decl: Node, source: &[u8]) -> bool {
    let mut current = decl.parent();
    while let Some(n) = current {
        match n.kind() {
            // extension は class_declaration として現れる ("extension" キーワードで判別)。
            "class_declaration" if swift_is_extension(n) => {
                return swift_explicit_visibility(n, source) == Some(true);
            }
            // 通常の struct/class/enum はメンバにデフォルト可視性を継承しない (internal)。
            "class_declaration" | "enum_declaration" => return false,
            _ => {}
        }
        current = n.parent();
    }
    false
}

/// class_declaration が extension (`extension Foo {}`) かを判定する。
fn swift_is_extension(class_decl: Node) -> bool {
    let mut cursor = class_decl.walk();
    class_decl
        .children(&mut cursor)
        .any(|c| c.kind() == "extension")
}

/// Java/Kotlin: `private` 修飾子があれば非公開と判定。
/// デフォルト（修飾子なし）は公開扱い（Java の package-private も cross-file 参照可能）。
fn is_exported_jvm(node: Node, source: &[u8], lang_id: LangId) -> bool {
    let decl = find_enclosing_declaration(node);
    let Some(decl) = decl else {
        return true;
    };

    // Java の注釈の引数やコメントにある private は修飾子ではない。
    let mut cursor = decl.walk();
    for child in decl.children(&mut cursor) {
        if child.kind() == "modifiers" {
            return if lang_id == LangId::Java {
                !child
                    .children(&mut child.walk())
                    .any(|m| m.kind() == "private")
            } else {
                !child
                    .utf8_text(source)
                    .is_ok_and(|text| text.contains("private"))
            };
        }
    }
    true
}

/// シンボル名ノードから囲んでいる宣言ノードを探す。
fn find_enclosing_declaration(node: Node) -> Option<Node> {
    let declaration_kinds = [
        "function_declaration",
        // PHP ではトップレベル関数は `function_definition`
        "function_definition",
        "method_declaration",
        "constructor_declaration",
        "class_declaration",
        // Java / C# の record。無いとクラス内の `private record` が外側クラスの
        // 修飾子で判定される。
        "record_declaration",
        "interface_declaration",
        "enum_declaration",
        "object_declaration",
        // PHP trait
        "trait_declaration",
        // Swift protocol
        "protocol_declaration",
    ];
    let mut current = Some(node);
    while let Some(n) = current {
        if declaration_kinds.contains(&n.kind()) {
            return Some(n);
        }
        current = n.parent();
    }
    None
}

/// JS/TS: 祖先の export_statement または named export { name } をチェック。
///
/// TypeScript の class member は accessibility_modifier (`private` / `protected`) を
/// 持てる。`private` 修飾されたメソッド / フィールド、および ECMAScript `#private`
/// メンバ (名前が `#` で始まる private_property_identifier) は exported ではない。
/// (Issue: 2026-05-22-temperature-api-triage の TS private クラスメンバ誤検出)
/// `protected` は当面保守的に true を返す (TODO: protected を別カテゴリで扱う)。
fn is_exported_js_ts(node: Node, source: &[u8], root: Node, named_exports: &NamedExports) -> bool {
    // TypeScript class の private member は外部公開 API ではない (Issue B)。
    if is_private_class_member_js_ts(node, source) {
        return false;
    }

    // 名前の無い `export default (value) => …` は、宣言の名前で利用を探せない。`js_module_exports` が扱う。
    if node.kind() == "export_statement" {
        return false;
    }

    // 祖先に export_statement があるかチェック（関数スコープ境界で停止）。
    // この境界チェックがないと、export された関数内のローカル変数
    // （例: `export function foo()` 内の `const result`）が export_statement の
    // 子孫であるため誤ってエクスポートと判定される。
    let mut current = Some(node);
    while let Some(n) = current {
        if n.kind() == "export_statement" {
            return true;
        }
        // 関数本体の境界で停止 — 内部のシンボルはローカル
        if is_js_function_body(n) {
            break;
        }
        current = n.parent();
    }

    // named export のチェック: export { name }
    //
    // 分割代入の束縛 (`const { a, b } = obj; export { a };`) は宣言を複数シンボルで
    // 共有するため、呼び出し側が名前ノードの位置 (`Symbol::identity_range`) を渡してくる。
    // その場合は `node` 自身が名前なので、そのテキストで照合する (宣言の name は
    // パターン全体で、`a` と `b` を区別できない)。
    let name_node = node.child_by_field_name("name").or_else(|| {
        matches!(
            node.kind(),
            "identifier" | "shorthand_property_identifier_pattern"
        )
        .then_some(node)
    });
    if let Some(name_node) = name_node
        && let Ok(name) = name_node.utf8_text(source)
    {
        return named_exports.contains(root, source, name);
    }

    false
}

/// TypeScript / JS の class member ノードが `private` であるかを判定する。
///
/// 判定対象:
/// - `accessibility_modifier` 子が "private" の `method_definition` / `public_field_definition`
/// - 名前が `private_property_identifier` (= ECMAScript `#private`) のメンバー
///
/// 関数本体の境界では停止し、内部関数の中のシンボルは判定対象外とする。
/// `protected` は意図的に対象外 (保守的に exported 扱い)。
pub(super) fn is_private_class_member_js_ts(node: Node, source: &[u8]) -> bool {
    let mut current = Some(node);
    while let Some(n) = current {
        // 関数本体の境界で停止 — 内部関数のローカルは class member ではない
        if is_js_function_body(n) {
            return false;
        }
        if matches!(
            n.kind(),
            "method_definition" | "public_field_definition" | "field_definition"
        ) {
            // accessibility_modifier "private" の有無を確認
            let mut cursor = n.walk();
            for child in n.children(&mut cursor) {
                if child.kind() == "accessibility_modifier"
                    && let Ok(text) = child.utf8_text(source)
                    && text.trim() == "private"
                {
                    return true;
                }
            }
            // ECMAScript `#private`: name が private_property_identifier
            if let Some(name) = n
                .child_by_field_name("name")
                .or_else(|| n.child_by_field_name("property"))
                && name.kind() == "private_property_identifier"
            {
                return true;
            }
            // class member 直下で確定 (上位にはこれ以上関連情報はない)
            return false;
        }
        current = n.parent();
    }
    false
}

/// TS/JS の named export clause specifier 1 件分。
/// `export { local as exported }` (from 句なし) / `export { name } from "..."` (forwarding)
/// の両形式を表す。
pub(crate) struct JsTsExportClauseSpecifier<'a, 'tree> {
    pub(crate) statement: Node<'tree>,
    pub(crate) specifier: Node<'tree>,
    /// export 元のローカル名 (`export { A as B }` の A)。
    pub(crate) local_name: &'a str,
    /// 利用者から見える公開名 (`export { A as B }` の B、alias なしなら A)。
    pub(crate) exported_name: &'a str,
    /// from 句 (`export { X } from "..."`) の有無。
    has_source: bool,
}

/// root 直下の export_statement 内の export specifier を列挙して visit に渡す。
/// [`NamedExports`] / `collect_js_ts_named_export_surface_names` の共通 AST walk。
pub(crate) fn visit_js_ts_export_clause_specifiers<'a, 'tree>(
    root: Node<'tree>,
    source: &'a [u8],
    mut visit: impl FnMut(JsTsExportClauseSpecifier<'a, 'tree>),
) {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if child.kind() != "export_statement" {
            continue;
        }
        let has_source = child.child_by_field_name("source").is_some();
        let mut inner = child.walk();
        for grandchild in child.children(&mut inner) {
            if grandchild.kind() != "export_clause" {
                continue;
            }
            let mut spec_cursor = grandchild.walk();
            for spec in grandchild.children(&mut spec_cursor) {
                if spec.kind() != "export_specifier" {
                    continue;
                }
                let Some(local_name) = spec
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(source).ok())
                else {
                    continue;
                };
                let exported_name = spec
                    .child_by_field_name("alias")
                    .and_then(|n| n.utf8_text(source).ok())
                    .unwrap_or(local_name);
                visit(JsTsExportClauseSpecifier {
                    statement: child,
                    specifier: spec,
                    local_name,
                    exported_name,
                    has_source,
                });
            }
        }
    }
}

/// TS/JS の named export clause (`export { foo }` / `export { foo as bar }` /
/// `export { foo } from "..."`) が **このファイルから提供する公開 export 名** の集合を
/// 返す (alias があれば alias 名)。from 句の有無は問わない — `import ...; export { X };`
/// (from 句なし re-export) も `export { X } from "..."` (forwarding) も、利用者から見た
/// export 面では同じく X を公開し続ける。`export * from "..."` (wildcard) は名前が
/// 静的に不明なため対象外。
///
/// api.rm 抑制に使う: あるシンボルがローカル定義から re-export (from 句の有無を問わず)
/// に置き換わっても、利用者から見た export 面 (import path から取れる名前) は維持されて
/// いるため「削除」ではない。ローカル定義付き `export { X }` の X も集合に入るが、その
/// 場合 X は exported シンボルとして別途抽出され api.rm 候補に上がらないため無害。
pub(crate) fn collect_js_ts_named_export_surface_names(
    root: Node,
    source: &[u8],
) -> std::collections::HashSet<String> {
    let mut names = std::collections::HashSet::new();
    visit_js_ts_export_clause_specifiers(root, source, |spec| {
        names.insert(spec.exported_name.to_string());
    });
    names
}

/// Rust の `pub use` 再エクスポート (`pub use sub::name;` / `pub use sub::{A, B};` /
/// `pub use sub::name as alias;`) で **このファイルから提供される export 名** の集合を返す
/// (alias があれば alias 名)。`pub use sub::*;` (wildcard) は名前が静的に不明なため対象外。
/// `pub(crate)` / `pub(super)` 等の制限付き公開は外部利用者から見えないため対象外。
///
/// api.rm 抑制に使う: TS/JS の named re-export と同じ思想で、定義を子モジュールへ移動して
/// 親モジュールで `pub use sub::name;` を残しているケースは、利用者から見た公開 API
/// (`crate::parent::name`) が維持されているため「削除」ではない。
pub(crate) fn collect_rust_reexported_names(
    root: Node,
    source: &[u8],
) -> std::collections::HashSet<String> {
    let mut names = std::collections::HashSet::new();
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if child.kind() != "use_declaration" {
            continue;
        }
        // pub のみ (pub(crate) / pub(super) 等は外部公開ではない)
        if !rust_node_has_unrestricted_pub_visibility(child, source) {
            continue;
        }
        let Some(argument) = child.child_by_field_name("argument") else {
            continue;
        };
        collect_rust_use_tree_names(argument, source, &mut names);
    }
    names
}

/// Rust 宣言ノードが制限なし `pub` を持つか判定する。`pub(crate)` 等は内部公開で対象外。
pub(crate) fn rust_node_has_unrestricted_pub_visibility(node: Node, source: &[u8]) -> bool {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "visibility_modifier"
            && let Ok(text) = child.utf8_text(source)
        {
            return text.trim() == "pub";
        }
    }
    false
}

/// use_tree の各 variant を歩いて、最終的に外部に露出される名前 (末端 identifier または
/// `as alias` の alias 名) を集める。
///
/// `pub use a::{b::{c::{..}}};` は任意に深く入れ子にできるので、1 段ごとに再帰せず
/// 明示スタックで辿る (子は逆順に積み、再帰と同じ順に訪れる)。
fn collect_rust_use_tree_names(
    node: Node,
    source: &[u8],
    names: &mut std::collections::HashSet<String>,
) {
    let mut stack = vec![node];
    while let Some(node) = stack.pop() {
        let first = stack.len();
        match node.kind() {
            // `pub use foo::bar;` → bar が公開される
            "scoped_identifier" => {
                if let Some(name) = node.child_by_field_name("name")
                    && let Ok(text) = name.utf8_text(source)
                {
                    names.insert(text.to_string());
                }
            }
            // `pub use foo;` → foo が公開される
            "identifier" => {
                if let Ok(text) = node.utf8_text(source) {
                    names.insert(text.to_string());
                }
            }
            // `pub use foo::bar as baz;` → baz (alias) が公開される
            "use_as_clause" => {
                if let Some(alias) = node.child_by_field_name("alias")
                    && let Ok(text) = alias.utf8_text(source)
                {
                    names.insert(text.to_string());
                }
            }
            // `pub use foo::{A, B as C};` — list 配下の各 item を辿る
            "scoped_use_list" => {
                if let Some(list) = node.child_by_field_name("list") {
                    let mut cursor = list.walk();
                    stack.extend(list.children(&mut cursor));
                }
            }
            "use_list" => {
                let mut cursor = node.walk();
                stack.extend(node.children(&mut cursor));
            }
            // `pub use foo::*;` — 名前が静的に解決できないため fail-open を避けて対象外
            "use_wildcard" => {}
            _ => {}
        }
        stack[first..].reverse();
    }
}

/// Rust: visibility_modifier (pub) または impl / trait ブロック所属をチェック。
///
/// - `pub fn` → エクスポート
/// - trait impl のメソッド（明示的な `pub` 不要）→ エクスポート
/// - 固有 impl の `pub` なしメソッド → モジュール内限定、非エクスポート
/// - trait 内で宣言されたメソッド (必須 / default) → trait の可視性を継承
fn is_exported_rust(node: Node, source: &[u8]) -> bool {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "visibility_modifier" {
            return true;
        }
    }

    // 囲んでいる impl / trait ブロックをチェック
    let mut parent = node.parent();
    while let Some(p) = parent {
        match p.kind() {
            // trait impl: メソッドは trait の可視性を継承（常に公開）
            // 固有 impl: pub なしメソッド → モジュール内限定
            "impl_item" => return p.child_by_field_name("trait").is_some(),
            // trait 内のメソッドには可視性修飾子を書けず、trait の可視性を継承する。
            // 旧実装はここを「修飾子なし = 非公開」と扱っていたため、`pub trait` の
            // メソッドの削除・シグネチャ変更が api.rm / api.mod に一切出なかった。
            // `pub(crate) trait` 等の制限付き公開はクレート外から見えないので非公開。
            "trait_item" => return rust_node_has_unrestricted_pub_visibility(p, source),
            _ => {}
        }
        parent = p.parent();
    }

    false
}

/// Rust: シンボル範囲が trait 本体で宣言されたメソッド (必須 / default) か。
pub(crate) fn is_rust_trait_declared_method(root: Node, symbol_range: &Range) -> bool {
    node_for_symbol_range(root, symbol_range).is_some_and(|node| {
        matches!(node.kind(), "function_item" | "function_signature_item")
            && node
                .parent()
                .filter(|p| p.kind() == "declaration_list")
                .and_then(|p| p.parent())
                .is_some_and(|p| p.kind() == "trait_item")
    })
}

/// Go: 大文字で始まる識別子はエクスポート。
fn is_exported_go(node: Node, source: &[u8]) -> bool {
    let name = node
        .child_by_field_name("name")
        .and_then(|n| n.utf8_text(source).ok());
    match name {
        Some(n) => n.starts_with(char::is_uppercase),
        None => true, // 保守的
    }
}

/// Zig: 宣言行に `pub` キーワードがあればエクスポート。
fn is_exported_zig(node: Node, source: &[u8]) -> bool {
    // variable_declaration / function_declaration の先頭行に "pub " があるかチェック
    let decl = find_enclosing_declaration_zig(node);
    let Some(decl) = decl else {
        return true; // 保守的
    };
    let start = decl.start_byte();
    // "pub " は宣言の先頭に付くため最初の20バイト程度をチェック
    let end = (start + 20).min(source.len());
    let prefix = &source[start..end];
    prefix.starts_with(b"pub ")
}

/// Zig: 囲んでいる宣言ノードを探す。
fn find_enclosing_declaration_zig(node: Node) -> Option<Node> {
    let zig_decl_kinds = [
        "function_declaration",
        "variable_declaration",
        "test_declaration",
    ];
    let mut current = Some(node);
    while let Some(n) = current {
        if zig_decl_kinds.contains(&n.kind()) {
            return Some(n);
        }
        current = n.parent();
    }
    None
}

/// Python: PEP8 の `_` プレフィックスを private 慣習として扱い、
/// モジュール先頭に `__all__` があればそのリストを優先して判定する。
fn is_exported_python(node: Node, source: &[u8], root: Node) -> bool {
    is_exported_python_with(node, source, |name| {
        python_module_name_is_exported(root, source, name)
    })
}

/// ファイル単位で解析済みの公開名規約を再利用して Python シンボルを判定する。
pub(crate) fn is_python_symbol_exported_with_policy(
    root: Node,
    source: &[u8],
    symbol_range: &Range,
    policy: &PythonModuleExportPolicy,
) -> bool {
    let Some(node) = node_for_symbol_range(root, symbol_range) else {
        return true;
    };
    is_exported_python_with(node, source, |name| policy.name_is_exported(name))
}

fn is_exported_python_with(
    node: Node,
    source: &[u8],
    module_name_is_exported: impl FnOnce(&str) -> Option<bool>,
) -> bool {
    // 関数 / lambda の内部で宣言されたシンボルは module 属性にならないため公開 API 面に出ない。
    if is_python_lexically_local(node) {
        return false;
    }

    let name = node
        .child_by_field_name("name")
        .or_else(|| crate::engine::python_callable::lambda_binding_name(node))
        .and_then(|n| n.utf8_text(source).ok())
        .or_else(|| {
            // フォールバック: ノードが識別子そのものの場合
            if node.kind() == "identifier" {
                node.utf8_text(source).ok()
            } else {
                None
            }
        });
    let Some(name) = name else {
        return true; // 保守的
    };

    // `__all__` が定義されていればその集合のみを public とみなす。
    //
    // ただし `__all__` が支配するのは **モジュールトップレベルの名前だけ** (`from m import *`
    // が束縛する名前) で、クラスのメンバーは対象外。メソッドは import * の対象になり得ないため
    // Python の意味論上そもそも `__all__` に載せられない。にもかかわらず全シンボルへ一律適用して
    // いたため、`__all__` を持つモジュールでは全クラスの全メソッドが「非公開」に落ちていた:
    //   - 既存モジュールに `__all__` を追加しただけの diff で、全メソッドが api.rm (公開 API の
    //     削除) として報告される (実リポジトリで再現)
    //   - `__all__` のあるモジュールではメソッドの追加・シグネチャ変更・未参照 (dead-code) が
    //     すべて無音になる (こちらは沈黙するぶん深刻)
    // クラスメンバーは `__all__` の有無に依らず `_` 規約で判定する (= `__all__` が無い場合と
    // 同じ扱い)。囲みクラス自身の公開性までは見ない — 公開扱いを維持する側が fail-closed で、
    // 検出漏れを作らないため。
    if !is_python_class_member(node)
        && let Some(exported) = module_name_is_exported(name)
    {
        return exported;
    }

    // デフォルト: `_` プレフィックスは private
    !name.starts_with('_')
}

/// Python: 対象シンボルがクラス配下のメンバー (メソッド / ネストクラス) かを判定する。
///
/// `__all__` はモジュールトップレベルの名前だけを支配するため、クラスメンバーには
/// 適用してはならない。その振り分けに使う。
fn is_python_class_member(node: Node) -> bool {
    // symbol_range 由来のノードは name identifier のこともあるため、まず自身の定義ノードまで
    // 繰り上げる (繰り上げないと class 自身を「囲みクラス」と数えてしまう)。
    let mut own_definition = node;
    let mut current = Some(node);
    while let Some(n) = current {
        if matches!(n.kind(), "function_definition" | "class_definition")
            || crate::engine::python_callable::lambda_binding_name(n).is_some()
        {
            own_definition = n;
            break;
        }
        current = n.parent();
    }

    let mut ancestor = own_definition.parent();
    while let Some(n) = ancestor {
        if n.kind() == "class_definition" {
            return true;
        }
        ancestor = n.parent();
    }
    false
}

/// Python: 対象シンボルが関数 / lambda の内側 (字句ローカル) で宣言されているかを判定する。
///
/// dead-code は「公開 (exported) シンボルの未参照検出」だが、Python の export 判定は
/// 名前の `_` 規約と `__all__` しか見ておらず字句スコープを見ていなかった。このため
/// 関数内のネスト関数 (クロージャ・デコレータ登録されるハンドラ・コールバック) が
/// 公開シンボル候補に漏れ、repo-wide の bare-name 参照検索で dead と誤報されていた。
///
/// ネスト定義は外から名前で参照できず、返り値・登録・コールバックとして渡される経路も
/// 追えないため、スコープ解析を持たない現在の liveness 判定の対象にすべきではない。
/// `symbols` コマンドでは従来どおり列挙される (公開 API 面の判定にだけ効く)。
///
/// 判定は「自身の定義ノードより外側に `function_definition` / `lambda` があるか」。
/// class 直下の method は class_definition しか挟まないため従来どおり公開候補に残る。
fn is_python_lexically_local(node: Node) -> bool {
    // symbol_range 由来のノードは name identifier のこともあるため、まず自身の
    // 定義ノードまで繰り上げる (繰り上げないと自分自身を「外側の関数」と数えてしまう)。
    let mut own_definition = node;
    let mut current = Some(node);
    while let Some(n) = current {
        if matches!(n.kind(), "function_definition" | "class_definition")
            || crate::engine::python_callable::lambda_binding_name(n).is_some()
        {
            own_definition = n;
            break;
        }
        current = n.parent();
    }

    let mut ancestor = own_definition.parent();
    while let Some(n) = ancestor {
        if matches!(n.kind(), "function_definition" | "lambda") {
            return true;
        }
        ancestor = n.parent();
    }
    false
}

/// Python モジュールのトップレベル `__all__` 定義を解析する。
///
/// 対応する形式:
///   - `__all__ = ["foo", 'bar']`
///   - `__all__ = ("foo", "bar")`
///   - `__all__: list[str] = ["foo"]`
///
/// 集合を完全に確定できない形 (`__all__ += [...]` / `__all__.extend(...)` / 条件分岐での
/// 組み立て / 非リテラル要素 / f-string / 文字列連結 / 再代入) は
/// `Indeterminate` とし、未定義の `Absent` と区別する。
///
/// これは fail-closed の要請。旧実装は最初の `__all__ = [...]` だけを完全な集合として採用し、
/// 後続の `+=` / `.extend()` を黙って無視していたため、そこで追加された名前が「非公開」に落ち、
/// **その削除もシグネチャ変更も api.rm / api.mod に出ない**という沈黙する検出漏れになっていた。
/// 同様に list の要素も `string` 以外を読み飛ばしていたので、`__all__ = ["a", *other.__all__]`
/// の展開分が丸ごと欠落していた。確定できないなら「`__all__` が無い」扱いに倒す方が、
/// 公開面を広く取る = 破壊的変更を見逃さない側に倒れる。
#[derive(Debug, PartialEq, Eq)]
enum PythonDunderAll {
    Absent,
    Static(std::collections::HashSet<String>),
    Indeterminate,
}

/// Python module の公開名規約を、ファイル単位で 1 回だけ解析した結果。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PythonModuleExportPolicy {
    dunder_all: PythonDunderAll,
}

impl PythonModuleExportPolicy {
    /// module 直下の名前が外部公開されるかを 3 値で返す。
    pub(crate) fn name_is_exported(&self, name: &str) -> Option<bool> {
        match &self.dunder_all {
            PythonDunderAll::Absent => Some(!name.starts_with('_')),
            PythonDunderAll::Static(names) => Some(names.contains(name)),
            PythonDunderAll::Indeterminate => None,
        }
    }

    /// 静的な `__all__` の名前 (`__all__` が無いか、組み立てが動的なら空)。
    pub(crate) fn static_names(&self) -> impl Iterator<Item = &str> {
        let names = match &self.dunder_all {
            PythonDunderAll::Static(names) => Some(names),
            PythonDunderAll::Absent | PythonDunderAll::Indeterminate => None,
        };
        names.into_iter().flatten().map(String::as_str)
    }

    /// `__all__` を定義している (静的でも、組み立てが動的でも)。
    pub(crate) fn defines_all(&self) -> bool {
        !matches!(self.dunder_all, PythonDunderAll::Absent)
    }

    /// `__all__` の組み立てが動的で、名前を確定できない。
    pub(crate) fn all_is_indeterminate(&self) -> bool {
        matches!(self.dunder_all, PythonDunderAll::Indeterminate)
    }
}

/// Python module の公開名規約を解析する。
///
/// 複数の候補名を判定するときは戻り値を再利用し、名前ごとの AST 全走査を避ける。
pub(crate) fn python_module_export_policy(root: Node, source: &[u8]) -> PythonModuleExportPolicy {
    PythonModuleExportPolicy {
        dunder_all: parse_python_dunder_all(root, source),
    }
}

/// module 直下の名前が外部公開されるかを 3 値で判定する。
///
/// `Some(true/false)` は `__all__` または `_` 規約から公開性を確定できた場合、`None` は
/// `__all__` が動的に組み立てられて確定できない場合。既存の symbol 抽出は `None` を
/// `_` 規約へ倒して公開面を広く保つ一方、新規の契約検出は `None` なら報告を諦められる。
pub(crate) fn python_module_name_is_exported(
    root: Node,
    source: &[u8],
    name: &str,
) -> Option<bool> {
    python_module_export_policy(root, source).name_is_exported(name)
}

fn parse_python_dunder_all(root: Node, source: &[u8]) -> PythonDunderAll {
    // 呼び出し側がファイル単位で結果を再利用できない経路でも、字面が無ければ
    // `__all__` の定義も参照も存在しない。AST 全走査の前に安価に確定する。
    if memchr::memmem::find(source, b"__all__").is_none() {
        return PythonDunderAll::Absent;
    }
    let definition = find_toplevel_dunder_all_assignment(root, source);
    let identifier_count = count_dunder_all_identifiers(root, source);
    let Some(definition) = definition else {
        return if identifier_count == 0 {
            PythonDunderAll::Absent
        } else {
            PythonDunderAll::Indeterminate
        };
    };

    // ファイル中に現れる `__all__` 識別子が「その代入の左辺」1 個だけであることを要求する。
    // 2 個以上あれば `+=` / `.extend()` / 再代入 / 条件分岐での組み立てのいずれかであり、
    // 集合を確定できない (読み取りだけの参照も保守側に倒れるが、公開面が広くなるだけで安全)。
    if identifier_count != 1 {
        return PythonDunderAll::Indeterminate;
    }

    let Some(right) = definition.child_by_field_name("right") else {
        return PythonDunderAll::Indeterminate;
    };
    if right.kind() != "list" && right.kind() != "tuple" {
        // 現状は単純な list / tuple リテラルのみ対応
        return PythonDunderAll::Indeterminate;
    }

    let mut names = std::collections::HashSet::new();
    let mut rc = right.walk();
    for element in right.named_children(&mut rc) {
        // 要素は必ず単純な文字列リテラルであること。`*other.__all__` の展開・変数・
        // 文字列連結 (`concatenated_string`) は確定できないので集合ごと諦める。
        if element.kind() != "string" {
            return PythonDunderAll::Indeterminate;
        }
        let Some(name) = python_plain_string_literal_text(element, source) else {
            return PythonDunderAll::Indeterminate;
        };
        if name.is_empty() {
            return PythonDunderAll::Indeterminate;
        }
        names.insert(name);
    }
    PythonDunderAll::Static(names)
}

/// モジュールトップレベルの `__all__ = ...` / `__all__: list[str] = ...` 代入ノードを返す。
fn find_toplevel_dunder_all_assignment<'a>(root: Node<'a>, source: &[u8]) -> Option<Node<'a>> {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if child.kind() != "expression_statement" {
            continue;
        }
        let Some(assignment) = child.child(0) else {
            continue;
        };
        if assignment.kind() != "assignment" {
            continue;
        }
        let Some(left) = assignment.child_by_field_name("left") else {
            continue;
        };
        if left.kind() == "identifier" && left.utf8_text(source).ok() == Some("__all__") {
            return Some(assignment);
        }
    }
    None
}

/// ファイル全体に現れる識別子 `__all__` の個数を数える。
fn count_dunder_all_identifiers(root: Node, source: &[u8]) -> usize {
    let mut count = 0usize;
    let mut cursor = root.walk();
    let mut recurse = true;
    loop {
        if recurse {
            let node = cursor.node();
            if node.kind() == "identifier" && node.utf8_text(source).ok() == Some("__all__") {
                count += 1;
            }
        }
        if recurse && cursor.goto_first_child() {
            continue;
        }
        if cursor.goto_next_sibling() {
            recurse = true;
            continue;
        }
        if !cursor.goto_parent() {
            break;
        }
        recurse = false;
    }
    count
}

/// 補間・連結・プレフィックス付き (f-string 等) を含まない素の文字列リテラルの中身を返す。
///
/// 確定できない形 (f-string の `interpolation`、`rb"..."` のようなバイト列/生文字列プレフィックス、
/// エスケープシーケンス) では `None` を返す。`__all__` の要素は識別子なのでこれらは現れない。
fn python_plain_string_literal_text(node: Node, source: &[u8]) -> Option<String> {
    let mut content: Option<String> = None;
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "string_start" => {
                // プレフィックス付き (f/b/r/u) は素の文字列ではないので諦める。
                let text = child.utf8_text(source).ok()?;
                if !text.starts_with('"') && !text.starts_with('\'') {
                    return None;
                }
            }
            "string_end" => {}
            "string_content" => {
                if content.is_some() {
                    return None;
                }
                // escape_sequence は string_content の子に入る。生テキストのまま採用すると
                // `"M\u006fde"` を実際の `Mode` と比較できず、公開 API を誤って隠す。
                if child.named_child_count() != 0 {
                    return None;
                }
                content = Some(child.utf8_text(source).ok()?.to_string());
            }
            // interpolation / escape_sequence など、値が静的に確定しないもの
            _ => return None,
        }
    }
    content
}

/// Rust: 宣言が「無修飾 `pub`」で外部公開されているかを AST から判定する。
///
/// `pub(crate)` / `pub(super)` / `pub(in path)` は制限付きなので `false`。
/// `visibility_modifier` を持たない宣言 (module private) も `false`。
/// 該当ノードを引けない場合は `None` を返し、呼び出し側で fail-closed に倒す。
///
/// 宣言行のテキストで判定してはならない — Rust ではトークン間の改行やコメントが有効で、
/// `pub\nstruct Holder;` の宣言行は `"pub"`、`pub /* exported */ struct Holder;` は
/// `"pub /*"` になり、どちらも「無修飾 pub でない」と誤判定して公開 API 変更を
/// 取りこぼす (fail-closed 要件と逆方向の false negative)。
pub fn is_rust_declaration_unrestricted_pub(
    root: Node,
    source: &[u8],
    symbol_range: &Range,
) -> Option<bool> {
    let node = node_for_symbol_range(root, symbol_range)?;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "visibility_modifier" {
            let text = child.utf8_text(source).ok()?;
            // `pub(crate)` / `pub (crate)` / `pub(in path)` はいずれも括弧を伴う
            return Some(!text.contains('('));
        }
    }
    Some(false)
}

/// Rust: 宣言に **制限付き** の `pub(...)` 可視性修飾子が付いているかを AST から判定する。
///
/// `is_rust_declaration_unrestricted_pub` の否定では代用できない — あちらは
/// 「修飾子なし」も `Some(false)` を返すため、否定すると trait impl のメソッドのように
/// 可視性修飾子を書けない宣言まで「制限付き = crate 内部」と誤判定してしまう。
///
/// 宣言行のテキストに `"pub("` が含まれるかで代用してもならない。部分一致なので
/// `pub struct S { pub(crate) a: u32 }` のように**フィールドだけ**が制限付きの公開型や、
/// `pub fn to_epub()` のように名前がたまたま `pub(` を含む関数まで公開 API 面から
/// 消える (api.add / api.rm / api.mod / dead-code の 4 経路が同時に沈黙する)。
pub fn is_rust_declaration_restricted_pub(
    root: Node,
    source: &[u8],
    symbol_range: &Range,
) -> Option<bool> {
    let node = node_for_symbol_range(root, symbol_range)?;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "visibility_modifier" {
            let text = child.utf8_text(source).ok()?;
            return Some(text.contains('('));
        }
    }
    Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;

    /// 修正前の再帰版 (浅い入力でだけ使う参照実装)。
    fn collect_rust_use_tree_names_recursive(
        node: Node,
        source: &[u8],
        names: &mut std::collections::HashSet<String>,
    ) {
        match node.kind() {
            "scoped_identifier" => {
                if let Some(name) = node.child_by_field_name("name")
                    && let Ok(text) = name.utf8_text(source)
                {
                    names.insert(text.to_string());
                }
            }
            "identifier" => {
                if let Ok(text) = node.utf8_text(source) {
                    names.insert(text.to_string());
                }
            }
            "use_as_clause" => {
                if let Some(alias) = node.child_by_field_name("alias")
                    && let Ok(text) = alias.utf8_text(source)
                {
                    names.insert(text.to_string());
                }
            }
            "scoped_use_list" => {
                if let Some(list) = node.child_by_field_name("list") {
                    let mut cursor = list.walk();
                    for child in list.children(&mut cursor) {
                        collect_rust_use_tree_names_recursive(child, source, names);
                    }
                }
            }
            "use_list" => {
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    collect_rust_use_tree_names_recursive(child, source, names);
                }
            }
            _ => {}
        }
    }

    /// `pub use` の公開名の収集は、明示スタックの版と再帰版で一致する
    /// (入れ子の list・alias・self・wildcard を含む)。
    #[test]
    fn collect_rust_use_tree_names_matches_recursive_version() {
        let source = "pub use a::b;\n\
                      pub use c;\n\
                      pub use d::e as f;\n\
                      pub use g::{h, i as j, k::{l, m::{n as o, p}}, self};\n\
                      pub use q::*;\n\
                      pub use r::{s::{t::{u::{v}}}, w::*};\n\
                      pub use ::x::y;\n";
        let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
        let root = tree.root_node();
        let mut cursor = root.walk();
        let mut compared = 0;
        for declaration in root.named_children(&mut cursor) {
            let Some(argument) = declaration.child_by_field_name("argument") else {
                continue;
            };
            let mut actual = std::collections::HashSet::new();
            collect_rust_use_tree_names(argument, source.as_bytes(), &mut actual);
            let mut expected = std::collections::HashSet::new();
            collect_rust_use_tree_names_recursive(argument, source.as_bytes(), &mut expected);
            assert_eq!(
                actual,
                expected,
                "{:?}",
                argument.utf8_text(source.as_bytes())
            );
            compared += 1;
        }
        assert_eq!(compared, 7);
        let all = collect_rust_reexported_names(root, source.as_bytes());
        for name in ["b", "c", "f", "h", "j", "l", "o", "p", "v", "y"] {
            assert!(all.contains(name), "{name}: {all:?}");
        }
    }

    /// `pub use` の list が深く入れ子になっていても、公開名の収集がスタックを使い切らない。
    /// 子プロセスの 256 KiB のスタックで 2 万段の `m::{m::{…}}` を辿る
    /// (再帰版はここで溢れて子プロセスごと落ちる)。
    #[test]
    fn collect_rust_use_tree_names_handles_deep_use_lists() {
        crate::engine::tree_walk::run_deep_test_isolated(
            module_path!(),
            "collect_rust_use_tree_names_handles_deep_use_lists",
            || {
                let source = format!(
                    "pub use {}leaf{};\npub fn after() {{}}\n",
                    "m::{".repeat(20_000),
                    "}".repeat(20_000)
                );
                let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
                let names = collect_rust_reexported_names(tree.root_node(), source.as_bytes());
                assert_eq!(names, std::collections::HashSet::from(["leaf".to_string()]));
            },
        );
    }
}
