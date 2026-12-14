//! 宣言と関数契約の比較で、文字列・型リテラル・コメントの原文を保持する。

use tree_sitter::Node;

/// AST の種別と原文を保持し、リテラル内の空白を整形差として消さない。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct SigTokens(pub(super) Vec<(String, String)>);

/// テンプレートは固定文字とエスケープだけを原文で扱い、型の補間式には降りる。
pub(super) fn js_literal_text(kind: &str) -> bool {
    matches!(
        kind,
        "string" | "regex" | "string_fragment" | "escape_sequence"
    )
}

pub(super) fn signature_tokens_in_range(
    node: Node<'_>,
    source: &[u8],
    start: usize,
    end: usize,
) -> Option<SigTokens> {
    collect_signature_tokens(node, source, start, end, TokenMode::Default)
}

pub(super) fn ts_type_signature_tokens(
    node: Node<'_>,
    source: &[u8],
    start: usize,
    end: usize,
) -> Option<SigTokens> {
    collect_signature_tokens(node, source, start, end, TokenMode::TypeScriptType)
}

/// 分割代入の署名では、既定値に含まれる関数・クラスの本体の改行（自動セミコロン挿入）も残す。
pub(super) fn destructured_pattern_text(node: Node<'_>, source: &[u8]) -> String {
    let tokens = collect_signature_tokens(
        node,
        source,
        node.start_byte(),
        node.end_byte(),
        TokenMode::DestructuredPattern,
    );
    let Some(SigTokens(tokens)) = tokens else {
        return node.utf8_text(source).unwrap_or_default().to_owned();
    };
    tokens
        .iter()
        .filter(|(kind, _)| kind != "comment")
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(PartialEq)]
enum TokenMode {
    Default,
    DestructuredPattern,
    TypeScriptType,
}

fn collect_signature_tokens(
    node: Node<'_>,
    source: &[u8],
    start: usize,
    end: usize,
    mode: TokenMode,
) -> Option<SigTokens> {
    if node.has_error() || start < node.start_byte() || end > node.end_byte() {
        return None;
    }
    source.get(start..end)?;
    let mut tokens = Vec::new();
    let mut covered = start;
    let mut stack = vec![(node, false)];
    while let Some((current, omit)) = stack.pop() {
        if current.end_byte() <= start || current.start_byte() >= end {
            continue;
        }
        if current.is_error() || current.is_missing() {
            return None;
        }
        if current.child_count() == 0
            || js_literal_text(current.kind())
            || matches!(current.kind(), "template_string" | "comment")
            || current.kind().starts_with("jsx_")
            || (mode == TokenMode::DestructuredPattern
                && matches!(current.kind(), "statement_block" | "class_body"))
        {
            if current.start_byte() < start || current.end_byte() > end {
                return None;
            }
            let gap = std::str::from_utf8(source.get(covered..current.start_byte())?).ok()?;
            if !gap.chars().all(char::is_whitespace) {
                return None;
            }
            covered = current.end_byte();
            if omit && current.utf8_text(source).ok()? == current.kind() {
                continue;
            }
            tokens.push((
                current.kind().to_string(),
                current.utf8_text(source).ok()?.to_string(),
            ));
        } else {
            let mut cursor = current.walk();
            let children = current.children(&mut cursor).collect::<Vec<_>>();
            for (index, child) in children.into_iter().enumerate().rev() {
                // 先頭の記号だけが省略可能。要素間の区切りは残す。
                let optional = mode == TokenMode::TypeScriptType
                    && index == 0
                    && matches!(
                        (current.kind(), child.kind()),
                        ("union_type", "|") | ("intersection_type", "&")
                    );
                stack.push((child, optional));
            }
        }
    }
    let gap = std::str::from_utf8(source.get(covered..end)?).ok()?;
    gap.chars()
        .all(char::is_whitespace)
        .then_some(SigTokens(tokens))
}

