//! Java のコンストラクタは型名と同名なので、型への参照とは別に呼び出しを照合する。
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use crate::engine::tree_walk::{Children, Walk, walk_preorder};

#[derive(Clone, Copy)]
pub(crate) struct Arity {
    fixed: usize,
    variadic: bool,
}

impl Arity {
    pub(crate) fn from_declaration(node: Node<'_>) -> Option<Self> {
        let params = node.child_by_field_name("parameters")?;
        let mut fixed = 0;
        let mut variadic = false;
        for param in params.named_children(&mut params.walk()) {
            match param.kind() {
                "formal_parameter" => fixed += 1,
                "spread_parameter" => variadic = true,
                "receiver_parameter" => {}
                _ if param.is_extra() => {}
                _ => return None,
            }
        }
        Some(Self { fixed, variadic })
    }

    pub(crate) fn accepts(self, count: usize) -> bool {
        count == self.fixed || (self.variadic && count > self.fixed)
    }
}

pub(super) type Changes = HashMap<String, Vec<(usize, Arity)>>;

pub(super) fn changes(
    old: Node<'_>,
    before: &[u8],
    new: Node<'_>,
    after: &[u8],
) -> Vec<(String, Arity)> {
    fn declarations<'a>(root: Node<'_>, source: &'a [u8]) -> Vec<(&'a str, String, Arity)> {
        let spelling = |range: std::ops::Range<usize>| {
            let text = std::str::from_utf8(&source[range]).unwrap_or_default();
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let mut result = Vec::new();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
            // `record` の見出しの引数は、書かなくてもコンストラクターになる。成分の名前は、作る所に現れない。
            if node.kind() == "record_declaration"
                && let Some(name) = node
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(source).ok())
                && let Some(parameters) = node.child_by_field_name("parameters")
                && let Some(arity) = Arity::from_declaration(node)
            {
                let mut cursor = parameters.walk();
                let types: Vec<String> = parameters
                    .named_children(&mut cursor)
                    .map(|one| {
                        let ty = one.child_by_field_name("type");
                        spelling(ty.unwrap_or(one).byte_range())
                    })
                    .collect();
                let types = types.join(", ");
                result.push((name, format!("{name}({types})"), arity));
            }
            if node.kind() == "constructor_declaration"
                && let Some(name) = node
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(source).ok())
                && let Some(body) = node.child_by_field_name("body")
                && let Some(arity) = Arity::from_declaration(node)
                && !node.named_children(&mut node.walk()).any(|m| {
                    m.kind() == "modifiers"
                        && m.children(&mut m.walk())
                            .any(|token| token.kind() == "private")
                })
            {
                result.push((name, spelling(node.start_byte()..body.start_byte()), arity));
            }
            ControlFlow::Continue(Walk::Descend)
        });
        result
    }
    let remaining: HashSet<_> = declarations(new, after)
        .into_iter()
        .map(|(_, header, _)| header)
        .collect();
    declarations(old, before)
        .into_iter()
        .filter(|(_, header, _)| !remaining.contains(header))
        .map(|(name, _, arity)| (name.to_owned(), arity))
        .collect()
}

fn type_name<'a>(mut node: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    loop {
        node = match node.kind() {
            "superclass" | "generic_type" => node
                .named_children(&mut node.walk())
                .find(|n| !n.is_extra())?,
            "scoped_type_identifier" => node
                .named_children(&mut node.walk())
                .filter(|n| !n.is_extra())
                .last()?,
            "field_access" => node.child_by_field_name("field")?,
            "identifier" | "type_identifier" => return node.utf8_text(source).ok(),
            _ => return None,
        };
    }
}

pub(crate) struct Call<'a> {
    pub(crate) owner: &'a str,
    pub(crate) line: usize,
    pub(crate) count: Option<usize>,
}

/// 引数の数が分からないコンストラクタ参照は、どの宣言にも一致し得る。
pub(crate) fn visit_calls<'a>(
    root: Node<'_>,
    source: &'a [u8],
    mut visit: impl FnMut(Call<'a>),
) -> bool {
    let mut classes = Vec::new();
    let mut complete = !root.has_error() && memchr::memmem::find(source, br"\u").is_none();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        while classes.last().is_some_and(|&(d, _, _)| d >= depth) {
            classes.pop();
        }
        let owner = match node.kind() {
            "class_declaration" | "record_declaration" | "enum_declaration" => {
                let name = node
                    .child_by_field_name("name")
                    .and_then(|c| type_name(c, source));
                let parent = node
                    .child_by_field_name("superclass")
                    .and_then(|c| type_name(c, source));
                // 明示的な委譲がなければ、既定のコンストラクタも含めて super() を呼ぶ。
                if let Some(owner) = parent
                    && let Some(body) = node.child_by_field_name("body")
                {
                    let mut has_constructor = false;
                    for ctor in body
                        .named_children(&mut body.walk())
                        .filter(|n| n.kind() == "constructor_declaration")
                    {
                        has_constructor = true;
                        if let Some(block) = ctor.child_by_field_name("body")
                            && !block
                                .named_children(&mut block.walk())
                                .any(|n| n.kind() == "explicit_constructor_invocation")
                        {
                            visit(Call {
                                owner,
                                line: ctor.start_position().row,
                                count: Some(0),
                            });
                        }
                    }
                    if !has_constructor {
                        visit(Call {
                            owner,
                            line: node.start_position().row,
                            count: Some(0),
                        });
                    }
                }
                classes.push((depth, name, parent));
                return ControlFlow::Continue(Walk::Descend);
            }
            "object_creation_expression" => node
                .child_by_field_name("type")
                .and_then(|t| type_name(t, source)),
            "explicit_constructor_invocation" => classes.last().and_then(|&(_, name, parent)| {
                match node.child_by_field_name("constructor")?.kind() {
                    "this" => name,
                    "super" => parent,
                    _ => None,
                }
            }),
            "method_reference" if node.children(&mut node.walk()).any(|n| n.kind() == "new") => {
                node.named_child(0).and_then(|t| type_name(t, source))
            }
            "enum_constant" => classes.last().and_then(|&(_, name, _)| name),
            _ => return ControlFlow::Continue(Walk::Descend),
        };
        if let Some(owner) = owner {
            let count = node.child_by_field_name("arguments").map(|args| {
                args.named_children(&mut args.walk())
                    .filter(|n| !n.is_extra())
                    .count()
            });
            visit(Call {
                owner,
                line: node.start_position().row,
                count,
            });
        } else {
            complete = false;
        }
        ControlFlow::Continue(Walk::Descend)
    });
    complete
}
