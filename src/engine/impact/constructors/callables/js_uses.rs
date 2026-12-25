//! JavaScript の関数の本体での、引数の使い方。
//!
//! 渡さなかった引数は未定義の値になる。値のあることを前提に使い、無いときの扱いを書いていない引数だけを、
//! 渡さなければ壊れるものとみなす。

use std::collections::HashSet;
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::super::text;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

#[derive(Default)]
pub(super) struct Uses<'s> {
    /// 値のあることを前提に使った名前。
    needed: HashSet<&'s str>,
    /// 値が無いときの扱いを書いたか、別の変数の名前にもした名前。
    settled: HashSet<&'s str>,
    /// `arguments` を読む。渡した引数の数を確かめているかもしれない。
    counts_arguments: bool,
}

impl<'s> Uses<'s> {
    pub(super) fn read(body: Node<'_>, source: &'s [u8]) -> Self {
        let mut found = Self::default();
        let mut ancestors: Vec<Node<'_>> = Vec::new();
        let _: ControlFlow<()> = walk_preorder(body, Children::Named, |node, depth| {
            ancestors.truncate(depth);
            match node.kind() {
                "identifier" => {
                    let name = text(node, source);
                    found.counts_arguments |= name == "arguments";
                    match usage(node, &ancestors, source) {
                        Usage::Needed => found.needed.insert(name),
                        Usage::Settled => found.settled.insert(name),
                        Usage::Passed => false,
                    };
                }
                "shorthand_property_identifier_pattern" => {
                    found.settled.insert(text(node, source));
                }
                _ => {}
            }
            ancestors.push(node);
            ControlFlow::Continue(Walk::Descend)
        });
        found
    }

    pub(super) fn needs(&self, name: &str) -> bool {
        !self.counts_arguments && self.needed.contains(name) && !self.settled.contains(name)
    }
}

enum Usage {
    /// 未定義の値では壊れる。
    Needed,
    /// 値が無いときの扱いか、別の変数の宣言。
    Settled,
    /// 渡すか返すだけで、どちらとも言えない。
    Passed,
}

fn usage(name: Node<'_>, ancestors: &[Node<'_>], source: &[u8]) -> Usage {
    let Some(parent) = ancestors.last() else {
        return Usage::Passed;
    };
    let is = |field| parent.child_by_field_name(field) == Some(name);
    let operator = || {
        let operator = parent.child_by_field_name("operator");
        operator.map_or("", |operator| text(operator, source))
    };
    match parent.kind() {
        // `rates?.total`・`convert?.(1)`
        "member_expression" | "subscript_expression" | "call_expression"
            if is("object") || is("function") =>
        {
            if parent.child_by_field_name("optional_chain").is_some() {
                Usage::Settled
            } else {
                Usage::Needed
            }
        }
        "new_expression" if is("constructor") => Usage::Needed,
        "template_substitution" | "update_expression" => Usage::Needed,
        "binary_expression" => match operator() {
            "+" | "-" | "*" | "/" | "%" | "**" | "<" | "<=" | ">" | ">=" | "<<" | ">>" | ">>>"
            | "&" | "|" | "^" => Usage::Needed,
            "&&" | "||" | "??" if is("right") => Usage::Passed,
            _ => Usage::Settled,
        },
        "unary_expression" => match operator() {
            "-" | "+" | "~" => Usage::Needed,
            _ => Usage::Settled,
        },
        "augmented_assignment_expression" if is("left") => match operator() {
            "||=" | "&&=" | "??=" => Usage::Settled,
            _ => Usage::Needed,
        },
        // `[...rows]` は未定義の値でエラーになり、`{ ...options }` はならない。
        "spread_element" => {
            let outer = ancestors.iter().rev().nth(1);
            if outer.is_some_and(|outer| outer.kind() == "object") {
                Usage::Passed
            } else {
                Usage::Needed
            }
        }
        "for_in_statement" if is("right") => {
            if operator() == "of" {
                Usage::Needed
            } else {
                Usage::Passed
            }
        }
        "ternary_expression" if is("condition") => Usage::Settled,
        "parenthesized_expression" => {
            let outer = ancestors.iter().rev().nth(1);
            let is_condition = outer.is_some_and(|outer| {
                matches!(
                    outer.kind(),
                    "if_statement" | "while_statement" | "do_statement" | "switch_statement"
                )
            });
            if is_condition {
                Usage::Settled
            } else {
                Usage::Passed
            }
        }
        // 代入の先と、別の関数の引数か変数の宣言。
        "assignment_expression" if is("left") => Usage::Settled,
        "variable_declarator" if is("name") => Usage::Settled,
        "arrow_function" if is("parameter") => Usage::Settled,
        "catch_clause" if is("parameter") => Usage::Settled,
        "for_in_statement" if is("left") => Usage::Settled,
        "assignment_pattern" if is("left") => Usage::Settled,
        "formal_parameters" | "rest_pattern" | "array_pattern" | "function_declaration" => {
            Usage::Settled
        }
        _ => Usage::Passed,
    }
}
