use std::collections::HashSet;

use anyhow::Result;
use streaming_iterator::StreamingIterator;
use tree_sitter::{Node, QueryCursor};

use crate::language::LangId;
use crate::models::import::{ImportEdge, ImportKind};

/// パース済み AST から import エッジを抽出する。
pub fn extract_imports(root: Node<'_>, source: &[u8], lang_id: LangId) -> Result<Vec<ImportEdge>> {
    let (query_src, kind) = import_query(lang_id);
    if query_src.is_empty() {
        return Ok(Vec::new());
    }

    let query = crate::engine::query_cache::builtin_query(lang_id, query_src)?;
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&query, root, source);

    let mut edges = Vec::new();
    // Zig の @import を囲む通常の呼び出しと、TS の import_require_clause を囲む文。
    // 子を条件にせず、入った時点で捕捉する。範囲を出たら外側の文に戻る。
    let mut enclosing: Vec<Node<'_>> = Vec::new();
    while let Some(m) = matches.next() {
        let mut statement = None;
        for capture in m.captures() {
            let node = capture.node;
            let name = query.capture_names()[capture.index as usize];
            match name {
                "import.statement" => {
                    statement = Some(node);
                    continue;
                }
                "import.enclosing" | "import.source" => {
                    while enclosing
                        .last()
                        .is_some_and(|outer| outer.end_byte() <= node.start_byte())
                    {
                        enclosing.pop();
                    }
                    if name == "import.enclosing" {
                        enclosing.push(node);
                        continue;
                    }
                }
                _ => continue,
            }

            let source_text = node.utf8_text(source).unwrap_or("");
            if source_text.is_empty() {
                continue;
            }
            if node.kind() == "template_string" && template_has_substitution(node) {
                // `${expr}` を含む template literal は静的な依存先を確定できない。
                continue;
            }
            if has_interpolation(node) {
                // `#{expr}` (Ruby) や `"$var"` (PHP) も、実行するまで依存先が決まらない。
                continue;
            }

            // ソーステキストをクリーンアップ（文字列リテラルの引用符を除去）
            let mut clean_source = source_text
                .trim_matches(|c| c == '"' || c == '\'' || c == '`')
                .to_string();

            // Bash の source 引数や、呼び出しの外にある Zig の @import は文字列自体を使う。
            let import_node = statement
                .or_else(|| enclosing.last().copied())
                .unwrap_or(node);
            // PHP のパターン 1 は grouped use。宣言側の名前空間を各要素に補う。
            if lang_id == LangId::Php
                && m.pattern_index == 1
                && let Some(prefix) = php_group_use_prefix(import_node, source)
            {
                clean_source = format!("{prefix}\\{clean_source}");
            }

            let context = import_node.utf8_text(source).unwrap_or("").to_string();

            // クエリのパターン番号から実際の import 種別を決定する。
            let actual_kind = determine_kind(lang_id, m.pattern_index, kind);

            edges.push(ImportEdge {
                source: clean_source,
                line: import_node.start_position().row,
                kind: actual_kind,
                context,
            });
        }
    }

    Ok(edges)
}

/// template literal が `${expr}` のような置換を含むかを AST で判定する。
fn template_has_substitution(node: Node<'_>) -> bool {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .any(|child| child.kind() == "template_substitution")
}

/// Ruby と PHP の文字列が、式展開を含むか。
pub(super) fn has_interpolation(node: Node<'_>) -> bool {
    let mut cursor = node.walk();
    match node.kind() {
        "string" => node
            .named_children(&mut cursor)
            .any(|child| child.kind() == "interpolation"),
        "encapsed_string" => node
            .named_children(&mut cursor)
            .any(|child| !matches!(child.kind(), "string_content" | "escape_sequence")),
        _ => false,
    }
}

/// ファイル内の import/use 文が占める行 (0-indexed) の集合を返す。
///
/// 複数行 grouped use ブロック (`use foo::{\n  a,\n  b,\n};`) の継続行も含むため、
/// 行頭テキスト判定では拾えない継続行のシンボル参照を import として識別できる。
/// `is_modified_closed_in_diff` の closed 判定で「import 行の参照は signature 変更に
/// 追随不要」と扱うために使う (api.mod 誤検出 2026-05-31 対応)。
pub fn import_statement_lines(root: Node<'_>) -> HashSet<usize> {
    let mut lines = HashSet::new();
    collect_import_statement_lines(root, &mut lines);
    lines
}

