//! 公開の出現検索で扱う表記。Ruby のセッター呼び出しは未使用判定でも使う。

use std::borrow::Cow;
use tree_sitter::Node;

use crate::language::LangId;

fn additional_kinds(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::C | LangId::Cpp | LangId::Javascript | LangId::Typescript | LangId::Tsx => {
            &["statement_identifier"]
        }
        LangId::Go => &["label_name"],
        LangId::Kotlin => &["interpolated_identifier"],
        LangId::CSharp => &["implicit_parameter"],
        LangId::Ruby => &["setter", "operator", "hash_key_symbol"],
        LangId::Bash
        | LangId::Java
        | LangId::Php
        | LangId::Python
        | LangId::Rust
        | LangId::Swift
        | LangId::Xojo
        | LangId::Zig => &[],
    }
}

pub(super) fn additional_identifier(lang: LangId, node: Node<'_>, ancestors: &[Node<'_>]) -> bool {
    if !additional_kinds(lang).contains(&node.kind()) {
        return false;
    }
    if lang == LangId::Ruby && matches!(node.kind(), "setter" | "operator") {
        return super::definition::ruby::is_ruby_definition_context(node, ancestors);
    }
    true
}

pub(super) fn additional_definition(lang: LangId, node: Node<'_>, ancestors: &[Node<'_>]) -> bool {
    let Some((&parent, outer)) = ancestors.split_last() else {
        return false;
    };
    match (lang, node.kind()) {
        (LangId::Python, "identifier") => match parent.kind() {
            "default_parameter" | "typed_default_parameter" => {
                parent.child_by_field_name("name") == Some(node)
            }
            "typed_parameter" | "list_splat_pattern" | "dictionary_splat_pattern" => {
                parent.named_child(0) == Some(node)
                    && outer
                        .last()
                        .is_some_and(|n| matches!(n.kind(), "parameters" | "typed_parameter"))
            }
            "type" | "generic_type" => {
                let (ty, rest) = if parent.kind() == "generic_type" {
                    if parent.named_child(0) != Some(node) {
                        return false;
                    }
                    let Some((&ty, rest)) = outer.split_last() else {
                        return false;
                    };
                    (ty, rest)
                } else {
                    (parent, outer)
                };
                rest.last().is_some_and(|n| {
                    n.kind() == "type_alias_statement" && n.child_by_field_name("left") == Some(ty)
                })
            }
            _ => false,
        },
        (LangId::Ruby, "identifier") => {
            parent.kind() == "setter"
                && super::definition::ruby::is_ruby_definition_context(parent, outer)
        }
        (LangId::Rust, "identifier") => {
            parent.kind() == "closure_parameters"
                || (parent.kind() == "parameter"
                    && parent.child_by_field_name("pattern") == Some(node)
                    && outer
                        .last()
                        .is_some_and(|n| n.kind() == "closure_parameters"))
        }
        (
            LangId::Javascript | LangId::Typescript | LangId::Tsx,
            "shorthand_property_identifier_pattern",
        ) => {
            for ancestor in ancestors.iter().rev() {
                match ancestor.kind() {
                    "object_pattern"
                    | "array_pattern"
                    | "pair_pattern"
                    | "object_assignment_pattern"
                    | "assignment_pattern"
                    | "rest_pattern" => continue,
                    "formal_parameters" | "required_parameter" | "optional_parameter"
                    | "catch_clause" => return true,
                    "for_in_statement" => return ancestor.child_by_field_name("kind").is_some(),
                    _ => return false,
                }
            }
            false
        }
        (LangId::Java, "identifier") | (_, "statement_identifier" | "label_name") => {
            parent.kind() == "labeled_statement"
        }
        _ => false,
    }
}

/// 元の表記に加えて照合する名前と、開始列のずれ。
pub(super) fn alias<'a>(
    lang: LangId,
    node: Node<'_>,
    ancestors: &[Node<'_>],
    source: &'a [u8],
) -> Option<(Cow<'a, str>, usize)> {
    match (lang, node.kind()) {
        (LangId::Swift, "simple_identifier") => {
            let name = node.utf8_text(source).ok()?.strip_prefix('$')?;
            (!name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit()))
                .then_some((Cow::Borrowed(name), 1))
        }
        (LangId::Ruby, "identifier") => {
            let [.., assignment, call] = ancestors else {
                return None;
            };
            if call.kind() == "call"
                && call.child_by_field_name("method") == Some(node)
                && assignment.kind() == "assignment"
                && assignment.child_by_field_name("left") == Some(*call)
            {
                return Some((Cow::Owned(format!("{}=", node.utf8_text(source).ok()?)), 0));
            }
            None
        }
        _ => None,
    }
}

#[test]
fn additional_kinds_exist_in_every_grammar() {
    for &lang in LangId::ALL_TREE_SITTER {
        for kind in additional_kinds(lang) {
            tree_sitter::Query::new(&lang.ts_language(), &format!("({kind}) @node")).unwrap();
        }
    }
}