pub(super) fn node_signature_tokens(node: Node<'_>, source: &[u8]) -> Option<SigTokens> {
    signature_tokens_in_range(node, source, node.start_byte(), node.end_byte())
}

#[cfg(test)]
mod tests {
    use super::super::signature::is_const_value_only_change;
    use super::*;
    use crate::{engine::parser, language::LangId};

    #[test]
    fn unrecognized_non_whitespace_gaps_are_not_ignored() {
        let source = "const x = 1;";
        let tree = parser::parse_source(source.as_bytes(), LangId::Typescript).unwrap();
        let mismatched_source = "const-x = 1;";
        assert!(node_signature_tokens(tree.root_node(), mismatched_source.as_bytes()).is_none());
    }

    #[test]
    fn binding_header_tokens_preserve_literals_visibility_and_formatting() {
        for lang in [LangId::Typescript, LangId::Tsx] {
            let old = "export const f: Fn<'a b'> = x => x;";
            assert!(is_const_value_only_change(
                old,
                "export   const f : Fn<'a b'> = (x, extra = 1) => x;",
                "variable",
                lang
            ));
            for new in [
                "export const f: Fn<'a  b'> = (x, extra = 1) => x;",
                "const f: Fn<'a b'> = (x, extra = 1) => x;",
                "export let f: Fn<'a b'> = (x, extra = 1) => x;",
            ] {
                assert!(
                    !is_const_value_only_change(old, new, "variable", lang),
                    "{new}"
                );
            }
            assert!(!is_const_value_only_change(
                "export const f: Fn<`a b${string}`> = x => x;",
                "export const f: Fn<`a  b${string}`> = (x, extra = 1) => x;",
                "variable",
                lang
            ));
        }
        assert!(is_const_value_only_change(
            "pub const VALUE: &str = \"a b\";",
            "pub const VALUE: &str = \"a  b\";",
            "constant",
            LangId::Rust
        ));
        for lang in [LangId::Javascript, LangId::Typescript, LangId::Tsx] {
            assert!(is_const_value_only_change(
                "export const VALUE = 1;",
                "export const VALUE = 2;",
                "variable",
                lang
            ));
        }
    }

    #[test]
    fn literal_const_value_nodes_exist_and_match_all_js_grammars() {
        for lang in [LangId::Javascript, LangId::Typescript, LangId::Tsx] {
            let language = lang.ts_language();
            for kind in [
                "regex",
                "template_string",
                "string_fragment",
                "escape_sequence",
                "template_substitution",
            ] {
                tree_sitter::Query::new(&language, &format!("({kind}) @node")).unwrap();
            }
            for (value, expected, children) in [
                ("/a+/gy", "regex", vec!["regex_pattern", "regex_flags"]),
                ("``", "template_string", vec![]),
                (
                    "`a\\nb`",
                    "template_string",
                    vec!["string_fragment", "escape_sequence", "string_fragment"],
                ),
                (
                    "`a${name}`",
                    "template_string",
                    vec!["string_fragment", "template_substitution"],
                ),
            ] {
                let source = format!("export const VALUE = {value};");
                let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
                assert!(!tree.root_node().has_error(), "{source}");
                let declaration = super::super::signature::find_first_descendant_of_kinds(
                    tree.root_node(),
                    &["variable_declarator"],
                )
                .unwrap();
                let initializer = declaration.child_by_field_name("value").unwrap();
                assert_eq!(initializer.kind(), expected, "{source}");
                let mut cursor = initializer.walk();
                assert_eq!(
                    initializer
                        .named_children(&mut cursor)
                        .map(|child| child.kind())
                        .collect::<Vec<_>>(),
                    children,
                    "{source}"
                );
            }
            for (old, new) in [
                ("/a/", "/b/g"),
                ("'a'", "`b`"),
                ("`a`", "'b'"),
                ("``", "`a\\nb`"),
            ] {
                assert!(is_const_value_only_change(
                    &format!("export const VALUE = {old};"),
                    &format!("export const VALUE = {new};"),
                    "variable",
                    lang
                ));
            }
        }
    }
}
