//! Swift の関数宣言で、呼び出しに必要な部分と既定値の式を分ける。

use std::collections::HashMap;
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::tree_walk::{Children, Walk, walk_preorder};
use crate::models::change_evidence::ChangedPart;

pub(crate) struct Header<'a> {
    pub tokens: Vec<(ChangedPart, &'a str, &'a str)>,
    pub defaults: Vec<&'a str>,
}

pub(crate) fn header<'a>(decl: Node<'a>, source: &'a [u8]) -> Option<Header<'a>> {
    if decl.kind() != "function_declaration" || decl.has_error() {
        return None;
    }
    let scope = decl.parent()?;
    let owner = if matches!(scope.kind(), "class_body" | "enum_class_body") {
        scope.parent()?
    } else {
        decl
    };
    if owner.parent()?.parent().is_some() {
        return None;
    }
    let body = decl.child_by_field_name("body")?;
    let mut tokens = Vec::new();
    let mut defaults = Vec::new();
    let mut part = ChangedPart::OtherDeclaration;
    let mut cursor = decl.walk();
    cursor.goto_first_child();
    loop {
        let child = cursor.node();
        if child == body {
            break;
        }
        // Swift の既定値は parameter の次の兄弟。= は位置ごとに残し、既定値の削除・移動を区別する。
        if cursor.field_name() == Some("default_value") {
            defaults.push(child.utf8_text(source).ok()?);
        } else if !child.is_extra() {
            match child.kind() {
                "(" => part = ChangedPart::Params,
                ")" if tokens.last().is_some_and(|&(_, kind, _)| kind == ",") => {
                    tokens.pop();
                }
                "->" => part = ChangedPart::ReturnAnnotation,
                "type_constraints" => part = ChangedPart::OtherDeclaration,
                _ => {}
            }
            let mut section = part;
            let result = walk_preorder(child, Children::All, |node, depth| {
                if node.is_extra() {
                    return ControlFlow::Continue(Walk::Skip);
                }
                if node.kind() == "attribute" {
                    return ControlFlow::Break(());
                }
                if child.kind() == "modifiers" && depth == 1 {
                    section = if node.kind() == "visibility_modifier" {
                        ChangedPart::Visibility
                    } else {
                        ChangedPart::OtherDeclaration
                    };
                }
                if node.child_count() == 0 {
                    if child.kind() == "parameter" && node.kind() == ":" {
                        section = ChangedPart::ParamAnnotation;
                    }
                    let Ok(text) = node.utf8_text(source) else {
                        return ControlFlow::Break(());
                    };
                    tokens.push((section, node.kind(), text));
                }
                ControlFlow::Continue(Walk::Descend)
            });
            if result.is_break() {
                return None;
            }
            if child.kind() == ")" {
                part = ChangedPart::OtherDeclaration;
            }
        }
        if !cursor.goto_next_sibling() {
            return None;
        }
    }
    Some(Header { tokens, defaults })
}

#[derive(Clone, Copy)]
pub(crate) enum Change {
    Formatting,
    DefaultValue,
}

fn functions(root: Node<'_>) -> Vec<Node<'_>> {
    let mut functions = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
        if node.kind() == "function_declaration" {
            functions.push(node);
            return ControlFlow::Continue(Walk::Skip);
        }
        ControlFlow::Continue(Walk::Descend)
    });
    functions
}

/// 同じファイル内で宣言の外側（所属・import・本体など）も一致する組に限る。
pub(crate) fn compatible_changes(
    (old_root, old): (Node<'_>, &[u8]),
    (new_root, new): (Node<'_>, &[u8]),
) -> Option<HashMap<String, Change>> {
    if old_root.has_error() || new_root.has_error() {
        return None;
    }
    let before = functions(old_root);
    let after = functions(new_root);
    if before.len() != after.len() {
        return None;
    }
    let mut changes = HashMap::new();
    let (mut old_end, mut new_end) = (0, 0);
    for (left, right) in before.into_iter().zip(after) {
        if old[old_end..left.start_byte()] != new[new_end..right.start_byte()] {
            return None;
        }
        old_end = left.child_by_field_name("body")?.start_byte();
        new_end = right.child_by_field_name("body")?.start_byte();
        let name = left.child_by_field_name("name")?.utf8_text(old).ok()?;
        if name != right.child_by_field_name("name")?.utf8_text(new).ok()? {
            return None;
        }
        let change = if old[left.start_byte()..old_end] == new[right.start_byte()..new_end] {
            None
        } else {
            let a = header(left, old)?;
            let b = header(right, new)?;
            if a.tokens != b.tokens || a.defaults.len() != b.defaults.len() {
                return None;
            }
            Some(if a.defaults == b.defaults {
                Change::Formatting
            } else {
                Change::DefaultValue
            })
        };
        changes
            .entry(name.to_owned())
            .and_modify(|c| *c = None)
            .or_insert(change);
    }
    (old[old_end..] == new[new_end..]).then(|| {
        changes
            .into_iter()
            .filter_map(|(name, change)| Some((name, change?)))
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;
    use crate::language::LangId;

    #[test]
    fn swift_defaults_keep_their_parameter_positions_and_owners() {
        let original = "public func item(_ a: Int = 1, b: Int) -> Int { a + b }\n";
        let classify = |old: &str, new: &str| {
            let old_tree = parser::parse_source(old.as_bytes(), LangId::Swift).unwrap();
            let new_tree = parser::parse_source(new.as_bytes(), LangId::Swift).unwrap();
            compatible_changes(
                (old_tree.root_node(), old.as_bytes()),
                (new_tree.root_node(), new.as_bytes()),
            )
            .and_then(|map| map.get("item").copied())
        };
        let changed = original.replace("= 1", "= max(1, 2)");
        assert!(matches!(
            classify(original, &changed),
            Some(Change::DefaultValue)
        ));
        for other in [
            original.replace(" = 1, b: Int", ", b: Int = 1"),
            changed.replace("a + b", "a - b"),
            changed.replace("public ", "private "),
            changed.replace("b: Int)", "b: )"),
        ] {
            assert!(classify(original, &other).is_none(), "{other}");
        }
        let overload = "public func item() -> Int { 0 }\n";
        assert!(
            classify(
                &format!("{original}{overload}"),
                &format!("{changed}{overload}")
            )
            .is_none()
        );
    }
}
