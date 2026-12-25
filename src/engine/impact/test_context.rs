use std::ops::ControlFlow;

use camino::Utf8Path;
use tree_sitter::{Node, Point};

use crate::engine::parser;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

use super::descendant_for_range;

/// シンボルがテストコンテキスト内にあるか確認する。
///
/// テストシンボルは cross-file 影響を伝播すべきでない：
/// - テスト関数はプロダクションコードから呼ばれない
/// - テストヘルパーの変更はテストモジュールのみに影響する
///
/// 2層のアプローチを使用する：
/// 1. ファイルパスベースの判定（高速、全言語対応）
/// 2. AST ベースの判定（精密、言語固有）
pub(crate) fn is_in_test_context(
    root: Node,
    source: &[u8],
    symbol_range: &crate::models::location::Range,
    lang_id: LangId,
    path: &str,
) -> bool {
    // ファイルパスベースの判定（全言語共通）
    if is_test_file_path(path) {
        return true;
    }
    // AST ベースの判定（言語別）
    supports_ast_test_context(lang_id)
        && any_ancestor(root, symbol_range, |n| {
            is_test_item(n, preceding_named_siblings(n), source, lang_id)
        })
}

/// ファイルパスからテストファイルかどうかを判定する。
pub(crate) fn is_test_file_path(path: &str) -> bool {
    // 実ファイルのパスは OS の区切りで渡る。
    let filename = path.rsplit(std::path::is_separator).next().unwrap_or(path);
    let filename_lower = filename.to_lowercase();

    // Go: *_test.go
    if filename_lower.ends_with("_test.go") {
        return true;
    }
    // JS/TS: *.test.ts, *.spec.ts, *.test.js, *.spec.js, *.test.tsx, *.spec.tsx
    if filename_lower.contains(".test.") || filename_lower.contains(".spec.") {
        return true;
    }
    // Python: test_*.py, *_test.py, conftest.py
    if filename_lower.ends_with(".py")
        && (filename_lower.starts_with("test_")
            || filename_lower.ends_with("_test.py")
            || filename_lower == "conftest.py")
    {
        return true;
    }
    // Java/Kotlin: *Test.java, *Tests.java, *Test.kt, *Tests.kt
    if filename.ends_with("Test.java")
        || filename.ends_with("Tests.java")
        || filename.ends_with("Test.kt")
        || filename.ends_with("Tests.kt")
    {
        return true;
    }
    // C#: *Test.cs, *Tests.cs
    if filename.ends_with("Test.cs") || filename.ends_with("Tests.cs") {
        return true;
    }
    // Ruby: *_test.rb, *_spec.rb
    if filename_lower.ends_with("_test.rb") || filename_lower.ends_with("_spec.rb") {
        return true;
    }
    // PHP: *Test.php, *Tests.php
    if filename.ends_with("Test.php") || filename.ends_with("Tests.php") {
        return true;
    }
    // C/Cpp: *_test.c, *_test.cpp, *_test.cc
    if filename_lower.ends_with("_test.c")
        || filename_lower.ends_with("_test.cpp")
        || filename_lower.ends_with("_test.cc")
    {
        return true;
    }
    // Bash: *.bats, *_test.sh
    if filename_lower.ends_with(".bats") || filename_lower.ends_with("_test.sh") {
        return true;
    }
    false
}

/// `symbol_range` を覆う最小のノードから根までの祖先 (自身を含む) に、`is_test` を
/// 満たすノードがあるか。
fn any_ancestor<'tree>(
    root: Node<'tree>,
    symbol_range: &crate::models::location::Range,
    is_test: impl FnMut(Node<'tree>) -> bool,
) -> bool {
    let Some(node) = descendant_for_range(root, symbol_range) else {
        return false;
    };
    ancestors_inclusive(root, node).into_iter().any(is_test)
}

