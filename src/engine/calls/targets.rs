//! 呼び出し先の名前だけをたどる。メソッドチェーンの受け手は本体の走査に任せる。
use std::collections::HashSet;

use tree_sitter::Node;

use crate::language::LangId;

pub(super) fn child<'a>(node: Node<'a>, kind: &str) -> Option<Node<'a>> {
    let mut cursor = node.walk();
    node.children(&mut cursor).find(|n| n.kind() == kind)
}

fn first(node: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).find(|n| !n.is_extra())
}

fn last(node: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|n| !n.is_extra())
        .last()
}

/// 型引数・修飾・括弧を外す。途中に別の呼び出しがあればそこで止まる。
fn target(mut node: Node<'_>) -> Option<Node<'_>> {
    loop {
        node = match node.kind() {
            "identifier"
            | "field_identifier"
            | "property_identifier"
            | "private_property_identifier"
            | "simple_identifier"
            | "name"
            | "constant" => return Some(node),
            "generic_function" => node.child_by_field_name("function")?,
            "member_expression" => node.child_by_field_name("property")?,
            "member_access_expression"
            | "member_binding_expression"
            | "template_function"
            | "template_method"
            | "qualified_identifier"
            | "scoped_identifier" => node.child_by_field_name("name")?,
            "conditional_access_expression" => child(node, "member_binding_expression")?,
            "field_expression" => node
                .child_by_field_name("field")
                .or_else(|| node.child_by_field_name("member"))?,
            "selector_expression" => node.child_by_field_name("field")?,
            "pointer_expression" => node.child_by_field_name("argument")?,
            "attribute" => node.child_by_field_name("attribute")?,
            "navigation_expression" | "navigation_suffix" | "qualified_name" | "relative_name" => {
                last(node)?
            }
            "generic_name" | "non_null_expression" | "parenthesized_expression" | "list_splat" => {
                first(node)?
            }
            _ => return None,
        };
    }
}

pub(super) fn callee<'a>(node: Node<'a>, lang: LangId, source: &[u8]) -> Option<Node<'a>> {
    let kind = node.kind();
    let field = |name| node.child_by_field_name(name);
    let function = match lang {
        LangId::Javascript | LangId::Typescript | LangId::Tsx => {
            if kind != "call_expression" {
                return None;
            }
            let f = field("function")?;
            // JS の await (lib.read)(x) は await を内側の呼び出し先として読むことがある。
            if f.kind() == "call_expression"
                && f.child_by_field_name("function")
                    .is_some_and(|n| is_await(n, source))
            {
                first(f.child_by_field_name("arguments")?)?
            } else if is_await(f, source) {
                return None;
            } else {
                f
            }
        }
        LangId::CSharp => {
            if kind != "invocation_expression" {
                return None;
            }
            let f = field("function")?;
            if f.kind() == "identifier" && f.utf8_text(source).ok() == Some("nameof") {
                return None;
            }
            f
        }
        LangId::Go => match kind {
            "call_expression" => {
                let f = field("function")?;
                if f.kind() == "index_expression" {
                    // 型引数が 1 個だと添字式になる。数値や文字列の添字は除く。
                    let index = f.child_by_field_name("index")?;
                    if !matches!(
                        index.kind(),
                        "identifier"
                            | "selector_expression"
                            | "unary_expression"
                            | "index_expression"
                    ) {
                        return None;
                    }
                    f.child_by_field_name("operand")?
                } else {
                    f
                }
            }
            // 引数も 1 個なら型変換と同じ木になる。
            "type_conversion_expression" if field("type")?.kind() == "generic_type" => {
                let ty = field("type")?.child_by_field_name("type")?;
                return match ty.kind() {
                    "qualified_type" => ty.child_by_field_name("name"),
                    "type_identifier" => Some(ty),
                    _ => None,
                };
            }
            _ => return None,
        },
        LangId::Rust | LangId::C | LangId::Cpp | LangId::Zig => {
            if kind != "call_expression" {
                return None;
            }
            field("function")?
        }
        LangId::Python => match kind {
            "call" => field("function")?,
            // 行頭の type(x).attr = ... は type 文に見える。type Alias = ... と区別する。
            "type_alias_statement" if !child(node, "type")?.is_named() => {
                let value = first(field("left")?)?;
                let object = value
                    .child_by_field_name("object")
                    .or_else(|| value.child_by_field_name("value"))?;
                if object.kind() == "parenthesized_expression" {
                    return child(node, "type");
                }
                return None;
            }
            _ => return None,
        },
        LangId::Php => match kind {
            "function_call_expression" => field("function")?,
            "member_call_expression"
            | "nullsafe_member_call_expression"
            | "scoped_call_expression" => field("name")?,
            _ => return None,
        },
        LangId::Java => {
            if kind != "method_invocation" {
                return None;
            }
            field("name")?
        }
        LangId::Kotlin | LangId::Swift => {
            if kind != "call_expression" {
                return None;
            }
            first(node)?
        }
        LangId::Ruby => {
            if kind != "call" {
                return None;
            }
            field("method")?
        }
        LangId::Bash | LangId::Xojo => return None,
    };
    target(function)
}

fn is_await(node: Node<'_>, source: &[u8]) -> bool {
    node.kind() == "identifier" && node.utf8_text(source).ok() == Some("await")
}

pub(super) fn command(node: Node<'_>, source: &[u8], pending: &mut HashSet<usize>) {
    let Some(name) = node
        .child_by_field_name("name")
        .and_then(|n| child(n, "word"))
    else {
        return;
    };
    pending.insert(name.id());
    if name.utf8_text(source).ok() == Some("trap")
        && let Some(handler) = node.child_by_field_name("argument")
        && handler.kind() == "word"
    {
        pending.insert(handler.id());
    }
}

/// マクロの引数には call_expression が無い。識別子に丸括弧が続く形だけを拾う。
pub(super) fn token_tree(node: Node<'_>, source: &[u8], pending: &mut HashSet<usize>) {
    let mut cursor = node.walk();
    let mut previous = None;
    let mut declaration = false;
    for token in node.children(&mut cursor).filter(|n| !n.is_extra()) {
        if token.kind() == "token_tree"
            && source.get(token.start_byte()) == Some(&b'(')
            && let Some(id) = previous
        {
            pending.insert(id);
        }
        previous = (token.kind() == "identifier" && !declaration).then(|| token.id());
        declaration = matches!(token.kind(), "fn" | "struct" | "impl" | "trait");
    }
}
