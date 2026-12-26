//! TS/TSX/JS 系 impact 経路の名前衝突 false positive 抑制 helper。
//!
//! - `extract_ts_import_basenames`: ref file の `import ... from "..."` / `require(...)` の
//!   specifier 末尾 basename (extension drop) 集合を tree-sitter で抽出する
//! - `ref_file_directly_imports_source`: ref file の specifier basename と source file の
//!   basename を heuristic で照合し、直接 import かを判定する
//! - `is_ts_local_shadow_context`: ref の context 行を見て、対象 identifier がローカル
//!   binding (interface / type / const / let / var / function / class / destructured params)
//!   で shadow されているかを軽量 heuristic で判定する
//!
//! 完全な TS resolver (tsconfig paths / barrel re-export / export * 等) は別 Issue
//! (`2026-06-06-astro-sight-impact-import-graph-resolver.md`) に切り出し、ここでは fail-closed
//! な軽量 heuristic のみ実装する。parse/read 失敗時は `None` を返し、呼び出し側で
//! 「直接 import あり」「shadow なし」相当として high impact を維持する (false negative 回避)。

use std::collections::HashSet;

use lru::LruCache;
use tree_sitter::Point;

use crate::engine::{imports, parser};
use crate::language::{LangId, normalize_identifier};

/// ref file から抽出した「直接 import している specifier 末尾 basename 集合」と言語情報。
/// 1 ファイル分の事実を per-worker LRU cache に保持する。
///
/// TS family は `import_basenames`、Rust は `rust_evidence` を使う。
/// 言語ごとに片側のフィールドだけ埋まる (もう一方は空)。
#[derive(Debug, Clone)]
pub(super) struct RefFileFacts {
    pub(super) lang_id: LangId,
    pub(super) import_basenames: HashSet<String>,
    /// Rust: bare identifier 参照が「別モジュールの同名関数への参照」と言える証拠
    /// (import / qualified path / glob)。
    pub(super) rust_evidence: RustRefEvidence,
}

/// Rust の参照ファイルの名前の証拠 (Issue #648)。
///
/// `#[cfg(test)]` のインラインのモジュール (テストのモジュール) が直接持つ `use super::*;` は、親の
/// モジュールの名前をそのモジュールへ持ち込むだけで、親や兄弟の名前解決に新しい名前を足さない。
/// ファイルにほかの証拠が無く、この glob だけが外の参照の証拠になるときは
/// [`RustEvidence::TestSuperGlobOnly`] を返す (ファイル末尾の `mod tests { use super::*; }`)。
/// 呼び出し側は、変更したのが関数で、関数を指しえないと構文で言える参照だけを低確信度にし、ほかは
/// 従来どおり証拠ありとして扱う (取り込み元のファイル・マクロ・derive が足す見えない import や、
/// 引数を呼び出しに変えるマクロは、参照ファイルの構文木からは除けない)。テストのモジュールの
/// ほかの import・経路・glob は、マクロの展開や再公開で外に届きうるので、従来どおりファイル全体の
/// 証拠にする。
#[derive(Debug, Clone, Default)]
pub(super) struct RustRefEvidence {
    /// use の名前・別名、`::` の直後の名前 (マクロの中・文字列・コメントも含む)。ファイル全体。
    names: HashSet<String>,
    /// テストのモジュールの `use super::*;` 以外の glob import があるか。名前解決できないので、
    /// どの名前の証拠にもする (fail-closed)。
    glob: bool,
    /// 外の参照の証拠から外した `use super::*;` を持つ。
    super_glob: bool,
    /// 最も外側のテストのモジュールの範囲 (最初の外側属性・外側 doc コメントから `mod_item` の
    /// 終わりまで。開始位置の順で重ならない)。中の参照には外した glob も使う。
    test_modules: Vec<(Point, Point)>,
}

/// bare な参照が別モジュールの同名シンボルを名指す証拠の強さ ([`RustRefEvidence::evidence`])。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum RustEvidence {
    /// 証拠が無い。
    #[default]
    None,
    /// テストのモジュールの `use super::*;` だけが、そのモジュールの外の参照の証拠になる。
    TestSuperGlobOnly,
    /// import・経路・glob の証拠がある。
    Present,
}

impl RustRefEvidence {
    /// `position` の参照に、`name` を名指しうる import・経路・glob があるか。
    pub(super) fn evidence(&self, name: &str, position: Point) -> RustEvidence {
        if self.glob || self.names.contains(name) {
            return RustEvidence::Present;
        }
        if !self.super_glob {
            return RustEvidence::None;
        }
        let index = self
            .test_modules
            .partition_point(|&(start, _)| start <= position);
        if index
            .checked_sub(1)
            .is_some_and(|i| position < self.test_modules[i].1)
        {
            RustEvidence::Present
        } else {
            RustEvidence::TestSuperGlobOnly
        }
    }
}

/// `source` を tree-sitter で parse して `import_statement` の source 文字列 (specifier) の
/// 末尾 basename (extension drop) 集合を返す。失敗時は空集合 (= fail-closed 側)。
///
/// 対応構文:
/// - `import X from "specifier";`
/// - `import { X } from "specifier";`
/// - `import "specifier";`
/// - `export { X } from "specifier";`
/// - `export * from "specifier";`
/// - `const X = require("specifier");` / `require("specifier")`
/// - `import("specifier")` / 置換を含まない template literal
pub(super) fn extract_ts_import_basenames(source: &[u8], lang_id: LangId) -> HashSet<String> {
    let mut out = HashSet::new();
    if !is_ts_family(lang_id) {
        return out;
    }
    let Ok(tree) = parser::parse_source(source, lang_id) else {
        return out;
    };
    walk_for_import_specifiers(tree.root_node(), source, &mut out);
    // 動的 import は共有クエリの静的 source 判定にそろえ、同じ解析木を使う。
    if let Ok(edges) = imports::extract_imports(tree.root_node(), source, lang_id) {
        for edge in edges {
            if let Some(basename) = specifier_basename(&edge.source) {
                out.insert(basename);
            }
        }
    }
    out
}

fn is_ts_family(lang_id: LangId) -> bool {
    matches!(
        lang_id,
        LangId::Typescript | LangId::Tsx | LangId::Javascript
    )
}

fn walk_named_nodes<'tree>(
    root: tree_sitter::Node<'tree>,
    mut visit: impl FnMut(tree_sitter::Node<'tree>),
) {
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        visit(node);
        let mut cursor = node.walk();
        let children: Vec<_> = node.named_children(&mut cursor).collect();
        pending.extend(children.into_iter().rev());
    }
}

fn walk_for_import_specifiers(
    root: tree_sitter::Node<'_>,
    source: &[u8],
    out: &mut HashSet<String>,
) {
    walk_named_nodes(root, |node| collect_import_specifier(node, source, out));
}