/// import 系ノードの行範囲を集める。import 文の中はさらに潜らない。
///
/// 木全体を辿るので、子 1 段ごとに再帰すると深い式を持つファイル 1 つでスタックを
/// 使い切る。children の再帰と同じ順序で反復して辿る。
fn collect_import_statement_lines(root: Node<'_>, lines: &mut HashSet<usize>) {
    use std::ops::ControlFlow;

    use crate::engine::tree_walk::{Children, Walk, walk_preorder};

    // 宣言系のみ対象 (require()/@import 等の呼び出し式は実行コードなので除く)。
    const IMPORT_STATEMENT_KINDS: &[&str] = &[
        "use_declaration",
        "import_statement",
        "import_from_statement",
        "import_declaration",
        "namespace_use_declaration",
        "using_directive",
        "import_header",
        "preproc_include",
    ];
    let _: ControlFlow<()> = walk_preorder(root, Children::All, |node, _| {
        if IMPORT_STATEMENT_KINDS.contains(&node.kind()) {
            for row in node.start_position().row..=node.end_position().row {
                lines.insert(row);
            }
            return ControlFlow::Continue(Walk::Skip);
        }
        ControlFlow::Continue(Walk::Descend)
    });
}

fn php_group_use_prefix<'a>(declaration: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    let mut cursor = declaration.walk();
    declaration
        .named_children(&mut cursor)
        .find(|child| child.kind() == "namespace_name")?
        .utf8_text(source)
        .ok()
}

/// 言語とパターンに基づき実際の ImportKind を決定する。
fn determine_kind(lang_id: LangId, pattern_index: usize, default: ImportKind) -> ImportKind {
    match lang_id {
        // JS/TS: パターン 0 = import 文、1 = require()、2 = 動的 import()。
        // 3 = `export … from`、4 = TS の `import x = require()` (JS のクエリには無い)。
        LangId::Javascript | LangId::Typescript | LangId::Tsx => match pattern_index {
            1 | 4 => ImportKind::Require,
            3 => ImportKind::Reexport,
            _ => ImportKind::Import,
        },
        // PHP: 0・1 = use、2・3 = require / require_once、4・5 = include / include_once。
        LangId::Php => match pattern_index {
            2 | 3 => ImportKind::Require,
            4 | 5 => ImportKind::Include,
            _ => default,
        },
        _ => default,
    }
}