/// `node` から根までの祖先 (`node` 自身を含む) を内側から順に返す。
///
/// `Node::parent` は根から辿り直すので深さに比例し、1 段ずつ親をたどると深さの 2 乗の
/// 時間になる (深い use ツリーの中の参照で数十秒かかっていた)。根から `node` へ 1 回
/// だけ降りて道筋を記録する。道筋を一意に決められない場合 (幅 0 のノード、`root` が
/// 木の根でない場合) は従来どおり `Node::parent` でたどる。
fn ancestors_inclusive<'tree>(root: Node<'tree>, node: Node<'tree>) -> Vec<Node<'tree>> {
    if let Some(mut path) = path_from_root(root, node) {
        path.reverse();
        return path;
    }
    let mut chain = Vec::new();
    let mut current = Some(node);
    while let Some(n) = current {
        chain.push(n);
        current = n.parent();
    }
    chain
}

/// 木の根 `root` から `target` までの道筋 (両端を含み、外側から)。
///
/// 兄弟の範囲は重ならないので、幅が正の `target` の範囲を含む子は各段で高々 1 つ
/// (`target` の開始より後に終わる最初の子) で、それが `target` の祖先になる。`target` に
/// 着かなければ `None`。
fn path_from_root<'tree>(root: Node<'tree>, target: Node<'tree>) -> Option<Vec<Node<'tree>>> {
    let (start, end) = (target.start_byte(), target.end_byte());
    if start >= end || root.parent().is_some() {
        return None;
    }
    let mut path = vec![root];
    let mut cursor = root.walk();
    while cursor.node().id() != target.id() {
        // 兄弟を先頭から数えると、文が並ぶファイルの後ろの対象ほど時間がかかる。
        cursor.goto_first_child_for_byte(start)?;
        let child = cursor.node();
        if start < child.start_byte() || child.end_byte() < end {
            return None;
        }
        path.push(child);
    }
    Some(path)
}

/// `node` の前にある名前付きの兄弟を、近い順に返す。1 つ引くごとに根から親を探し直すので、
/// 木を辿る処理では使わない ([`test_item_ranges`])。
fn preceding_named_siblings(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    let mut current = node;
    std::iter::from_fn(move || {
        current = current.prev_named_sibling()?;
        Some(current)
    })
}

/// `n` がテストの項目か (言語別)。祖先に 1 つでもあれば、その中はテストコンテキスト。
///
/// `preceding` は `n` の前にある名前付きの兄弟を近い順に返す。
fn is_test_item<'tree>(
    n: Node<'tree>,
    preceding: impl Iterator<Item = Node<'tree>>,
    source: &[u8],
    lang_id: LangId,
) -> bool {
    match lang_id {
        LangId::Rust => is_rust_test_item(n, preceding, source),
        LangId::Python => is_python_test_item(n, source),
        LangId::Javascript | LangId::Typescript | LangId::Tsx => is_js_test_item(n, source),
        LangId::Java | LangId::Kotlin => is_jvm_test_item(n, preceding, source),
        LangId::CSharp => is_csharp_test_item(n, source),
        LangId::Ruby => is_ruby_test_item(n, source),
        _ => false,
    }
}

/// Rust: `#[test]` attribute / `#[cfg(test)]` module
fn is_rust_test_item<'tree>(
    n: Node<'tree>,
    preceding: impl Iterator<Item = Node<'tree>>,
    source: &[u8],
) -> bool {
    match n.kind() {
        "function_item" => has_attribute_text(preceding, source, "test"),
        "mod_item" => has_attribute_text(preceding, source, "cfg(test)"),
        _ => false,
    }
}

/// Python: `test_*` 関数名 / `TestCase` サブクラス内
fn is_python_test_item(n: Node, source: &[u8]) -> bool {
    if n.kind() == "function_definition"
        && let Some(name) = n.child_by_field_name("name")
        && let Ok(text) = name.utf8_text(source)
        && text.starts_with("test_")
    {
        return true;
    }
    // TestCase サブクラス内
    if n.kind() == "class_definition"
        && let Some(bases) = n.child_by_field_name("superclasses")
        && let Ok(text) = bases.utf8_text(source)
        && text.contains("TestCase")
    {
        return true;
    }
    // pytest decorator
    if n.kind() == "decorated_definition" {
        let mut cursor = n.walk();
        for child in n.children(&mut cursor) {
            if child.kind() == "decorator"
                && let Ok(text) = child.utf8_text(source)
                && (text.contains("pytest.fixture") || text.contains("pytest.mark"))
            {
                return true;
            }
        }
    }
    false
}