fn collect_import_specifier(node: tree_sitter::Node<'_>, source: &[u8], out: &mut HashSet<String>) {
    let kind = node.kind();
    match kind {
        "import_statement" | "export_statement" => {
            // tree-sitter-typescript / -javascript では import/export の source は
            // string_literal で表現される。子から探す (field 名は grammar により異なる)。
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if matches!(child.kind(), "string" | "string_literal")
                    && let Some(text) = string_node_inner_text(child, source)
                    && let Some(bn) = specifier_basename(&text)
                {
                    out.insert(bn);
                }
            }
        }
        "call_expression" => {
            // `require("specifier")` (CommonJS)
            let mut cursor = node.walk();
            let children: Vec<_> = node.named_children(&mut cursor).collect();
            if let Some(first) = children.first()
                && first.kind() == "identifier"
                && first.utf8_text(source).map(str::trim) == Ok("require")
            {
                for c in &children[1..] {
                    if c.kind() == "arguments" {
                        let mut ac = c.walk();
                        for arg in c.named_children(&mut ac) {
                            if (arg.kind() == "string" || arg.kind() == "string_literal")
                                && let Some(text) = string_node_inner_text(arg, source)
                                && let Some(bn) = specifier_basename(&text)
                            {
                                out.insert(bn);
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// tree-sitter の string ノードから quote を除いた中身を取得する。
fn string_node_inner_text(node: tree_sitter::Node<'_>, source: &[u8]) -> Option<String> {
    let text = node.utf8_text(source).ok()?.trim();
    let bytes = text.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' || first == b'\'' || first == b'`') && first == last {
            return Some(text[1..text.len() - 1].to_string());
        }
    }
    // string_fragment の場合は子ノードの text を取り直す必要があるが、
    // tree-sitter は string 全体を返すので上の trim_quote で大体カバーできる
    Some(text.to_string())
}

/// specifier (`@/lib/db/schema` / `./db/schema` / `lib/db/schema.ts` 等) から末尾 basename
/// (extension drop、ディレクトリの最後のセグメント) を返す。`index` / `mod` は親ディレクトリ名
/// に置換する (barrel index は親の名前で参照されることが多い)。
pub(super) fn specifier_basename(specifier: &str) -> Option<String> {
    let trimmed = specifier.trim();
    if trimmed.is_empty() {
        return None;
    }
    // 末尾 / は除去
    let s = trimmed.trim_end_matches('/');
    let last = s.rsplit('/').next()?;
    let stem = match last.rsplit_once('.') {
        Some((before, "ts" | "mts" | "cts")) => before.strip_suffix(".d").unwrap_or(before),
        Some((before, "tsx" | "js" | "jsx" | "mjs" | "cjs")) => before,
        _ => last,
    };
    if stem.is_empty() {
        return None;
    }
    // `index` / `mod` は親ディレクトリ名にフォールバック
    if matches!(stem, "index" | "mod") {
        let without_last = s.rsplit_once('/').map(|(p, _)| p)?;
        let parent_last = without_last.rsplit('/').next()?;
        return Some(parent_last.to_string());
    }
    Some(stem.to_string())
}

/// `source_path` の basename (ファイル名 stem、拡張子除去、`index`/`mod` は親ディレクトリ名)。
pub(super) fn path_basename(source_path: &str) -> Option<String> {
    let p = std::path::Path::new(source_path);
    let stem = p.file_stem().and_then(|s| s.to_str())?;
    // `import "./lib"` の宣言ファイルは `lib.d.ts`。
    let stem = match p.extension().and_then(|s| s.to_str()) {
        Some("ts" | "mts" | "cts") => stem.strip_suffix(".d").unwrap_or(stem),
        _ => stem,
    };
    if matches!(stem, "index" | "mod") {
        let parent = p.parent()?;
        let last = parent.file_name().and_then(|s| s.to_str())?;
        return Some(last.to_string());
    }
    Some(stem.to_string())
}

/// `ref_path` (TS/TSX/JS 想定) が `source_path` を直接 import しているかを basename 照合で判定する。
/// facts が cache 未取得なら ref_path を parse して basename 集合を構築し cache に格納する。
/// 判定不能 (read / parse 失敗、source_path から basename を取れない) なら true を返し
/// 「直接 import あり」と保守的に扱う = high impact 維持 (false negative 回避)。
pub(super) fn ref_file_directly_imports_source(
    dir: &str,
    ref_path: &str,
    source_path: &str,
    facts_cache: &mut LruCache<String, Option<RefFileFacts>>,
) -> bool {
    let Some(source_basename) = path_basename(source_path) else {
        return true;
    };
    // cache lookup or build
    let facts_opt = match facts_cache.get(ref_path) {
        Some(v) => v.clone(),
        None => {
            let built = build_ref_file_facts(dir, ref_path);
            facts_cache.put(ref_path.to_string(), built.clone());
            built
        }
    };
    let Some(facts) = facts_opt else {
        return true; // parse/read 失敗時は fail-closed
    };
    if !is_ts_family(facts.lang_id) {
        return true;
    }
    facts.import_basenames.contains(&source_basename)
}

/// Rust の ref file を parse し、bare identifier 参照が「別モジュールの同名シンボルへの参照」と
/// 言える証拠 (use 経由の束縛名 / qualified path の末尾セグメント / glob import) を返す。
///
/// over-collection 側 (= 名前を多めに拾い high 維持) に倒す:
/// - `scoped_identifier` / `scoped_type_identifier` の `name` field (qualified path / use 経由の末尾名)
/// - `use_list` 直下の `identifier` / `type_identifier` (`use a::{json, html}` の各要素)
/// - `use_as_clause` の alias (`use a::json as j` → `j`)
/// - 単独の名前の `use` (Rust 2015 の `use run;`)
///
/// parse 失敗時は `None` を返す。空 facts を返すと「証拠なし → low」に倒れて本物の参照を
/// 取りこぼすため、判定不能は呼び出し側で high 維持できるよう `None` にする (fail-closed)。
pub(super) fn extract_rust_ref_facts(source: &[u8]) -> Option<RustRefEvidence> {
    // parse 失敗 (判定不能) は `None` を返し、呼び出し側で high 維持する (fail-closed)。
    // 空 facts を返すと「証拠なし → low」に倒れ、本物の参照を取りこぼす false negative になる。
    let tree = parser::parse_source(source, LangId::Rust).ok()?;
    Some(rust_ref_facts_of_tree(tree.root_node(), source))
}

/// [`extract_rust_ref_facts`] の、構文解析を済ませた木から集める部分 (標準のマクロの写しの
/// 証拠も、写しの構文木でこれを使う)。
pub(super) fn rust_ref_facts_of_tree(
    root: tree_sitter::Node<'_>,
    source: &[u8],
) -> RustRefEvidence {
    let mut evidence = RustRefEvidence::default();
    // 1) qualified path (`render::json`) の末尾セグメントを raw byte 走査で拾う。tree-sitter は
    //    マクロ引数を `token_tree` (生トークン) にするため `println!("{}", render::json(x))` 内の
    //    `::json` は AST では辿りにくい。`::` 直後の identifier を集めることでマクロ内も含め
    //    全ての qualified path 末尾名を拾う (comment/string 内も拾うが、over-collection は
    //    high 維持側で fail-closed)。
    collect_qualified_path_names(source, &mut evidence.names);
    // 2) use list (`use a::{json, html}`) の要素・alias と glob (`use a::*`) は AST で拾う。
    walk_for_rust_evidence(root, source, &mut evidence);
    evidence
}

/// raw source を走査し、`::` 直後 (空白を挟む可能性も考慮) の ASCII identifier を `names` に集める。
/// `render::json` → `json`、`crate::render::json` → `render` / `json`。`::*` (glob) や `::{` (list) は
/// identifier が続かないため対象外 (それぞれ AST 側で処理)。
fn collect_qualified_path_names(source: &[u8], names: &mut HashSet<String>) {
    let n = source.len();
    let mut i = 0;
    while i + 1 < n {
        if source[i] == b':' && source[i + 1] == b':' {
            let mut j = i + 2;
            while j < n && (source[j] == b' ' || source[j] == b'\t') {
                j += 1;
            }
            // raw identifier (`a::r#gen`) の `r#` は名前の一部ではない。
            if source[j..].starts_with(b"r#") {
                j += 2;
            }
            let start = j;
            while j < n && (source[j].is_ascii_alphanumeric() || source[j] == b'_') {
                j += 1;
            }
            if j > start
                && let Ok(s) = std::str::from_utf8(&source[start..j])
            {
                names.insert(s.to_string());
            }
            i = (i + 2).max(j);
        } else {
            i += 1;
        }
    }
}

/// 走査中のノードが、テストのモジュールのどこにあるか。
#[derive(Clone, Copy, PartialEq, Eq)]
enum TestScope {
    Outside,
    /// テストのモジュールの `mod_item`
    Module,
    /// その本体の `declaration_list`
    Body,
    /// それより内側
    Inside,
}

/// 名前の証拠を集め、最も外側のテストのモジュールの範囲と、その本体の直下の `use super::*;` を
/// 記録する。
///
/// テストのモジュールは、本体を持つ `mod_item` で、外側属性が [`is_test_module_attributes`] を
/// 満たすもの (解析エラーのある木では求めない)。範囲は、付いている最初の外側属性・外側 doc
/// コメントから始める。兄弟の属性は、子を順に積むときに持ち回る (`prev_named_sibling` で兄弟を
/// 辿らない)。本体の直下の、可視性が無く lint・文書・`cfg` 以外の属性も付かない `use super::*;` は
/// glob として数えずに `super_glob` を立てる。
fn walk_for_rust_evidence(
    root: tree_sitter::Node<'_>,
    source: &[u8],
    evidence: &mut RustRefEvidence,
) {
    let detect = !root.has_error();
    // (ノード, テストのモジュールの中の位置)
    let mut pending = vec![(root, TestScope::Outside)];
    while let Some((node, scope)) = pending.pop() {
        collect_rust_evidence(node, source, evidence);
        // 子を文書の順に見て直前の属性を持ち回り、積んだ分を最後に逆順にする (先頭の子から取り出す)。
        let first = pending.len();
        // 外側属性・外側 doc コメントの並びの最初の要素と、並びの中の属性。
        let mut attached: Option<tree_sitter::Node<'_>> = None;
        let mut attributes = Vec::new();
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            let mut child_scope = match scope {
                TestScope::Outside => TestScope::Outside,
                TestScope::Module if child.kind() == "declaration_list" => TestScope::Body,
                _ => TestScope::Inside,
            };
            match child.kind() {
                "attribute_item" => {
                    attached.get_or_insert(child);
                    attributes.push(child);
                }
                // 通常のコメントと内側の doc コメントは並びを切らない。
                "line_comment" | "block_comment" => {
                    if child.child_by_field_name("outer").is_some() {
                        attached.get_or_insert(child);
                    }
                }
                kind => {
                    let plain_super_glob = scope == TestScope::Body
                        && is_plain_super_glob(child, source)
                        && attributes
                            .iter()
                            .all(|attribute| is_inert_attribute(*attribute, source));
                    let test_module = detect
                        && scope == TestScope::Outside
                        && kind == "mod_item"
                        && child.child_by_field_name("body").is_some()
                        && is_test_module_attributes(&attributes, source);
                    let start = attached.unwrap_or(child);
                    attached = None;
                    attributes.clear();
                    if plain_super_glob {
                        // 親の名前を持ち込むだけの glob は、テストのモジュールの中の参照にだけ数える。
                        evidence.super_glob = true;
                        continue;
                    }
                    if test_module {
                        evidence
                            .test_modules
                            .push((start.start_position(), child.end_position()));
                        child_scope = TestScope::Module;
                    }
                }
            }
            pending.push((child, child_scope));
        }
        pending[first..].reverse();
    }
    // 入れ子のモジュールの中のテストのモジュールは後から見つかるので、位置の順に並べ直す。
    evidence
        .test_modules
        .sort_unstable_by_key(|&(start, _)| start);
}

/// 可視性の無い `use super::*;` か (親のモジュールの名前を持ち込むだけの glob)。
fn is_plain_super_glob(node: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    node.kind() == "use_declaration"
        && node
            .named_child(0)
            .is_some_and(|child| child.kind() != "visibility_modifier")
        && node
            .child_by_field_name("argument")
            .is_some_and(|argument| {
                argument.kind() == "use_wildcard"
                    && argument.utf8_text(source).is_ok_and(|text| {
                        text.chars()
                            .filter(|c| !c.is_whitespace())
                            .eq("super::*".chars())
                    })
            })
}

/// 名前解決を変えない組み込みの属性 (`cfg`・lint・文書) か。
fn is_inert_attribute(item: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    item.named_child(0)
        .filter(|n| n.kind() == "attribute")
        .and_then(|attribute| attribute_name(attribute, source))
        .is_some_and(|name| {
            matches!(
                name,
                "cfg" | "allow" | "warn" | "deny" | "forbid" | "expect" | "doc"
            )
        })
}

/// `mod_item` の外側属性が、テストのビルドでだけ存在するモジュールを表し、名前解決を変えない
/// ものだけか。`#[cfg(test)]` ([`is_cfg_test`]) を 1 つ以上含み、ほかは組み込みの lint・文書・
/// `path`・`cfg`・`rustfmt::skip` の属性だけを許す。属性マクロ (モジュールを書き換えうる)、
/// `cfg_attr` (それを有効にしうる)、`#[macro_use]` があれば、テストのモジュールとして扱わない
/// (従来どおりファイル全体の証拠にする)。
fn is_test_module_attributes(attributes: &[tree_sitter::Node<'_>], source: &[u8]) -> bool {
    let mut cfg_test = false;
    for item in attributes {
        let Some(attribute) = item.named_child(0).filter(|n| n.kind() == "attribute") else {
            return false;
        };
        match attribute_name(attribute, source) {
            Some("cfg") if is_cfg_test(attribute, source) => cfg_test = true,
            Some(
                "cfg" | "allow" | "warn" | "deny" | "forbid" | "expect" | "doc" | "path"
                | "rustfmt::skip",
            ) => {}
            _ => return false,
        }
    }
    cfg_test
}

/// 属性のパス (`cfg`・`rustfmt::skip`)。
fn attribute_name<'s>(attribute: tree_sitter::Node<'_>, source: &'s [u8]) -> Option<&'s str> {
    let path = attribute.named_child(0)?;
    if !matches!(path.kind(), "identifier" | "scoped_identifier") {
        return None;
    }
    path.utf8_text(source).ok()
}

/// 属性が `cfg(test)` か。引数のトークンは、コメントを除いて `(`・識別子 `test`・(末尾のカンマ 1 つ)・
/// `)` だけとし、字面ではなく構文木の全トークン (名前の無い区切りを含む) で確かめる
/// (`cfg(te st)` は 2 つの識別子、`cfg(test,,)` はカンマが 2 つ)。
fn is_cfg_test(attribute: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    let Some(arguments) = attribute.child_by_field_name("arguments") else {
        return false;
    };
    if arguments.kind() != "token_tree" || attribute.child_by_field_name("value").is_some() {
        return false;
    }
    let mut cursor = arguments.walk();
    let tokens: Vec<_> = arguments
        .children(&mut cursor)
        .filter(|token| !matches!(token.kind(), "line_comment" | "block_comment"))
        .map(|token| (token.kind(), token.utf8_text(source).unwrap_or("")))
        .collect();
    matches!(
        tokens.as_slice(),
        [("(", _), ("identifier", "test"), (")", _)]
            | [("(", _), ("identifier", "test"), (",", _), (")", _)]
    )
}

fn collect_rust_evidence(
    node: tree_sitter::Node<'_>,
    source: &[u8],
    evidence: &mut RustRefEvidence,
) {
    let names = &mut evidence.names;
    match node.kind() {
        // 単独の名前の import (Rust 2015 の `use run;` は crate root の `run` を取り込む)。
        "use_declaration" => {
            if let Some(argument) = node.child_by_field_name("argument")
                && argument.kind() == "identifier"
                && let Ok(text) = argument.utf8_text(source)
            {
                names.insert(normalize_identifier(LangId::Rust, text).into_owned());
            }
        }
        // qualified path (`render::json`) / use 経由 (`crate::render::json`) の末尾セグメント名。
        // raw identifier (`a::r#gen`) は `r#` を外した名前で記録する (`normalize_identifier`)。
        "scoped_identifier" | "scoped_type_identifier" => {
            if let Some(name_node) = node.child_by_field_name("name")
                && let Ok(text) = name_node.utf8_text(source)
            {
                names.insert(normalize_identifier(LangId::Rust, text).into_owned());
            }
        }
        // `use a::{json, html}` の list 要素 (識別子 / alias)。
        "use_list" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                match child.kind() {
                    "identifier" | "type_identifier" => {
                        if let Ok(text) = child.utf8_text(source) {
                            names.insert(normalize_identifier(LangId::Rust, text).into_owned());
                        }
                    }
                    "use_as_clause" => {
                        if let Some(alias) = child.child_by_field_name("alias")
                            && let Ok(text) = alias.utf8_text(source)
                        {
                            names.insert(normalize_identifier(LangId::Rust, text).into_owned());
                        }
                    }
                    _ => {}
                }
            }
        }
        // `use a::json as j;` (top-level alias) → 束縛名 `j`。
        "use_as_clause" => {
            if let Some(alias) = node.child_by_field_name("alias")
                && let Ok(text) = alias.utf8_text(source)
            {
                names.insert(normalize_identifier(LangId::Rust, text).into_owned());
            }
        }
        // glob import (`use crate::render::*;`) は名前解決不能 → 証拠ありとして high 側に倒す。
        "use_wildcard" => evidence.glob = true,
        _ => {}
    }
}

fn build_ref_file_facts(dir: &str, ref_path: &str) -> Option<RefFileFacts> {
    let full = std::path::Path::new(dir).join(ref_path);
    let utf8 = camino::Utf8Path::from_path(&full)?;
    let lang_id = LangId::from_path(utf8).ok()?;
    let is_ts = is_ts_family(lang_id);
    let is_rust = lang_id == LangId::Rust;
    if !is_ts && !is_rust {
        return None;
    }
    let source = parser::read_file(utf8).ok()?;
    let import_basenames = if is_ts {
        extract_ts_import_basenames(&source, lang_id)
    } else {
        HashSet::new()
    };
    let rust_evidence = if is_rust {
        // parse 失敗 → `None` を返して high 維持 (fail-closed)。
        extract_rust_ref_facts(&source)?
    } else {
        RustRefEvidence::default()
    };
    Some(RefFileFacts {
        lang_id,
        import_basenames,
        rust_evidence,
    })
}

/// ref の context 行から、対象 identifier がローカル binding (`interface` / `type` /
/// `const` / `let` / `var` / `function` / `class` / destructured params) で shadow されて
/// いるかを軽量 heuristic で判定する。TS/TSX/JS のみ。
///
/// **fail-closed**: 判定不能 (context が空、パターン不一致) なら false を返し、shadow なしと
/// 扱う = high impact 維持 (false negative 回避)。
pub(super) fn is_ts_local_shadow_context(context: &str, symbol_name: &str) -> bool {
    let ctx = context.trim();
    if ctx.is_empty() || symbol_name.is_empty() {
        return false;
    }
    // 単純なパターンマッチで網羅:
    // - `interface X`、`interface X<`、`interface X {`
    // - `type X =`、`type X<...> =`
    // - `const X` / `let X` / `var X` (右辺は問わない)
    // - `function X` / `function* X` / `async function X`
    // - `class X` / `class X<`、`class X extends`
    // - destructured params 等の `({ X })` / `{ X }: ` / `{ X, ... }`
    let patterns = [
        format!("interface {symbol_name}"),
        format!("type {symbol_name}"),
        format!("const {symbol_name}"),
        format!("let {symbol_name}"),
        format!("var {symbol_name}"),
        format!("function {symbol_name}"),
        format!("function* {symbol_name}"),
        format!("class {symbol_name}"),
    ];
    for p in &patterns {
        if let Some(pos) = ctx.find(p) {
            // パターンの後ろが identifier 継続文字でないこと (prefix match を避ける)
            let after_pos = pos + p.len();
            if let Some(next_char) = ctx[after_pos..].chars().next()
                && (next_char.is_alphanumeric() || next_char == '_' || next_char == '$')
            {
                continue;
            }
            return true;
        }
    }
    // 関数引数や分割代入の束縛も確認する。
    has_destructured_binding(ctx, symbol_name)
}

fn has_destructured_binding(ctx: &str, name: &str) -> bool {
    // `{ name }` / `{ name,` / `{ name:` / `{ ..., name }` 等
    // brace を含み、name の前は `{` または `,` または space (区切り)、後は `,` / `}` / `:` / ` ` / `=`
    let mut i = 0;
    let bytes = ctx.as_bytes();
    while i < bytes.len() {
        if bytes[i] != b'{' {
            i += 1;
            continue;
        }
        // brace 内をスキャン
        let start = i + 1;
        let mut end = start;
        let mut depth = 1;
        while end < bytes.len() && depth > 0 {
            match bytes[end] {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                break;
            }
            end += 1;
        }
        if end > bytes.len() {
            break;
        }
        let inner = &ctx[start..end.min(ctx.len())];
        if identifier_appears_in_destructure(inner, name) {
            return true;
        }
        i = end + 1;
    }
    false
}

fn identifier_appears_in_destructure(inner: &str, name: &str) -> bool {
    // inner を `,` で分割し、各要素を trim、`X` / `X = ...` / `X: ...` / `...X` の形で name と一致するか
    for raw in inner.split(',') {
        let part = raw.trim().trim_start_matches("...").trim();
        if part.is_empty() {
            continue;
        }
        // `name` or `name = default` or `name: alias` or `alias: name`
        let head = part.split(['=', ':', ' ']).next().unwrap_or("").trim();
        if head == name {
            return true;
        }
        // `alias: name` (rename) の name 部分
        if let Some((_, after_colon)) = part.split_once(':') {
            let tail = after_colon.split(['=', ' ']).next().unwrap_or("").trim();
            if tail == name {
                return true;
            }
        }
    }
    false
}

/// TS/TSX/JS 同士の cross-file ref で、ref file が source module を直接 import せず、
/// TS/TSX/JS 同士なら `true` を返す。`local_shadow_hint` は present (=より高確信度) の
/// 補助シグナルとして渡すが、現在のロジックでは "import なし" を主要条件として採用する
/// (Issue 2026-06-05-multi-attachment-conversations-fp の本質: 名前ベース cross-file refs を
/// 重い blocking 信号にしない)。barrel re-export / tsconfig paths 等の経路は別 Issue
/// (`2026-06-06-astro-sight-impact-import-graph-resolver.md`) で本格 resolver を実装する。
pub(super) fn should_route_ts_importless_ref_low(
    ref_lang_is_ts_family: bool,
    source_lang_is_ts_family: bool,
    has_direct_source_import: bool,
    _local_shadow_hint: bool,
) -> bool {
    if !ref_lang_is_ts_family || !source_lang_is_ts_family {
        return false; // TS family 以外は従来通り
    }
    // 直接 import なしなら low routing。barrel re-export 経路は別 Issue で対応する。
    !has_direct_source_import
}

/// `LangId` が TS family (TypeScript / TSX / JavaScript) かを返す。pub(super) で公開して
/// collector からも利用する。
pub(super) fn lang_is_ts_family(lang_id: LangId) -> bool {
    is_ts_family(lang_id)
}

/// Rust の ref file (= `ref_path`) の `position` の参照が、`symbol_name` を import / qualified
/// path / glob で参照する証拠を持つかを返す ([`RustRefEvidence::evidence`])。`None` = 判定不能
/// (parse / read 失敗) で、呼び出し側は high 維持 (fail-closed)。
pub(super) fn rust_ref_file_symbol_evidence(
    dir: &str,
    ref_path: &str,
    symbol_name: &str,
    position: Point,
    facts_cache: &mut LruCache<String, Option<RefFileFacts>>,
) -> Option<RustEvidence> {
    // 参照ごとに事実を複製しない (キャッシュから借りて問い合わせる)。
    if !facts_cache.contains(ref_path) {
        let built = build_ref_file_facts(dir, ref_path);
        facts_cache.put(ref_path.to_string(), built);
    }
    let facts = facts_cache.get(ref_path)?.as_ref()?;
    if facts.lang_id != LangId::Rust {
        return None;
    }
    Some(facts.rust_evidence.evidence(symbol_name, position))
}

/// Rust cross-file ref の routing 判定。優先順は macro > shadow > evidence。
/// - macro のある行 (`call_render!(json, ..)`) → `false` (high)。macro 展開で `module::json` の
///   ように path が補われ得るため fail-closed で high 維持 (codex 指摘の false negative 回避)。
///   shadow より優先するのは、同一行に `let json` と macro 引数が混在しても macro 引数側の
///   本物の参照を取りこぼさないため (副作用として `let json = vec![..]` のような binding 行は
///   high 維持されるが、FN より安全側の FP)。context は trim 済みで column と位置が揃わないため
///   column 精度ではなく行単位で判定する。
/// - local shadow (`let json` 等) → `true` (low)。明確なローカル束縛 (B2: import 済みでも shadow)。
/// - 証拠あり (import / qualified path / glob) → `false` (high)。
/// - いずれも該当なし (証拠なし bare identifier) → `true` (low)。B1: 別モジュールの同名シンボルへの
///   参照ではない。
///
/// fail-closed: `has_symbol_evidence` が `None` (判定不能) の場合は呼び出し側で high 維持する
/// (この関数は呼ばない)。
pub(super) fn should_route_rust_ref_low(
    has_symbol_evidence: bool,
    local_shadow_hint: bool,
    ref_in_macro: bool,
) -> bool {
    if ref_in_macro {
        return false;
    }
    if local_shadow_hint {
        return true;
    }
    if has_symbol_evidence {
        return false;
    }
    true
}

/// context 行に Rust の macro 呼び出し (`ident!(` / `ident![` / `ident!{`) が含まれるかを
/// 軽量 heuristic で判定する。`!=` (比較) や `!(cond)` (否定) と区別するため、`!` の直前が
/// identifier 継続文字、直後が `(` / `[` / `{` であることを要求する。
///
/// 限界: macro 引数が複数行にまたがり ref が `!` と別行にある場合は検出できない (その行には
/// `!` がない)。単一行の `call_render!(json, ..)` 形を主対象とする fail-closed な heuristic。
pub(super) fn context_line_has_macro_invocation(context: &str) -> bool {
    let bytes = context.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] != b'!' {
            continue;
        }
        let prev_ok = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        let next_ok = i + 1 < bytes.len() && matches!(bytes[i + 1], b'(' | b'[' | b'{');
        if prev_ok && next_ok {
            return true;
        }
    }
    false
}

/// Rust の context 行で identifier がローカル束縛 (`let json` / `let mut json` / `for json in`)
/// で shadow されているかを軽量 heuristic で判定する。
///
/// **fail-closed**: 判定不能 / パターン不一致なら `false` (shadow なし = high 維持)。fn 引数や
/// struct literal field (`Foo { json: x }`) のような曖昧ケースは誤って shadow と見なすと
/// false negative になるため対象外とし、明確な `let` / `for` 束縛のみ拾う。
pub(super) fn is_rust_local_shadow_context(context: &str, symbol_name: &str) -> bool {
    let ctx = context.trim();
    if ctx.is_empty() || symbol_name.is_empty() {
        return false;
    }
    // `let json` / `let mut json` / `let ref json` / `let ref mut json` / `for json in`
    let patterns = [
        format!("let {symbol_name}"),
        format!("let mut {symbol_name}"),
        format!("let ref {symbol_name}"),
        format!("let ref mut {symbol_name}"),
        format!("for {symbol_name}"),
    ];
    for p in &patterns {
        if let Some(pos) = ctx.find(p) {
            let after = pos + p.len();
            // パターン直後が identifier 継続文字なら prefix 誤判定 (`let json_value`) なので除外。
            if let Some(next_char) = ctx[after..].chars().next()
                && (next_char.is_alphanumeric() || next_char == '_')
            {
                continue;
            }
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specifier_basename_strips_extension() {
        assert_eq!(specifier_basename("@/lib/db/schema"), Some("schema".into()));
        assert_eq!(specifier_basename("./db/schema.ts"), Some("schema".into()));
        assert_eq!(specifier_basename("../schema.tsx"), Some("schema".into()));
        assert_eq!(specifier_basename("@/lib/db/index"), Some("db".into()));
        assert_eq!(specifier_basename("react"), Some("react".into()));
    }

    #[test]
    fn path_basename_handles_index() {
        assert_eq!(path_basename("lib/db/index.d.ts"), Some("db".into()));
        assert_eq!(
            path_basename("src/api.d.mts"),
            specifier_basename("./api.mjs")
        );
        assert_eq!(
            path_basename("src/api.d.cts"),
            specifier_basename("./api.d.cts")
        );
        assert_eq!(path_basename("src/api.d.js"), Some("api.d".into()));
        assert_eq!(path_basename("lib/db/schema.ts"), Some("schema".into()));
        assert_eq!(path_basename("lib/db/index.ts"), Some("db".into()));
        assert_eq!(path_basename("schema.tsx"), Some("schema".into()));
    }

    #[test]
    fn is_ts_local_shadow_context_detects_common_patterns() {
        assert!(is_ts_local_shadow_context(
            "interface Conversation {",
            "Conversation"
        ));
        assert!(is_ts_local_shadow_context("type X = string", "X"));
        assert!(is_ts_local_shadow_context(
            "const conversations = [];",
            "conversations"
        ));
        assert!(is_ts_local_shadow_context("let foo = 1;", "foo"));
        assert!(is_ts_local_shadow_context("function bar() {", "bar"));
        assert!(is_ts_local_shadow_context(
            "class Baz extends Parent {",
            "Baz"
        ));
    }

    #[test]
    fn is_ts_local_shadow_context_detects_destructured_params() {
        assert!(is_ts_local_shadow_context(
            "function ConversationList({ conversations }: Props) {",
            "conversations"
        ));
        assert!(is_ts_local_shadow_context(
            "const { conversations, onSelect } = props;",
            "conversations"
        ));
        assert!(is_ts_local_shadow_context(
            "({ conversations = [] }: ConversationListProps) => {",
            "conversations"
        ));
    }

    #[test]
    fn is_ts_local_shadow_context_avoids_prefix_match() {
        assert!(!is_ts_local_shadow_context(
            "const conversationsList = [];",
            "conversations"
        ));
        assert!(!is_ts_local_shadow_context(
            "interface Conversations {",
            "Conversation"
        ));
    }

    #[test]
    fn extract_ts_import_basenames_picks_up_imports() {
        let src = br#"
import { conversations } from "@/lib/db/schema";
import * as utils from "./util/helpers.ts";
const ssr = require("./server/render");
export { foo } from "./bar/baz";
"#;
        let bases = extract_ts_import_basenames(src, LangId::Typescript);
        assert!(bases.contains("schema"));
        assert!(bases.contains("helpers"));
        assert!(bases.contains("render"));
        assert!(bases.contains("baz"));
    }

    #[test]
    fn extract_ts_import_basenames_dynamic_imports_follow_shared_contract() {
        let source = br#"
const a = import('./entry.js');
const b = import(`./static_template`);
const c = import('./with_options', { with: { type: 'json' } });
const d = import(`./dynamic/${suffix}`);
const e = import(path, './later_argument');
const f = loader.import('./ordinary_method');
const g = import(/* webpackChunkName: "entry" */ './magic_comment');
const h = import.meta.url;
const i = import('./layout/index');
const j = import(/* a */ /* b */ './multiple_comments', opts);
const k = import(expr /* c */, './comment_decoy');
const l = import(/* c */ expr, './leading_decoy');
const m = import(/* a */ expr /* b */, './surrounding_decoy');
"#;
        for lang in [LangId::Javascript, LangId::Typescript, LangId::Tsx] {
            let expected: HashSet<String> = [
                "entry",
                "static_template",
                "with_options",
                "magic_comment",
                "layout",
                "multiple_comments",
            ]
            .into_iter()
            .map(str::to_string)
            .collect();
            assert_eq!(
                extract_ts_import_basenames(source, lang),
                expected,
                "{lang:?}"
            );
            let tree = parser::parse_source(source, lang).unwrap();
            let shared: HashSet<String> = imports::extract_imports(tree.root_node(), source, lang)
                .unwrap()
                .iter()
                .filter_map(|edge| specifier_basename(&edge.source))
                .collect();
            assert_eq!(shared, expected, "shared: {lang:?}");
        }
    }

    #[test]
    fn should_route_ts_importless_ref_low_routes_when_no_direct_import() {
        // 直接 import なしなら shadow hint 有無に関わらず low routing
        assert!(should_route_ts_importless_ref_low(true, true, false, true));
        assert!(should_route_ts_importless_ref_low(true, true, false, false));
        // 直接 import あり → high impact 維持
        assert!(!should_route_ts_importless_ref_low(true, true, true, true));
        assert!(!should_route_ts_importless_ref_low(true, true, true, false));
        // 非 TS family → 従来通り (false)
        assert!(!should_route_ts_importless_ref_low(
            false, true, false, true
        ));
        assert!(!should_route_ts_importless_ref_low(
            true, false, false, true
        ));
    }

    #[test]
    fn deep_typescript_expression_keeps_import_facts() {
        let source = format!(
            "import {{ handler }} from './handlers';\nconst value = {}require('./deep'){};\n",
            "(".repeat(12_000),
            ")".repeat(12_000)
        );
        let tree = parser::parse_source(source.as_bytes(), LangId::Typescript).unwrap();
        assert!(!tree.root_node().has_error());
        let mut names = HashSet::new();
        walk_for_import_specifiers(tree.root_node(), source.as_bytes(), &mut names);
        assert!(names.contains("handlers"));
        assert!(names.contains("deep"));
    }

    // ---- Rust 経路 (Issue 2026-06-13-ai-status-json-symbol-fp) ----

    #[test]
    fn extract_rust_ref_facts_collects_use_and_qualified_path_names() {
        let src = br#"
use crate::render::json;
use crate::render::{html, css};
use crate::other::value as v;
fn a() { let x = render::table(); }
"#;
        let evidence = extract_rust_ref_facts(src).expect("parse ok");
        let names = &evidence.names;
        assert!(names.contains("json"), "use 経由 json");
        assert!(names.contains("html"), "use list html");
        assert!(names.contains("css"), "use list css");
        assert!(names.contains("table"), "qualified path render::table");
        assert!(names.contains("v"), "alias v");
        assert!(!evidence.glob, "glob なし");
    }

    #[test]
    fn extract_rust_ref_facts_detects_glob_use() {
        let evidence = extract_rust_ref_facts(b"use crate::render::*;\n").expect("parse ok");
        assert!(evidence.glob, "glob import を検出");
    }

    #[test]
    fn deep_rust_expression_keeps_import_facts() {
        let source = format!(
            "use crate::module::helper;\nfn f() {{ let _ = {}render::table(){}; }}\n",
            "(".repeat(12_000),
            ")".repeat(12_000)
        );
        let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
        assert!(!tree.root_node().has_error());
        let mut evidence = RustRefEvidence::default();
        walk_for_rust_evidence(tree.root_node(), source.as_bytes(), &mut evidence);
        assert!(evidence.names.contains("helper"));
        assert!(evidence.names.contains("table"));
        assert!(!evidence.glob);
    }

    #[test]
    fn collect_qualified_path_names_handles_macro_embedded_paths() {
        // tree-sitter がマクロ引数を token_tree にする `println!` 内の `render::json` も拾う。
        let mut names = HashSet::new();
        collect_qualified_path_names(b"println!(\"{}\", render::json(x));", &mut names);
        // `::` の直後 (= json) を拾う。`render` は `::` の前なので対象外 (use list / 単独 import は
        // AST 側で別途拾う)。
        assert!(names.contains("json"));
        assert!(!names.contains("render"));
    }

    #[test]
    fn collect_qualified_path_names_ignores_glob_and_list() {
        let mut names = HashSet::new();
        collect_qualified_path_names(b"use a::*; use b::{c};", &mut names);
        // `::*` と `::{` の直後は identifier ではないので拾わない
        assert!(
            !names.contains("c"),
            "list 要素は textual では拾わない (AST 側で拾う)"
        );
        assert!(names.is_empty(), "glob/list の直後 identifier なし");
    }

    #[test]
    fn extract_rust_ref_facts_local_var_only_has_no_evidence() {
        // profiles.rs 相当: render::json への use / qualified path なし、bare `let json` のみ。
        let src = br#"
use std::fs;
pub fn discover() -> i32 {
    let json = fs::read_to_string("x").unwrap_or_default();
    let parsed: i32 = json.trim().parse().unwrap_or(0);
    parsed
}
"#;
        let evidence = extract_rust_ref_facts(src).expect("parse ok");
        let names = &evidence.names;
        assert!(
            !names.contains("json"),
            "json への import/qualified 証拠なし"
        );
        assert!(
            names.contains("fs"),
            "fs::read_to_string の fs は qualified"
        );
        assert!(names.contains("read_to_string"));
        assert!(!evidence.glob);
    }

    /// raw identifier (`a::r#gen` / `use a::{r#gen}` / `use a::r#gen as r#g`) は `r#` を外した
    /// 名前を証拠として記録する。旧実装は `r#gen` (AST) / `r` (テキストの走査) のまま記録し、
    /// `gen` の証拠なしとして呼び出し元を low_confidence に回していた。
    /// 対照: 修飾されていない `gen()` だけの行は従来どおり証拠にならない。
    #[test]
    fn extract_rust_ref_facts_strips_raw_identifier_prefix() {
        for src in [
            "pub fn run() -> u8 { a::r#gen() }\n",
            "use a::{r#gen};\npub fn run() -> u8 { r#gen() }\n",
            "macro_rules! m { () => { a::r#gen() }; }\n",
        ] {
            let names = extract_rust_ref_facts(src.as_bytes())
                .expect("parse ok")
                .names;
            assert!(names.contains("gen"), "{src}: {names:?}");
            assert!(
                !names.contains("r#gen") && !names.contains("r"),
                "{src}: {names:?}"
            );
        }
        let names = extract_rust_ref_facts(b"use a::r#gen as r#g;\n")
            .expect("parse ok")
            .names;
        assert!(names.contains("g"), "{names:?}");
        let names = extract_rust_ref_facts(b"pub fn run() -> u8 { gen() }\n")
            .expect("ok")
            .names;
        assert!(!names.contains("gen"), "{names:?}");
    }

    /// 文字列の中の `needle` の最初の位置 (行と、行頭からのバイト数)。
    fn point_of(source: &str, needle: &str) -> Point {
        let offset = source
            .find(needle)
            .unwrap_or_else(|| panic!("{needle} が無い"));
        let line_start = source[..offset].rfind('\n').map_or(0, |i| i + 1);
        Point::new(source[..offset].matches('\n').count(), offset - line_start)
    }

    /// `source` の `needle` の位置の参照に対する `name` の証拠。
    fn evidence_at(source: &str, name: &str, needle: &str) -> RustEvidence {
        extract_rust_ref_facts(source.as_bytes())
            .expect("parse ok")
            .evidence(name, point_of(source, needle))
    }

    /// テストのモジュール (`#[cfg(test)]` のインラインのモジュール) が直接持つ `use super::*;` は、
    /// そのモジュールの外の参照には `TestSuperGlobOnly` (呼び出し側が位置で判断する)、中の参照には
    /// 証拠ありとする (Issue #648)。属性との間のコメント、lint の属性、lint の属性の付いた
    /// `use super::*;`、多バイト文字、CRLF、同じ行の後続の項目も同じ。
    #[test]
    fn test_module_super_glob_applies_only_inside_the_module() {
        let src = "pub fn recent(runs: &[u32]) -> bool {\n    let _ = \"あ\"; runs.iter().any(|run| *run > 0)\n}\n\n#[cfg(test)]\n// 注釈\n#[allow(unused_imports)]\nmod tests {\n    #[allow(unused_imports)]\n    use super::*;\n\n    fn t() -> u32 {\n        run(1)\n    }\n} pub fn after() -> u32 { later(2) }\n";
        for source in [src.to_owned(), src.replace('\n', "\r\n")] {
            for name in ["run", "later"] {
                for outside in ["run|", "later(2)"] {
                    assert_eq!(
                        evidence_at(&source, name, outside),
                        RustEvidence::TestSuperGlobOnly,
                        "{name} {outside}: {source}"
                    );
                }
                assert_eq!(
                    evidence_at(&source, name, "run(1)"),
                    RustEvidence::Present,
                    "{name}: {source}"
                );
            }
        }
        // 対照: テストのモジュールが無ければ証拠なし。
        assert_eq!(
            evidence_at("fn f() -> u32 {\n    run(1)\n}\n", "run", "run(1)"),
            RustEvidence::None
        );
    }

    /// 対照: テストのモジュールのほかの import・経路・glob は、マクロの展開や再公開で外の名前解決に
    /// 効きうるので、従来どおりファイル全体の証拠にする (名前付き・リスト・別名の import、親でない
    /// glob、可視性や属性マクロの付いた `use super::*;`、`super::super::*`、マクロの引数の経路)。
    #[test]
    fn other_test_module_evidence_stays_file_wide() {
        for inner in [
            "use crate::ui::run;",
            "use crate::ui::{run};",
            "use crate::ui::other as run;",
            "use crate::ui::*;",
            "pub(super) use super::*;",
            "#[helpers::wrap]\n    use super::*;",
            "use super::super::*;",
            "fn t() {\n        install!(crate::ui::run);\n    }",
        ] {
            let src = format!(
                "fn outer() -> u32 {{\n    run(1)\n}}\n\n#[cfg(test)]\nmod tests {{\n    {inner}\n}}\n"
            );
            assert_eq!(
                evidence_at(&src, "run", "run(1)"),
                RustEvidence::Present,
                "{src}"
            );
        }
    }

    /// Rust 2015 の `use run;` (単独の名前の import) も、外の名前の証拠にする。
    #[test]
    fn single_name_use_is_evidence() {
        let src = "use run;\n\npub fn outside() -> u32 {\n    run(7)\n}\n\n#[cfg(test)]\nmod checks {\n    use super::*;\n}\n";
        assert_eq!(evidence_at(src, "run", "run(7)"), RustEvidence::Present);
        assert_eq!(
            evidence_at(src, "other", "run(7)"),
            RustEvidence::TestSuperGlobOnly
        );
    }

    /// `macro_rules!` の本体の参照も外の参照と同じ。テストのモジュールで展開しても、`use super::*;`
    /// が持ち込むのは親の名前だけで、明示の import はファイル全体の証拠に残る。
    #[test]
    fn macro_rules_bodies_use_the_same_evidence() {
        for (inner, expected) in [
            ("use super::*;", RustEvidence::TestSuperGlobOnly),
            ("use crate::ui::{run};", RustEvidence::Present),
        ] {
            let src = format!(
                "macro_rules! fire {{\n    () => {{ run(1) }};\n}}\n\n#[cfg(test)]\nmod checks {{\n    {inner}\n    fn exercise() {{ fire!(); }}\n}}\n"
            );
            assert_eq!(evidence_at(&src, "run", "run(1)"), expected, "{src}");
        }
    }

    /// 兄弟のテストのモジュールの `use super::*;` も外の参照には `TestSuperGlobOnly` で、テストの
    /// モジュールの中の参照には証拠ありとする。入れ子のモジュールの中・ブロックの中のテストの
    /// モジュールも同じ (親の名前を持ち込むだけなので、標準のマクロの写しで初めて見えたものも同じ)。
    #[test]
    fn sibling_and_nested_test_modules() {
        let src = "fn outer() -> u32 {\n    run(1)\n}\n#[cfg(test)]\nmod first {\n    fn a() -> u32 { run(2) }\n}\n#[cfg(test)]\nmod second {\n    use super::*;\n}\n";
        assert_eq!(
            extract_rust_ref_facts(src.as_bytes())
                .expect("parse ok")
                .test_modules
                .len(),
            2
        );
        assert_eq!(
            evidence_at(src, "run", "run(1)"),
            RustEvidence::TestSuperGlobOnly
        );
        assert_eq!(evidence_at(src, "run", "run(2)"), RustEvidence::Present);

        for (attribute, expected) in [
            ("#[cfg(test)]\n    ", RustEvidence::TestSuperGlobOnly),
            ("", RustEvidence::Present),
        ] {
            let src = format!(
                "mod a {{\n    fn f() -> u32 {{\n        run(1)\n    }}\n\n    {attribute}mod tests {{\n        use super::*;\n    }}\n}}\n"
            );
            assert_eq!(evidence_at(&src, "run", "run(1)"), expected, "{src}");
        }

        let src = "fn f() -> u32 {\n    {\n        #[cfg(test)]\n        mod t {\n            use super::*;\n        }\n        run(1)\n    }\n}\n";
        assert_eq!(
            evidence_at(src, "run", "run(1)"),
            RustEvidence::TestSuperGlobOnly
        );
    }

    /// `cfg(test)` は構文木の全トークンで確かめる。空白・コメント・末尾のカンマ 1 つは許し、
    /// `cfg(te st)`・`cfg(test,,)` は認めない。
    #[test]
    fn cfg_test_is_checked_on_tokens() {
        for (attribute, transparent) in [
            ("#[cfg ( test )]", true),
            ("#[cfg(test,)]", true),
            ("#[cfg(/* c */ test)]", true),
            ("#[cfg(te st)]", false),
            ("#[cfg(test,,)]", false),
            ("#[cfg[test]]", false),
            ("#[cfg(not(test))]", false),
        ] {
            let src = format!(
                "fn outer() -> u32 {{\n    run(1)\n}}\n{attribute}\nmod t {{\n    use super::*;\n}}\n"
            );
            let expected = if transparent {
                RustEvidence::TestSuperGlobOnly
            } else {
                RustEvidence::Present
            };
            assert_eq!(evidence_at(&src, "run", "run(1)"), expected, "{attribute}");
        }
    }

    /// 対照: テストのモジュールの外の glob・import・経路は、従来どおりファイル全体の証拠にする。
    #[test]
    fn outer_evidence_still_covers_the_whole_file() {
        for outer in [
            "use crate::ui::*;\n",
            "use crate::ui::run;\n",
            "mod helpers {\n    use super::*;\n}\n",
            "fn local() -> u32 {\n    use crate::ui::*;\n    0\n}\n",
            "fn path() -> u32 {\n    ui::run(0)\n}\n",
        ] {
            let src = format!(
                "fn outer() -> u32 {{\n    run(1)\n}}\n\n{outer}\n#[cfg(test)]\nmod tests {{\n    use super::*;\n    fn t() -> u32 {{\n        run(2)\n    }}\n}}\n"
            );
            for needle in ["run(1)", "run(2)"] {
                assert_eq!(
                    evidence_at(&src, "run", needle),
                    RustEvidence::Present,
                    "{needle}: {src}"
                );
            }
        }
    }

    /// 対照: テストのビルドだけにあると言えない・書き換えられうるモジュールの `use super::*;` は、
    /// 従来どおりファイル全体に使う (`cfg(test)` 以外の条件、`cfg_attr`、`#[macro_use]`、属性マクロ、
    /// 別の項目やマクロの呼び出しに付いた属性、文書の中の字面、解析エラーのある木)。
    #[test]
    fn unproven_test_modules_keep_file_wide_evidence() {
        for module in [
            "mod helpers {\n    use super::*;\n}\n",
            "#[cfg(all(test, unix))]\nmod tests {\n    use super::*;\n}\n",
            "#[cfg_attr(test, allow(unused))]\nmod tests {\n    use super::*;\n}\n",
            "#[cfg(test)]\n#[cfg_attr(test, macro_use)]\nmod tests {\n    use super::*;\n}\n",
            "#[cfg(test)]\n#[macro_use]\nmod tests {\n    use super::*;\n}\n",
            "#[cfg(test)]\n#[helpers::wrap]\nmod tests {\n    use super::*;\n}\n",
            "#[cfg(test)]\nconst A: u8 = 1;\nmod tests {\n    use super::*;\n}\n",
            "#[cfg(test)]\nmarker!();\nmod tests {\n    use super::*;\n}\n",
            "#[doc = \"#[cfg(test)]\"]\nmod tests {\n    use super::*;\n}\n",
            "#[cfg(test)]\nmod tests {\n    use super::*;\n}\nfn broken( {\n",
        ] {
            let src = format!("fn outer() -> u32 {{\n    run(1)\n}}\n\n{module}");
            assert_eq!(
                evidence_at(&src, "run", "run(1)"),
                RustEvidence::Present,
                "{module}"
            );
        }
    }

    #[test]
    fn extract_rust_ref_facts_returns_some_for_valid_source() {
        // 通常の有効ソースは Some を返す (parse 失敗時のみ None で high 維持する設計)。
        assert!(extract_rust_ref_facts(b"fn a() {}\n").is_some());
    }

    #[test]
    fn rust_evidence_missing_file_is_none_high() {
        // read 失敗 (存在しないファイル) → build_ref_file_facts が None → 判定不能で high 維持。
        let mut cache = LruCache::new(std::num::NonZeroUsize::new(4).unwrap());
        let r = rust_ref_file_symbol_evidence(
            ".",
            "definitely/missing_file.rs",
            "json",
            Point::default(),
            &mut cache,
        );
        assert_eq!(r, None, "read 失敗は None (呼び出し側で high 維持)");
    }

    #[test]
    fn should_route_rust_ref_low_b1_no_evidence() {
        // 証拠なし + macro でない → low (B1)
        assert!(should_route_rust_ref_low(false, false, false));
        // 証拠なし + shadow → low
        assert!(should_route_rust_ref_low(false, true, false));
        // macro 引数 (shadow でない) → high 維持 (fail-closed, codex 指摘)
        assert!(!should_route_rust_ref_low(false, false, true));
        // macro は shadow より優先: 同一行に `let json` と macro 引数が混在しても macro 側を
        // 取りこぼさないため high (codex 再指摘: 行単位 hint の混在ケース)
        assert!(!should_route_rust_ref_low(false, true, true));
    }

    #[test]
    fn should_route_rust_ref_low_b2_evidence_with_shadow() {
        // 証拠あり + local shadow → low (B2)
        assert!(should_route_rust_ref_low(true, true, false));
        // 証拠あり + shadow なし → high 維持
        assert!(!should_route_rust_ref_low(true, false, false));
    }

    #[test]
    fn context_line_has_macro_invocation_distinguishes_macro_from_negation() {
        assert!(context_line_has_macro_invocation("call_render!(json, 1)"));
        assert!(context_line_has_macro_invocation("let v = vec![1, 2];"));
        assert!(context_line_has_macro_invocation("json!{ \"a\": 1 }"));
        // 否定 / 比較は macro ではない
        assert!(!context_line_has_macro_invocation("if !cond { }"));
        assert!(!context_line_has_macro_invocation("if !(a && b) { }"));
        assert!(!context_line_has_macro_invocation("if a != b { }"));
        assert!(!context_line_has_macro_invocation("render::json(x)"));
    }

    #[test]
    fn is_rust_local_shadow_context_detects_let_and_for() {
        assert!(is_rust_local_shadow_context("let json = foo();", "json"));
        assert!(is_rust_local_shadow_context(
            "    let mut json = 0;",
            "json"
        ));
        assert!(is_rust_local_shadow_context("let ref json = x;", "json"));
        assert!(is_rust_local_shadow_context("for json in items {", "json"));
        // prefix 誤判定回避
        assert!(!is_rust_local_shadow_context("let json_value = 1;", "json"));
        // qualified call / use はローカル束縛ではない
        assert!(!is_rust_local_shadow_context("render::json(x)", "json"));
        assert!(!is_rust_local_shadow_context(
            "use crate::render::json;",
            "json"
        ));
    }
}
