//! import した名前が変えた宣言の名前と違うときも、その利用を集める。
//!
//! 既定の公開 (`import toYen from "./rates"`)・改名した再公開・名前空間 (`import * as`・`export * as`) を通すと、
//! 利用する側に宣言の名前が現れないか、現れても、どのモジュールのものか分からない。

use std::collections::{HashMap, HashSet};

use tree_sitter::Node;

use super::ts_barrels::{Exported, TsBarrelIndex};
use super::ts_const_aliases::{Binding, module_imports, visit_bindings};
use crate::engine::js_string::{decoded, quoted_contents};

enum Target<T> {
    Changed(T),
    Module(String),
}

/// `path` のファイルが import を通して読む、変えた宣言の利用。
///
/// `find` は、宣言のファイルと名前、利用に書いた名前から、変えた宣言を返す。
pub(super) fn read<'tree, T: Copy>(
    root: Node<'tree>,
    source: &[u8],
    path: &str,
    modules: &TsBarrelIndex,
    mut find: impl FnMut(&str, &str, &str) -> Option<T>,
) -> Vec<(Node<'tree>, T)> {
    let mut bindings = HashMap::new();
    let mut names = HashSet::new();
    let mut duplicates = Vec::new();
    module_imports(root, source, |module, local, exported, type_only, _| {
        if !names.insert(local.to_string()) {
            duplicates.push(local);
            return;
        }
        let target = match modules.imported(path, module, exported.as_deref()) {
            Some(Exported::Declaration { file, name }) => {
                find(&file, &name, &local).map(Target::Changed)
            }
            Some(Exported::Module(file)) => Some(Target::Module(file)),
            None => None,
        };
        if let Some(target) = target {
            bindings.insert(local, Binding { target, type_only });
        }
    });
    for name in duplicates {
        bindings.remove(&name);
    }
    let mut found = Vec::new();
    visit_bindings(
        root,
        source,
        &bindings,
        |node, ancestors, _, target| match target {
            Target::Changed(changed) => found.push((node, *changed)),
            Target::Module(file) => {
                members(
                    node,
                    ancestors,
                    source,
                    |file, name| {
                        let exported = modules.exported(file, name);
                        if let Some(Exported::Declaration { file, name: origin }) = &exported {
                            return (None, find(file, origin, name));
                        }
                        let Some(Exported::Module(file)) = exported else {
                            return (None, None);
                        };
                        (Some(file), None)
                    },
                    file,
                    &mut found,
                );
            }
        },
    );
    found
}

/// モジュール全体を受けた名前 `node` から読むメンバー (`rates.convert`・`const { convert } = rates`)。
fn members<'tree, T>(
    node: Node<'tree>,
    ancestors: &[Node<'tree>],
    source: &[u8],
    mut find: impl FnMut(&str, &str) -> (Option<String>, Option<T>),
    file: &str,
    found: &mut Vec<(Node<'tree>, T)>,
) {
    let mut file = file.to_owned();
    let mut object = node;
    for &outer in ancestors.iter().rev() {
        let field = |name| outer.child_by_field_name(name);
        let is_object = |name| field(name).is_some_and(|part| part.id() == object.id());
        let member = match outer.kind() {
            "member_expression" if is_object("object") => field("property"),
            "subscript_expression" if is_object("object") => field("index"),
            "nested_type_identifier" if is_object("module") => field("name"),
            "variable_declarator" if is_object("value") => {
                let pattern = field("name").filter(|name| name.kind() == "object_pattern");
                for key in pattern.into_iter().flat_map(pattern_keys) {
                    if let Some(name) = member_name(key, source)
                        && let (_, Some(changed)) = find(&file, &name)
                    {
                        found.push((key, changed));
                    }
                }
                return;
            }
            _ => return,
        };
        let Some(member) = member else {
            return;
        };
        let Some(name) = member_name(member, source) else {
            return;
        };
        match find(&file, &name) {
            (_, Some(changed)) => {
                found.push((member, changed));
                return;
            }
            (Some(inner), None) => {
                file = inner;
                object = outer;
            }
            (None, None) => return,
        }
    }
}

/// `{ convert, round: toInt, limit = 1 }` の `convert`・`round`・`limit`。
fn pattern_keys(pattern: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = pattern.walk();
    pattern
        .named_children(&mut cursor)
        .filter_map(|entry| match entry.kind() {
            "shorthand_property_identifier_pattern" => Some(entry),
            "pair_pattern" => entry.child_by_field_name("key"),
            "object_assignment_pattern" => entry.child_by_field_name("left"),
            _ => None,
        })
        .collect()
}

fn member_name(node: Node<'_>, source: &[u8]) -> Option<String> {
    let text = node.utf8_text(source).ok()?;
    let name = match node.kind() {
        "string" => decoded(quoted_contents(text)?)?,
        "property_identifier" | "type_identifier" | "shorthand_property_identifier_pattern" => {
            decoded(text)?
        }
        _ => return None,
    };
    Some(name.into_owned())
}