/// JS/TS/TSX: `test()`/`it()`/`describe()` call 内
fn is_js_test_item(n: Node, source: &[u8]) -> bool {
    // 呼び出し先は長い連鎖 (`a.b().c()…`) にもなるので、文字列にせずバイト列で比べる。
    n.kind() == "call_expression"
        && n.child_by_field_name("function")
            .and_then(|func| source.get(func.byte_range()))
            .is_some_and(|name| {
                matches!(
                    name,
                    b"test"
                        | b"it"
                        | b"describe"
                        | b"beforeEach"
                        | b"afterEach"
                        | b"beforeAll"
                        | b"afterAll"
                )
            })
}

/// Java/Kotlin: `@Test` アノテーション
fn is_jvm_test_item<'tree>(
    n: Node<'tree>,
    preceding: impl Iterator<Item = Node<'tree>>,
    source: &[u8],
) -> bool {
    let is_method = matches!(
        n.kind(),
        "method_declaration" | "function_declaration" | "constructor_declaration"
    );
    is_method && has_jvm_annotation(n, preceding, source, "Test")
}

/// Java/Kotlin のアノテーション（`@Test` 等）の存在チェック。
fn has_jvm_annotation<'tree>(
    node: Node<'tree>,
    preceding: impl Iterator<Item = Node<'tree>>,
    source: &[u8],
    name: &str,
) -> bool {
    // Java: modifiers > marker_annotation > identifier
    // Kotlin: modifiers > annotation > ... > simple_identifier
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if matches!(
            child.kind(),
            "modifiers" | "marker_annotation" | "annotation"
        ) && let Ok(text) = child.utf8_text(source)
            && text.contains(name)
        {
            return true;
        }
    }
    // annotation が method の前に独立ノードとして存在する場合
    for p in preceding {
        if matches!(p.kind(), "marker_annotation" | "annotation") {
            if let Ok(text) = p.utf8_text(source)
                && text.contains(name)
            {
                return true;
            }
        } else if !p.kind().contains("comment") {
            break;
        }
    }
    false
}

/// C#: `[Test]`/`[Fact]`/`[TestMethod]` アトリビュート
fn is_csharp_test_item(n: Node, source: &[u8]) -> bool {
    n.kind() == "method_declaration"
        && has_csharp_attribute(n, source, &["Test", "TestMethod", "Fact", "Theory"])
}

/// C# のアトリビュート（`[Test]` 等）の存在チェック。
fn has_csharp_attribute(node: Node, source: &[u8], names: &[&str]) -> bool {
    // attribute_list が method_declaration の子ノードとして存在
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "attribute_list"
            && let Ok(text) = child.utf8_text(source)
        {
            for name in names {
                if text.contains(name) {
                    return true;
                }
            }
        }
    }
    false
}

/// Ruby: `describe`/`it` call 内 / `test_*` メソッド名
fn is_ruby_test_item(n: Node, source: &[u8]) -> bool {
    // RSpec: describe/it/before/after call
    if n.kind() == "call"
        && let Some(method) = n.child_by_field_name("method")
        && let Ok(name) = method.utf8_text(source)
        && matches!(name, "describe" | "context" | "it" | "before" | "after")
    {
        return true;
    }
    // Minitest: test_* メソッド
    n.kind() == "method"
        && n.child_by_field_name("name")
            .and_then(|name| name.utf8_text(source).ok())
            .is_some_and(|text| text.starts_with("test_") || text == "setup" || text == "teardown")
}

/// 直前に続く attribute_item (間のコメントは読み飛ばす) に、指定テキストを含むものがあるか。
fn has_attribute_text<'tree>(
    preceding: impl Iterator<Item = Node<'tree>>,
    source: &[u8],
    pattern: &str,
) -> bool {
    for p in preceding {
        match p.kind() {
            "attribute_item" => {
                if let Ok(text) = p.utf8_text(source)
                    && text.contains(pattern)
                {
                    return true;
                }
            }
            "line_comment" | "block_comment" => {}
            _ => break,
        }
    }
    false
}