/// 言語別の import 文用 tree-sitter クエリを返す。
/// (クエリ文字列, デフォルト ImportKind) を返す。
fn import_query(lang_id: LangId) -> (&'static str, ImportKind) {
    match lang_id {
        LangId::Rust => (
            r#"
            (use_declaration argument: (_) @import.source) @import.statement
            (extern_crate_declaration name: (identifier) @import.source) @import.statement
            "#,
            ImportKind::Use,
        ),
        LangId::Python => (
            r#"
            (import_statement name: (dotted_name) @import.source) @import.statement
            (import_statement name: (aliased_import name: (dotted_name) @import.source)) @import.statement
            (import_from_statement module_name: (dotted_name) @import.source) @import.statement
            (import_from_statement module_name: (relative_import) @import.source) @import.statement
            "#,
            ImportKind::Import,
        ),
        LangId::Javascript => (
            r#"
            (import_statement source: (string) @import.source) @import.statement
            (call_expression
              function: (identifier) @fn_name
              arguments: (arguments . (string) @import.source)
              (#eq? @fn_name "require")) @import.statement
            (call_expression
              function: (import)
              arguments: [
                (arguments . [(string) (template_string)] @import.source)
                (arguments . (comment)+ . [(string) (template_string)] @import.source)]) @import.statement
            (export_statement source: (string) @import.source) @import.statement
            "#,
            ImportKind::Import,
        ),
        LangId::Typescript | LangId::Tsx => (
            r#"
            (import_statement source: (string) @import.source) @import.statement
            (call_expression
              function: (identifier) @fn_name
              arguments: (arguments . (string) @import.source)
              (#eq? @fn_name "require")) @import.statement
            (call_expression
              function: (import)
              arguments: [
                (arguments . [(string) (template_string)] @import.source)
                (arguments . (comment)+ . [(string) (template_string)] @import.source)]) @import.statement
            (export_statement source: (string) @import.source) @import.statement
            (import_require_clause source: (string) @import.source)
            (import_statement) @import.enclosing
            "#,
            ImportKind::Import,
        ),
        LangId::Go => (
            r#"(import_spec path: (interpreted_string_literal) @import.source) @import.statement"#,
            ImportKind::Import,
        ),
        LangId::Java => (
            r#"(import_declaration (scoped_identifier) @import.source) @import.statement"#,
            ImportKind::Import,
        ),
        LangId::C | LangId::Cpp => (
            r#"(preproc_include path: (_) @import.source) @import.statement"#,
            ImportKind::Include,
        ),
        // 末尾アンカー `.` で **最後の子だけ**を捕捉する。アンカー無しだと
        // `using Alias = System.Text.StringBuilder;` の alias 名 `Alias` も import 元として
        // 出てしまい、実在しない依存先が 1 件増える。
        LangId::CSharp => (
            r#"(using_directive (_) @import.source .) @import.statement"#,
            ImportKind::Use,
        ),
        // 先頭アンカー `.` で clause の **最初の要素だけ**を捕捉する。アンカー無しだと
        // `use App\Services\Mailer as M;` の alias `M` や、grouped の
        // `use App\Services\{Mailer as M2};` の `App\Services\M2` (実在しない FQN) が
        // import 元として出る。Python は `(aliased_import name: (dotted_name))` で
        // 同じ問題を既に回避しており (Issue 2026-07-10)、alias を出すのが設計意図でない
        // ことの証左になっている。
        LangId::Php => (
            r#"
            (namespace_use_declaration
              (namespace_use_clause
                . [(qualified_name) (name)] @import.source)) @import.statement
            (namespace_use_declaration
              (namespace_use_group
                (namespace_use_clause
                  . [(qualified_name) (name)] @import.source))) @import.statement
            [(require_expression [(string) (encapsed_string)] @import.source)
             (require_once_expression [(string) (encapsed_string)] @import.source)] @import.statement
            [(require_expression (parenthesized_expression [(string) (encapsed_string)] @import.source))
             (require_once_expression (parenthesized_expression [(string) (encapsed_string)] @import.source))] @import.statement
            [(include_expression [(string) (encapsed_string)] @import.source)
             (include_once_expression [(string) (encapsed_string)] @import.source)] @import.statement
            [(include_expression (parenthesized_expression [(string) (encapsed_string)] @import.source))
             (include_once_expression (parenthesized_expression [(string) (encapsed_string)] @import.source))] @import.statement
            "#,
            ImportKind::Use,
        ),
        LangId::Kotlin => (
            r#"(import_header (identifier) @import.source) @import.statement"#,
            ImportKind::Import,
        ),
        LangId::Swift => (
            r#"(import_declaration (identifier) @import.source) @import.statement"#,
            ImportKind::Import,
        ),
        LangId::Bash => (
            // bash の `source <path>` / `. <path>` によるファイル読み込みを import として扱う。
            // 最初の word/string 引数を source として抽出する (アンカー `.` で command_name
            // 直後のもののみ)。
            r#"
            (command
              name: (command_name (word) @_cmd) .
              argument: [(word) (string) (raw_string)] @import.source
              (#match? @_cmd "^(source|\\.)$"))
            "#,
            ImportKind::Import,
        ),
        LangId::Zig => (
            r#"
            (builtin_function
              (builtin_identifier) @fn_name
              (arguments (string) @import.source)
              (#eq? @fn_name "@import"))
            (call_expression) @import.enclosing
            "#,
            ImportKind::Import,
        ),
        LangId::Ruby => (
            r#"
            (call
              method: (identifier) @fn_name
              arguments: (argument_list (string) @import.source)
              (#match? @fn_name "^(require|require_relative)$")) @import.statement
            "#,
            ImportKind::Require,
        ),
        // Xojo の using_statement は grammar rule 上存在するが node-types.json に
        // 公開されないため、現時点では import 抽出は非対応 (後続課題)。
        LangId::Xojo => ("", ImportKind::Use),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;
    use tree_sitter::Query;

    #[test]
    fn require_chains_capture_each_call_with_its_source() {
        let terms: Vec<_> = (0..128).map(|i| format!("require('./m{i}')")).collect();
        for lang in [LangId::Javascript, LangId::Typescript, LangId::Tsx] {
            let (query_src, _) = import_query(lang);
            let query = crate::engine::query_cache::builtin_query(lang, query_src).unwrap();
            for separator in [" +\n", ",\n"] {
                let source = format!("const msg = [\n{}\n];", terms.join(separator));
                let bytes = source.as_bytes();
                let tree = parser::parse_source(bytes, lang).unwrap();
                let root = tree.root_node();
                let edges = extract_imports(root, bytes, lang).unwrap();
                assert_eq!(edges.len(), terms.len());
                for (i, edge) in edges.iter().enumerate() {
                    assert_eq!(edge.context, terms[i]);
                    assert_eq!(edge.source, format!("./m{i}"));
                    assert_eq!(edge.line, i + 1);
                    assert_eq!(edge.kind, ImportKind::Require);
                }

                // 名前から親を探し直さず、その場で呼び出し式を取得できること。
                let mut cursor = QueryCursor::new();
                let mut matches = cursor.matches(&query, root, bytes);
                let mut count = 0;
                while let Some(m) = matches.next() {
                    let statement = m
                        .captures()
                        .iter()
                        .find(|c| query.capture_names()[c.index as usize] == "import.statement");
                    let call = statement.expect("require の呼び出し式").node;
                    assert_eq!(call.utf8_text(bytes).unwrap(), terms[count]);
                    count += 1;
                }
                assert_eq!(count, terms.len());
            }
        }
    }

    #[test]
    fn imports_preserve_statement_context_and_source_fallback() {
        let cases: &[(LangId, &str, &str, usize, &str)] = &[
            (
                LangId::Rust,
                "use crate::a;",
                "crate::a",
                0,
                "use crate::a;",
            ),
            (
                LangId::Typescript,
                "import x = require('m');",
                "m",
                0,
                "import x = require('m');",
            ),
            (
                LangId::Javascript,
                "f(import(\n'pkg'))",
                "pkg",
                0,
                "import(\n'pkg')",
            ),
            (
                LangId::Php,
                "<?php\nuse A\\{B as C};",
                "A\\B",
                1,
                "use A\\{B as C};",
            ),
            (
                LangId::Php,
                "<?php\ninclude_once(\n'a.php');",
                "a.php",
                1,
                "include_once(\n'a.php')",
            ),
            (
                LangId::Ruby,
                "f(require_relative 'x')",
                "x",
                0,
                "require_relative 'x'",
            ),
            (LangId::Bash, "source 'init.sh'", "init.sh", 0, "'init.sh'"),
        ];
        for &(lang, source, name, line, context) in cases {
            let source = source.as_bytes();
            let tree = parser::parse_source(source, lang).unwrap();
            let edges = extract_imports(tree.root_node(), source, lang).unwrap();
            assert_eq!(edges.len(), 1, "{lang:?}");
            assert_eq!(edges[0].source, name, "{lang:?}");
            assert_eq!(edges[0].line, line, "{lang:?}");
            assert_eq!(edges[0].context, context, "{lang:?}");
        }

        let zig = br#"const x = f(
    g(@import("a")),
    @import("b"),
);
const y = @import("c");"#;
        let tree = parser::parse_source(zig, LangId::Zig).unwrap();
        let edges = extract_imports(tree.root_node(), zig, LangId::Zig).unwrap();
        assert_eq!(edges.len(), 3);
        assert_eq!(edges[0].line, 1);
        assert_eq!(edges[0].context, r#"g(@import("a"))"#);
        assert_eq!(edges[1].line, 0);
        assert_eq!(
            edges[1].context,
            "f(\n    g(@import(\"a\")),\n    @import(\"b\"),\n)"
        );
        assert_eq!(edges[2].line, 4);
        assert_eq!(edges[2].context, r#""c""#);
    }

    fn sources_kinds_lines(source: &[u8], lang: LangId) -> Vec<(String, ImportKind, usize)> {
        let tree = parser::parse_source(source, lang).unwrap();
        extract_imports(tree.root_node(), source, lang)
            .unwrap()
            .into_iter()
            .map(|edge| (edge.source, edge.kind, edge.line))
            .collect()
    }

    /// `export … from` は reexport、TS の `import x = require()` は require として出る。
    #[test]
    fn extract_imports_ts_reexport_and_import_require() {
        let source = b"import legacy = require('./legacy');\n\
export { convert } from './rates';\n\
export * from './b';\n\
export type { E } from './e';\n\
import type t = require('./t');\n\
export type * from './u';\n\
export * as ns from './n';\n\
import { a } from './a';\n\
export const local = 1;\n";
        for lang in [LangId::Typescript, LangId::Tsx] {
            assert_eq!(
                sources_kinds_lines(source, lang),
                vec![
                    ("./legacy".to_string(), ImportKind::Require, 0),
                    ("./rates".to_string(), ImportKind::Reexport, 1),
                    ("./b".to_string(), ImportKind::Reexport, 2),
                    ("./e".to_string(), ImportKind::Reexport, 3),
                    ("./t".to_string(), ImportKind::Require, 4),
                    ("./u".to_string(), ImportKind::Reexport, 5),
                    ("./n".to_string(), ImportKind::Reexport, 6),
                    ("./a".to_string(), ImportKind::Import, 7),
                ],
                "{lang:?}"
            );
        }
    }

    /// JavaScript の `export … from` も reexport として出る。`export const c = require()` は require のまま。
    #[test]
    fn extract_imports_javascript_reexport() {
        let source = b"export { a } from './a';\n\
export * from './b';\n\
export const c = require('./c');\n\
export default function f() {}\n";
        assert_eq!(
            sources_kinds_lines(source, LangId::Javascript),
            vec![
                ("./a".to_string(), ImportKind::Reexport, 0),
                ("./b".to_string(), ImportKind::Reexport, 1),
                ("./c".to_string(), ImportKind::Require, 2),
            ]
        );
    }

    /// PHP の require・include は、文字列だけの引数を出す。連結・変数・式展開は出さない。
    #[test]
    fn extract_imports_php_require_and_include_static_strings_only() {
        let source = b"<?php\n\
require 'bootstrap.php';\n\
include 'config/app.php';\n\
include_once('helpers.php');\n\
require_once \"lib.php\";\n\
require_once __DIR__ . '/vendor/autoload.php';\n\
require \"b/$x.php\";\n\
require $path;\n\
use App\\Kernel;\n";
        assert_eq!(
            sources_kinds_lines(source, LangId::Php),
            vec![
                ("bootstrap.php".to_string(), ImportKind::Require, 1),
                ("config/app.php".to_string(), ImportKind::Include, 2),
                ("helpers.php".to_string(), ImportKind::Include, 3),
                ("lib.php".to_string(), ImportKind::Require, 4),
                ("App\\Kernel".to_string(), ImportKind::Use, 8),
            ]
        );
    }

    /// Ruby の式展開を含む require は、依存先が決まらないので出さない。
    #[test]
    fn extract_imports_ruby_skips_interpolated_require() {
        let source = b"require \"json\"\n\
require \"plugins/#{name}_plugin\"\n\
require_relative \"x\"\n\
require_relative \"gen/#{kind}\"\n";
        assert_eq!(
            sources_kinds_lines(source, LangId::Ruby),
            vec![
                ("json".to_string(), ImportKind::Require, 0),
                ("x".to_string(), ImportKind::Require, 2),
            ]
        );
    }

    /// Rust の `extern crate` は出す。Python の `from __future__ import` は、コンパイラーへの指示で依存ではない。
    #[test]
    fn extract_imports_rust_extern_crate_but_not_python_future() {
        assert_eq!(
            sources_kinds_lines(
                b"extern crate alloc;\nextern crate foo as bar;\nuse std::fmt;\n",
                LangId::Rust
            ),
            vec![
                ("alloc".to_string(), ImportKind::Use, 0),
                ("foo".to_string(), ImportKind::Use, 1),
                ("std::fmt".to_string(), ImportKind::Use, 2),
            ]
        );
        assert_eq!(
            sources_kinds_lines(
                b"from __future__ import annotations\nimport os\n",
                LangId::Python
            ),
            vec![("os".to_string(), ImportKind::Import, 1)]
        );
    }

    /// Rust の use 宣言が正しく抽出される
    #[test]
    fn extract_imports_rust() {
        let source = b"use std::collections::HashMap;\nuse anyhow::Result;\n\nfn main() {}";
        let tree = parser::parse_source(source, LangId::Rust).unwrap();
        let root = tree.root_node();

        let imports = extract_imports(root, source, LangId::Rust).unwrap();
        assert_eq!(imports.len(), 2);
        assert_eq!(imports[0].source, "std::collections::HashMap");
        assert_eq!(imports[0].kind, ImportKind::Use);
        assert_eq!(imports[1].source, "anyhow::Result");
    }

    /// Python の import/from import が正しく抽出される
    #[test]
    fn extract_imports_python() {
        let source = b"import os\nfrom collections import defaultdict\n";
        let tree = parser::parse_source(source, LangId::Python).unwrap();
        let root = tree.root_node();

        let imports = extract_imports(root, source, LangId::Python).unwrap();
        assert_eq!(imports.len(), 2);
        assert_eq!(imports[0].source, "os");
        assert_eq!(imports[0].kind, ImportKind::Import);
        assert_eq!(imports[1].source, "collections");
    }

    /// JavaScript の import と require() が正しく抽出される
    #[test]
    fn extract_imports_javascript() {
        let source = b"import { foo } from './bar';\nconst x = require('lodash');\n";
        let tree = parser::parse_source(source, LangId::Javascript).unwrap();
        let root = tree.root_node();

        let imports = extract_imports(root, source, LangId::Javascript).unwrap();
        assert_eq!(imports.len(), 2);
        assert_eq!(imports[0].source, "./bar");
        assert_eq!(imports[0].kind, ImportKind::Import);
        assert_eq!(imports[1].source, "lodash");
        assert_eq!(imports[1].kind, ImportKind::Require);
    }

    /// JS/TS/TSX の動的 import は静的に確定できる文字列だけを抽出する。
    #[test]
    fn extract_imports_js_ts_dynamic_imports_static_sources_only() {
        let source = br#"import { value } from "./static";
const boot = import("./boot", "./ignored-dynamic");
export function outer() {
    async function inner() {
        return await import(`./dep`);
    }
    return inner;
}
const skipped = import(`./${name}`);
const fake = fooimport("./fake");
// import("./commented");
const lodash = require("lodash", "ignored-require");
const magic = import(/* webpackChunkName: "chunk" */ "./magic");
const multiple = import(/* a */ /* b */ "./multiple", opts);
const unknown = import(expr, "./decoy");
const unknownComment = import(expr /* c */, "./decoy-comment");
const leadingComment = import(/* c */ expr, "./leading-decoy");
const surroundingComments = import(/* a */ expr /* b */, "./surrounding-decoy");
"#;

        for lang in [LangId::Javascript, LangId::Typescript, LangId::Tsx] {
            let tree = parser::parse_source(source, lang).unwrap();
            let imports = extract_imports(tree.root_node(), source, lang).unwrap();
            let sources: Vec<&str> = imports.iter().map(|edge| edge.source.as_str()).collect();

            assert_eq!(
                sources,
                vec![
                    "./static",
                    "./boot",
                    "./dep",
                    "lodash",
                    "./magic",
                    "./multiple"
                ]
            );
            assert_eq!(imports[0].kind, ImportKind::Import);
            assert_eq!(imports[1].kind, ImportKind::Import);
            assert_eq!(imports[2].kind, ImportKind::Import);
            assert_eq!(imports[3].kind, ImportKind::Require);
            assert_eq!(imports[1].line, 1);
            assert_eq!(imports[2].line, 4);
        }
    }

    /// Bash の `source <file>` と `. <file>` をファイル読み込み import として抽出する
    #[test]
    fn extract_imports_bash_source_and_dot() {
        let source = b"#!/bin/bash\n\
source ./helper.sh\n\
. ./utils.sh\n\
source \"./quoted.sh\"\n\
echo not_source\n";
        let tree = parser::parse_source(source, LangId::Bash).unwrap();
        let root = tree.root_node();

        let imports = extract_imports(root, source, LangId::Bash).unwrap();
        let sources: Vec<String> = imports
            .iter()
            .map(|i| i.source.trim_matches('"').to_string())
            .collect();
        assert!(
            sources.contains(&"./helper.sh".to_string()),
            "source <file> を import として拾うべき: {sources:?}"
        );
        assert!(
            sources.contains(&"./utils.sh".to_string()),
            ". <file> (source の短縮形) を import として拾うべき: {sources:?}"
        );
        assert!(
            sources.iter().any(|s| s.contains("quoted.sh")),
            "クォート付きパスも拾うべき: {sources:?}"
        );
        // 通常のコマンドは import に含めない
        assert!(
            !sources.iter().any(|s| s == "not_source"),
            "通常コマンドの引数は import に入ってはならない: {sources:?}"
        );
    }

    /// Go の import が正しく抽出される
    #[test]
    fn extract_imports_go() {
        let source = b"package main\n\nimport \"fmt\"\n\nfunc main() {}";
        let tree = parser::parse_source(source, LangId::Go).unwrap();
        let root = tree.root_node();

        let imports = extract_imports(root, source, LangId::Go).unwrap();
        assert_eq!(imports.len(), 1);
        // Go はダブルクォートを含む場合があるがクリーンアップされる
        let clean = imports[0].source.trim_matches('"');
        assert_eq!(clean, "fmt");
    }

    /// 全言語の import クエリが構文的に有効（空文字列を除く）
    #[test]
    fn import_query_all_languages_valid() {
        let all_langs = [
            LangId::Rust,
            LangId::Python,
            LangId::Javascript,
            LangId::Typescript,
            LangId::Tsx,
            LangId::Go,
            LangId::Java,
            LangId::C,
            LangId::Cpp,
            LangId::CSharp,
            LangId::Php,
            LangId::Kotlin,
            LangId::Swift,
            LangId::Ruby,
            LangId::Zig,
            LangId::Xojo,
        ];

        for lang in all_langs {
            let (query_src, _kind) = import_query(lang);
            if query_src.is_empty() {
                continue;
            }
            let language = lang.ts_language();
            let result = Query::new(&language, query_src);
            assert!(
                result.is_ok(),
                "{lang:?} の import クエリがパースに失敗: {:?}",
                result.err()
            );
        }
    }

    /// determine_kind が JS/TS でパターンインデックスに応じた正しい種別を返す。
    #[test]
    fn determine_kind_js_patterns() {
        assert_eq!(
            determine_kind(LangId::Javascript, 0, ImportKind::Import),
            ImportKind::Import
        );
        assert_eq!(
            determine_kind(LangId::Javascript, 1, ImportKind::Import),
            ImportKind::Require
        );
        assert_eq!(
            determine_kind(LangId::Javascript, 2, ImportKind::Import),
            ImportKind::Import
        );
        // 非 JS/TS 言語はデフォルトを返す
        assert_eq!(
            determine_kind(LangId::Rust, 0, ImportKind::Use),
            ImportKind::Use
        );
        assert_eq!(
            determine_kind(LangId::Rust, 1, ImportKind::Use),
            ImportKind::Use
        );
    }

    /// Python の aliased import / relative import を取りこぼさない
    /// (Issue 2026-07-10-imports-python-alias-relative-php-group)。
    #[test]
    fn python_aliased_and_relative_imports_extracted() {
        let source = b"import numpy as np\nimport a.b.c as abc\nfrom . import sibling\nfrom .relative import helper\nfrom ..pkg import thing\n";
        let tree = crate::engine::parser::parse_source(source, LangId::Python).unwrap();
        let edges = extract_imports(tree.root_node(), source, LangId::Python).unwrap();
        let sources: Vec<&str> = edges.iter().map(|e| e.source.as_str()).collect();
        assert_eq!(sources, vec!["numpy", "a.b.c", ".", ".relative", "..pkg"]);
    }

    /// PHP grouped use は宣言側 prefix と合成して完全修飾で出力する。
    #[test]
    fn php_grouped_use_extracted_with_prefix() {
        let source = b"<?php\nuse App\\Services\\{Mailer, Logger};\nuse Single\\Plain;\n";
        let tree = crate::engine::parser::parse_source(source, LangId::Php).unwrap();
        let edges = extract_imports(tree.root_node(), source, LangId::Php).unwrap();
        let sources: Vec<&str> = edges.iter().map(|e| e.source.as_str()).collect();
        assert!(sources.contains(&"App\\Services\\Mailer"), "{sources:?}");
        assert!(sources.contains(&"App\\Services\\Logger"), "{sources:?}");
        assert!(sources.contains(&"Single\\Plain"), "{sources:?}");
    }

    /// 修正前の再帰版 (浅い入力でだけ使う参照実装)。
    fn collect_import_statement_lines_recursive(node: Node<'_>, lines: &mut HashSet<usize>) {
        const IMPORT_STATEMENT_KINDS: &[&str] = &[
            "use_declaration",
            "import_statement",
            "import_from_statement",
            "import_declaration",
            "namespace_use_declaration",
            "using_directive",
            "import_header",
            "preproc_include",
        ];
        if IMPORT_STATEMENT_KINDS.contains(&node.kind()) {
            for row in node.start_position().row..=node.end_position().row {
                lines.insert(row);
            }
            return;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            collect_import_statement_lines_recursive(child, lines);
        }
    }

    /// import 文の行集合は、反復版と再帰版で一致する (複数行の use / 入れ子の mod を含む)。
    #[test]
    fn import_statement_lines_match_recursive_version() {
        let cases: [(LangId, &str); 6] = [
            (
                LangId::Rust,
                "use std::{\n    fmt,\n    io,\n};\nmod inner {\n    use super::fmt;\n    fn f() { let _ = fmt::Error; }\n}\n",
            ),
            (
                LangId::Typescript,
                "import {\n  a,\n  b,\n} from \"./x\";\nexport function f() { return require(\"y\"); }\n",
            ),
            (
                LangId::Python,
                "import os\nfrom pkg import (\n    a,\n    b,\n)\ndef f():\n    import sys\n    return sys\n",
            ),
            (
                LangId::Php,
                "<?php\nnamespace App;\nuse App\\Services\\{\n    Mailer,\n    Logger\n};\nfunction f() { return 1; }\n",
            ),
            (
                LangId::CSharp,
                "using System;\nusing Alias = System.Text.StringBuilder;\nnamespace N { class C {} }\n",
            ),
            (
                LangId::Cpp,
                "#include <vector>\n#include \"a.h\"\nnamespace n {\n#include \"inner.h\"\nint f() { return 0; }\n}\n",
            ),
        ];
        for (lang, source) in cases {
            let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
            let actual = import_statement_lines(tree.root_node());
            let mut expected = HashSet::new();
            collect_import_statement_lines_recursive(tree.root_node(), &mut expected);
            assert_eq!(actual, expected, "{lang:?}");
            assert!(!actual.is_empty(), "{lang:?}: import 行を集めている");
        }
    }

    /// 深い式を持つファイルでも、import 行の収集がスタックを使い切らない。子プロセスの
    /// 256 KiB のスタックで 2 万段の括弧を辿り、深い式の後ろの import も拾う
    /// (再帰版はここで溢れて子プロセスごと落ちる)。
    #[test]
    fn import_statement_lines_handle_deep_expressions() {
        crate::engine::tree_walk::run_deep_test_isolated(
            module_path!(),
            "import_statement_lines_handle_deep_expressions",
            || {
                let source = format!(
                    "import {{ a }} from \"./a\";\nexport const v = {}1{};\nimport {{ b }} from \"./b\";\n",
                    "(".repeat(20_000),
                    ")".repeat(20_000)
                );
                let tree = parser::parse_source(source.as_bytes(), LangId::Typescript).unwrap();
                assert_eq!(
                    import_statement_lines(tree.root_node()),
                    HashSet::from([0, 2])
                );
            },
        );
    }
}
