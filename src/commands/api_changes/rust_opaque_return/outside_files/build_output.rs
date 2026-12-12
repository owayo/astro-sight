//! build script が書く Rust ソースを、自足した整数定数の宣言と確かめる。

use super::*;

pub(super) enum Binding {
    Numbers { name: String, function: String },
    Text(String),
}

/// 文の直前で束縛した値だけを使う。数列を返す呼び出しの候補は build crate を読み終わってから照合する。
pub(super) fn binding(
    statement: Node<'_>,
    source: &[u8],
    previous: Option<&Binding>,
    needed: &mut HashSet<String>,
) -> Option<Binding> {
    if statement.kind() != "let_declaration" {
        return None;
    }
    let name = statement.child_by_field_name("pattern")?;
    if name.kind() != "identifier" {
        return None;
    }
    let name = name_of(name, source);
    let value = statement.child_by_field_name("value")?;
    if value.kind() == "call_expression" {
        let function = value.child_by_field_name("function")?;
        if matches!(function.kind(), "identifier" | "scoped_identifier")
            && value.child_by_field_name("arguments")?.named_child_count() == 0
        {
            return Some(Binding::Numbers {
                name,
                function: last_segment(function, source)?,
            });
        }
    }
    is_data(value, source, previous, needed).then_some(Binding::Text(name))
}

/// 同じ名前の全ての関数が、整数リテラルか整数リテラルだけの vec! を直接返すときだけ数列に使う。
pub(super) fn returns_numbers(function: Node<'_>, source: &[u8]) -> bool {
    let Some(body) = function.child_by_field_name("body") else {
        return false;
    };
    if body.named_child_count() != 1 {
        return false;
    }
    let Some(value) = body.named_child(0) else {
        return false;
    };
    if value.kind() == "integer_literal" {
        return true;
    }
    if !is_macro(value, source, "vec") {
        return false;
    }
    let Some(args) = macro_args(value) else {
        return false;
    };
    inner_tokens(args)
        .split(|token| token.kind() == ",")
        .all(|tokens| matches!(tokens, [number] if number.kind() == "integer_literal"))
}

fn is_macro(value: Node<'_>, source: &[u8], name: &str) -> bool {
    value.kind() == "macro_invocation"
        && value
            .child_by_field_name("macro")
            .is_some_and(|sym| name_of(sym, source) == name)
}

fn macro_args(value: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = value.walk();
    value
        .named_children(&mut cursor)
        .find(|node| node.kind() == "token_tree")
}

pub(super) fn is_data(
    value: Node<'_>,
    source: &[u8],
    previous: Option<&Binding>,
    needed: &mut HashSet<String>,
) -> bool {
    if matches!(value.kind(), "string_literal" | "raw_string_literal") {
        return super::super::string_value(value, source)
            .is_some_and(|text| numeric_constants(&text));
    }
    if !is_macro(value, source, "format") {
        return false;
    }
    let Some(args) = macro_args(value) else {
        return false;
    };
    if !simple_build_arguments("format", args, source) {
        return false;
    }
    let tokens = inner_tokens(args);
    let mut parts = tokens.split(|tok| tok.kind() == ",");
    let Some([format]) = parts.next() else {
        return false;
    };
    let Some(template) = super::super::string_value(*format, source) else {
        return false;
    };
    for arg in parts {
        let Some(first) = arg.first() else {
            return false;
        };
        if first.kind() == "integer_literal" {
            continue;
        }
        let Some(Binding::Numbers { name, function }) = previous else {
            return false;
        };
        if first.kind() != "identifier" || name_of(*first, source) != *name {
            return false;
        }
        needed.insert(function.clone());
    }
    numeric_constants(&template.replace("{:?}", "[1]").replace("{}", "1"))
}

/// 書式の数値を例の値に置き換えた Rust が整数定数だけか。use・関数・他の定数への参照は lib の束縛に依存する。
fn numeric_constants(text: &str) -> bool {
    let Ok(tree) = parser::parse_source(text.as_bytes(), crate::language::LangId::Rust) else {
        return false;
    };
    let root = tree.root_node();
    let mut cursor = root.walk();
    !root.has_error()
        && root.named_children(&mut cursor).all(|item| {
            matches!(item.kind(), "line_comment" | "block_comment")
                || (item.kind() == "const_item"
                    && ["type", "value"].into_iter().all(|field| {
                        item.child_by_field_name(field).is_some_and(|part| {
                            walk_preorder(part, Children::Named, |node, _| match node.kind() {
                                "array_type"
                                | "reference_type"
                                | "array_expression"
                                | "reference_expression" => ControlFlow::Continue(Walk::Descend),
                                "integer_literal" => ControlFlow::Continue(Walk::Skip),
                                "primitive_type"
                                    if matches!(
                                        node.utf8_text(text.as_bytes()),
                                        Ok("u8"
                                            | "u16"
                                            | "u32"
                                            | "u64"
                                            | "u128"
                                            | "usize"
                                            | "i8"
                                            | "i16"
                                            | "i32"
                                            | "i64"
                                            | "i128"
                                            | "isize")
                                    ) =>
                                {
                                    ControlFlow::Continue(Walk::Skip)
                                }
                                _ => ControlFlow::Break(()),
                            })
                            .is_continue()
                        })
                    }))
        })
}