/// テストの項目の前に並ぶ印 (属性・アノテーション) か、その間のコメントか。
fn marks_following_item(kind: &str) -> bool {
    matches!(kind, "attribute_item" | "marker_annotation" | "annotation")
        || kind.contains("comment")
}

/// `LangId` が AST ベースのテストコンテキスト判定に対応しているか。
/// 非対応言語の参照ファイルは、読まずに「テストの項目なし」とする。
fn supports_ast_test_context(lang_id: LangId) -> bool {
    matches!(
        lang_id,
        LangId::Rust
            | LangId::Python
            | LangId::Javascript
            | LangId::Typescript
            | LangId::Tsx
            | LangId::Java
            | LangId::Kotlin
            | LangId::CSharp
            | LangId::Ruby
    )
}

/// 参照ファイル 1 つの中で、テストコンテキストになる範囲。
///
/// 参照ごとに根から祖先を引くと、参照の数と、並んだ文の数や入れ子の深さの積の時間がかかる
/// (Issue #838)。木を 1 回だけ辿って範囲を集め、参照の位置は二分探索で引く。参照ファイル
/// 1 つの判定の間だけ持ち、ファイルをまたいで持ち越さない。
pub(super) enum TestRegions {
    /// パスから、ファイル全体がテストと分かる。
    WholeFile,
    /// テストの項目 ([`is_test_item`]) の範囲 `[開始, 終了)`。入れ子は外側だけを位置の順に持つ。
    Items(Vec<(Point, Point)>),
}

impl TestRegions {
    /// `path` のファイルの範囲を求める。
    ///
    /// 3 段階で判定し、必要最小限のファイルだけをパースする:
    ///   1. パス判定（ファイル読み込み不要、全言語共通）
    ///   2. 拡張子から言語を判定し、AST 判定非対応の言語は範囲なし（PHP 等）
    ///   3. 対応言語のみパースする。構文木とソースは、範囲を集めたら手放す
    pub(super) fn read(path: &str) -> Self {
        if is_test_file_path(path) {
            return Self::WholeFile;
        }
        let utf8_path = Utf8Path::new(path);
        let items = LangId::from_path(utf8_path)
            .ok()
            .filter(|&lang_id| supports_ast_test_context(lang_id))
            .and_then(|_| {
                let source = parser::read_file(utf8_path).ok()?;
                let (tree, lang_id) = parser::parse_file(utf8_path, &source).ok()?;
                Some(test_item_ranges(
                    tree.root_node(),
                    source.as_bytes(),
                    lang_id,
                ))
            })
            .unwrap_or_default();
        Self::Items(items)
    }

    /// 構文解析した `path` のファイルの範囲を求める。
    pub(super) fn in_tree(path: &str, root: Node<'_>, source: &[u8], lang_id: LangId) -> Self {
        if is_test_file_path(path) {
            Self::WholeFile
        } else if supports_ast_test_context(lang_id) {
            Self::Items(test_item_ranges(root, source, lang_id))
        } else {
            Self::Items(Vec::new())
        }
    }

    /// 参照の位置 `point` がテストコンテキスト内にあるか。
    pub(super) fn contains(&self, point: Point) -> bool {
        match self {
            Self::WholeFile => true,
            // 範囲は重ならないので、`point` 以前に始まる最後の範囲だけを見ればよい。
            Self::Items(items) => items[..items.partition_point(|&(start, _)| start <= point)]
                .last()
                .is_some_and(|&(_, end)| point < end),
        }
    }
}

/// 木の中のテストの項目の範囲を、入れ子では外側だけ、位置の順に返す。範囲に入る位置は、その
/// 位置から祖先を辿って ([`any_ancestor`]) テストの項目に着く位置と同じ。
fn test_item_ranges(root: Node<'_>, source: &[u8], lang_id: LangId) -> Vec<(Point, Point)> {
    let mut items = Vec::new();
    // 深さごとの、いま見ているノードの直前に続く印とコメント。兄弟を `prev_named_sibling` で
    // 引くと、ノードごとに根から親を探し直す。
    let mut marks: Vec<Vec<Node<'_>>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::All, |node, depth| {
        marks.truncate(depth + 1);
        marks.resize_with(depth + 1, Vec::new);
        if !node.is_named() {
            return ControlFlow::Continue(Walk::Descend);
        }
        let run = &mut marks[depth];
        let is_item = is_test_item(node, run.iter().rev().copied(), source, lang_id);
        if marks_following_item(node.kind()) {
            run.push(node);
        } else {
            run.clear();
        }
        if is_item {
            items.push((node.start_position(), node.end_position()));
            return ControlFlow::Continue(Walk::Skip);
        }
        ControlFlow::Continue(Walk::Descend)
    });
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    // Go のテストファイルパターン (*_test.go) を検出する
    #[test]
    fn is_test_file_path_go() {
        assert!(is_test_file_path("pkg/handler_test.go"));
    }

    // JS/TS の spec ファイルパターン (*.spec.ts) を検出する
    #[test]
    fn is_test_file_path_js_spec() {
        assert!(is_test_file_path("src/app.spec.ts"));
    }

    // Python のテストファイルパターン (test_*.py) を検出する
    #[test]
    fn is_test_file_path_python() {
        assert!(is_test_file_path("tests/test_main.py"));
    }

    // Ruby の spec ファイルパターン (*_spec.rb) を検出する
    #[test]
    fn is_test_file_path_ruby() {
        assert!(is_test_file_path("spec/model_spec.rb"));
    }

    // 通常のソースファイルはテストファイルと判定されない
    #[test]
    fn is_test_file_path_normal() {
        assert!(!is_test_file_path("src/main.rs"));
        assert!(!is_test_file_path("lib/handler.py"));
    }

    // ディレクトリの名前では判定しない
    #[test]
    fn is_test_file_path_ignores_directories() {
        for path in [
            "demo.test.app/src/main.py",
            "demo.spec.app/main.ts",
            "test_data/conftest.py/main.py",
        ] {
            assert!(!is_test_file_path(path), "{path}");
        }
    }

    // Windows の実ファイルのパスは `\` 区切り
    #[cfg(windows)]
    #[test]
    fn is_test_file_path_splits_backslashes() {
        for path in [
            r"C:\work\tests\test_main.py",
            r"C:\work\tests\conftest.py",
            r"C:\work\src\app.spec.ts",
            r"C:\work/tests\test_main.py",
        ] {
            assert!(is_test_file_path(path), "{path}");
        }
        for path in [
            r"C:\work\demo.test.app\src\main.py",
            r"C:\work\demo.spec.app\main.ts",
            r"C:\work\test_data\main.py",
        ] {
            assert!(!is_test_file_path(path), "{path}");
        }
    }

    /// 修正前の祖先の辿り方 (`Node::parent` を 1 段ずつ。浅い入力で比べるためだけに残す)。
    fn parent_walk(node: tree_sitter::Node) -> Vec<tree_sitter::Node> {
        let mut chain = Vec::new();
        let mut current = Some(node);
        while let Some(n) = current {
            chain.push(n);
            current = n.parent();
        }
        chain
    }

    /// 位置 `point` だけを指す範囲。
    fn range_at(point: Point) -> crate::models::location::Range {
        crate::models::location::Range {
            start: point.into(),
            end: point.into(),
        }
    }

    /// 修正前の判定: 範囲を覆うノードから祖先を 1 段ずつ辿り、テストの項目を探す。
    fn climbs_to_test_item(
        root: Node,
        source: &str,
        lang: LangId,
        range: &crate::models::location::Range,
    ) -> bool {
        descendant_for_range(root, range).is_some_and(|target| {
            parent_walk(target)
                .into_iter()
                .any(|n| is_test_item(n, preceding_named_siblings(n), source.as_bytes(), lang))
        })
    }

    fn all_nodes(root: tree_sitter::Node) -> Vec<tree_sitter::Node> {
        let mut cursor = root.walk();
        let mut nodes = vec![root];
        let mut next = 0;
        while next < nodes.len() {
            let node = nodes[next];
            nodes.extend(node.children(&mut cursor));
            next += 1;
        }
        nodes
    }

    fn samples() -> Vec<(LangId, &'static str)> {
        vec![
            (
                LangId::Rust,
                "fn prod() { helper(); }\n#[test]\nfn it_works() { let x = helper(); }\n#[cfg(test)]\nmod tests {\n    // c\n    fn util() { if true { helper() } else { 2 } }\n}\nfn broken() { let y = (1 + ; }\n",
            ),
            (
                LangId::Python,
                "def prod():\n    helper()\n\ndef test_one():\n    helper()\n\nclass T(unittest.TestCase):\n    def run(self):\n        return [helper(x) for x in y]\n\n@pytest.fixture\ndef fx():\n    return helper(\n",
            ),
            (
                LangId::Javascript,
                "function prod() { helper(); }\ndescribe('x', () => { it('y', () => { helper(1, [2]); }); });\nconst v = g(h(helper(\n",
            ),
            (
                LangId::Typescript,
                "export function prod(): void { helper(); }\ntest('t', async () => { await helper<number>(1); });\n",
            ),
            (
                LangId::Tsx,
                "export const C = () => <div>{helper()}</div>;\nit('r', () => { render(<C />); });\n",
            ),
            (
                LangId::Java,
                "class A {\n  void prod() { helper(); }\n  @Test\n  void t() { helper(); }\n  A() { helper(; }\n}\n",
            ),
            (
                LangId::Kotlin,
                "class A {\n  fun prod() { helper() }\n  @Test fun t() { helper() }\n}\n",
            ),
            (
                LangId::CSharp,
                "class A {\n  void Prod() { Helper(); }\n  [Fact]\n  public void T() { Helper(); }\n}\n",
            ),
            (
                LangId::Ruby,
                "def prod\n  helper\nend\ndescribe 'x' do\n  it 'y' do\n    helper(1)\n  end\nend\ndef test_one\n  helper\nend\n",
            ),
        ]
    }

    /// 根から 1 回だけ降りて作る祖先の列が、修正前の `Node::parent` を 1 段ずつ
    /// たどった列と、浅い入力の全ノード (無名・幅 0・ERROR を含む) で一致する。
    /// 各言語のテスト判定は祖先の列への述語なので、判定結果も修正前と一致する。
    #[test]
    fn ancestors_and_test_context_match_parent_walk() {
        for (lang, source) in samples() {
            let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
            let root = tree.root_node();
            let mut fast_paths = 0;
            let mut test_ranges = 0;
            for node in all_nodes(root) {
                let ids = |chain: Vec<Node>| chain.iter().map(|n| n.id()).collect::<Vec<_>>();
                assert_eq!(
                    ids(ancestors_inclusive(root, node)),
                    ids(parent_walk(node)),
                    "{lang:?} {} {:?}",
                    node.kind(),
                    node.byte_range()
                );
                fast_paths += usize::from(path_from_root(root, node).is_some());

                let range = node.range().into();
                let expected = climbs_to_test_item(root, source, lang, &range);
                assert_eq!(
                    is_in_test_context(root, source.as_bytes(), &range, lang, "src/prod"),
                    expected,
                    "{lang:?} {} {:?}",
                    node.kind(),
                    node.byte_range()
                );
                test_ranges += usize::from(expected);
            }
            assert!(fast_paths > 0, "{lang:?}: 根から降りる経路を通る");
            assert!(test_ranges > 0, "{lang:?}: テスト内と判定される範囲を含む");
        }
    }

    /// 参照ファイルごとに 1 回だけ集めるテストの範囲は、どの位置でも、その位置から祖先を辿る
    /// 修正前の判定と一致する。印とコメントの並び・入れ子の項目と、1 文字を消して構文エラーから
    /// 回復した木 (ERROR・補われたトークン) も比べる。
    #[test]
    fn test_regions_match_ancestor_walk_at_every_position() {
        let marked = [
            (
                LangId::Rust,
                "#[cfg(test)]\nuse a::b;\nmod plain { fn f() { g(); } }\n#[allow(x)]\n// c\n#[cfg(test)]\n/* d */\nmod t {\n    #[test]\n    fn a() { g(); }\n    fn b() { g(); }\n}\nfn last() { #[test] fn inner() { g(); } g(); }\n",
            ),
            (
                LangId::Java,
                "class A {\n  @Test // c\n  @Slow void a() { g(); }\n  // @Test\n  void b() { g(); }\n  static class B { @Test void c() { g(); } void d() { g(); } }\n}\n",
            ),
            (
                LangId::Python,
                "@app.route('/')\n@pytest.mark.slow\nclass A:\n    def b(self):\n        def test_c():\n            g()\n        g()\ng()\n",
            ),
        ];
        let mut inside = 0;
        for (lang, source) in samples().into_iter().chain(marked) {
            let broken = (0..source.len()).step_by(3).map(|at| {
                let mut text = source.to_owned();
                text.remove(at);
                text
            });
            for text in std::iter::once(source.to_owned()).chain(broken) {
                let tree = parser::parse_source(text.as_bytes(), lang).unwrap();
                let root = tree.root_node();
                let regions = TestRegions::Items(test_item_ranges(root, text.as_bytes(), lang));
                let mut point = Point::default();
                for byte in text.bytes() {
                    let expected = climbs_to_test_item(root, &text, lang, &range_at(point));
                    assert_eq!(
                        regions.contains(point),
                        expected,
                        "{lang:?} {point:?} {text}"
                    );
                    inside += usize::from(expected);
                    point = if byte == b'\n' {
                        Point::new(point.row + 1, 0)
                    } else {
                        Point::new(point.row, point.column + 1)
                    };
                }
            }
        }
        assert!(inside > 0, "テスト内の位置を含む");
    }

    /// 深い入れ子の中の参照も、深さに比例する時間で判定できる。修正前は祖先 1 段ごとに
    /// `Node::parent` が根から辿り直すため、4 万段の use ツリーで数分かかっていた。
    /// 参照ファイルの範囲を集める走査も、入れ子の関数ごとに直前の兄弟を引き直さない。
    #[test]
    fn deep_reference_is_judged_within_deadline() {
        let handle = std::thread::spawn(|| {
            let depth = 40_000;
            let deep_use = format!(
                "use crate::{{{}f{}}};\n",
                "m::{".repeat(depth),
                "}".repeat(depth)
            );
            let mut results = Vec::new();
            for (lang, source, path) in [
                (
                    LangId::Rust,
                    format!("fn prod() {{}}\n{deep_use}"),
                    "src/c.rs",
                ),
                (
                    LangId::Rust,
                    format!("#[cfg(test)]\nmod tests {{\n{deep_use}}}\n"),
                    "src/c.rs",
                ),
                (
                    LangId::Javascript,
                    format!(
                        "describe('d', () => {{ v = {}f(1){}; }});\n",
                        "g(".repeat(depth),
                        ")".repeat(depth)
                    ),
                    "src/c.js",
                ),
            ] {
                let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
                let root = tree.root_node();
                let offset = source.find("f}").or_else(|| source.find("f(1)")).unwrap();
                let line = source[..offset].matches('\n').count();
                let column = offset - source[..offset].rfind('\n').map_or(0, |i| i + 1);
                let point = Point::new(line, column);
                let range = range_at(point);
                let target = descendant_for_range(root, &range).unwrap();
                assert!(
                    path_from_root(root, target).is_some(),
                    "{lang:?}: 根から降りる"
                );
                let inside = is_in_test_context(root, source.as_bytes(), &range, lang, path);
                let items = test_item_ranges(root, source.as_bytes(), lang);
                assert_eq!(TestRegions::Items(items).contains(point), inside);
                results.push(inside);
            }
            let source = format!(
                "{}#[test] fn t() {{}}{}",
                "fn a() { ".repeat(depth / 2),
                " }".repeat(depth / 2)
            );
            let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
            let items = test_item_ranges(tree.root_node(), source.as_bytes(), LangId::Rust);
            let start = source.find("fn t").unwrap();
            assert_eq!(items, [(Point::new(0, start), Point::new(0, start + 9))]);
            results
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !handle.is_finished() {
            assert!(
                std::time::Instant::now() < deadline,
                "深い入力の判定が 60 秒で終わらない"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(handle.join().unwrap(), vec![false, true, true]);
    }
}
