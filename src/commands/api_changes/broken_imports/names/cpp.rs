//! C++: `lib::total` か、`using` で取り込んだ名前で指す。囲む名前空間の宣言は、内側から順に探す。

use std::collections::HashSet;
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::declared::{Reader, children, segments};
use super::scope::{Imports, Spaces};
use super::{File, Uses, Wanted};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

/// 宣言子の名前。`lib::total` のように、別の所の宣言を定義するものは `None`。
fn declared_name(declarator: Node<'_>) -> Option<Node<'_>> {
    let mut current = declarator;
    loop {
        match current.kind() {
            "identifier" | "type_identifier" => return Some(current),
            "function_declarator"
            | "init_declarator"
            | "pointer_declarator"
            | "array_declarator"
            | "attributed_declarator" => {
                current = current.child_by_field_name("declarator")?;
            }
            "reference_declarator" | "parenthesized_declarator" => {
                current = current.named_child(0)?;
            }
            _ => return None,
        }
    }
}

fn has_token(node: Node<'_>, kind: &str) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|child| child.kind() == kind)
}

/// 型でない宣言。中の型も読むなら `Descend`。
pub(super) fn declare(reader: &mut Reader<'_, '_, '_>, node: Node<'_>, is_minor: bool) -> Walk {
    let file = reader.file;
    let name_of = |name: Node<'_>| vec![file.text(name).to_owned()];
    match node.kind() {
        "using_declaration" => {
            let target = children(node).into_iter().next();
            let path = target.map_or_else(Vec::new, |target| segments(file.text(target)));
            let space = reader.path().join(".");
            if has_token(node, "namespace") {
                // 名前空間の中に取り込んだ名前は、読み切れない。
                reader
                    .found
                    .opaque
                    .extend((!space.is_empty()).then_some(space));
            } else if let Some(name) = path.last() {
                reader.declare(std::slice::from_ref(name), "type", space.is_empty());
            }
            Walk::Skip
        }
        "namespace_alias_definition" => {
            let mut path = reader.path();
            path.extend(
                node.child_by_field_name("name")
                    .map(|name| file.text(name).to_owned()),
            );
            reader.found.opaque.push(path.join("."));
            Walk::Skip
        }
        "alias_declaration" | "concept_definition" => {
            if let Some(name) = node.child_by_field_name("name") {
                reader.declare(&name_of(name), "type", is_minor);
            }
            Walk::Skip
        }
        kind => {
            let is_static = children(node).iter().any(|child| {
                child.kind() == "storage_class_specifier" && file.text(*child) == "static"
            });
            let mut cursor = node.walk();
            for declarator in node.children_by_field_name("declarator", &mut cursor) {
                let kind = match (kind, declarator.kind()) {
                    ("type_definition", _) => "type",
                    (_, "init_declarator" | "identifier" | "array_declarator") => "variable",
                    _ => "function",
                };
                if let Some(name) = declared_name(declarator) {
                    reader.declare(&name_of(name), kind, is_minor || is_static);
                }
            }
            let ty = node.child_by_field_name("type");
            match ty.and_then(|ty| ty.child_by_field_name("body")) {
                Some(_) if kind != "function_definition" => Walk::Descend,
                _ => Walk::Skip,
            }
        }
    }
}

/// `enum E { A }` の `A` は、囲む名前空間の名前になる。
pub(super) fn declare_enumerators(reader: &mut Reader<'_, '_, '_>, node: Node<'_>, is_minor: bool) {
    if has_token(node, "class") || has_token(node, "struct") {
        return;
    }
    let body = node.child_by_field_name("body").map(children);
    for enumerator in body.unwrap_or_default() {
        if let Some(name) = enumerator.child_by_field_name("name") {
            let name = reader.file.text(name).to_owned();
            reader.declare(&[name], "constant", is_minor);
        }
    }
}

pub(super) fn uses(file: &File<'_, '_>, wanted: &Wanted) -> Uses {
    let mut uses = Uses::default();
    let mut imports = Imports::default();
    let mut spaces = Spaces::default();
    let mut bound: HashSet<&str> = HashSet::new();
    let mut found: Vec<(Vec<String>, bool, usize, Vec<String>)> = Vec::new();
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(file.root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        spaces.leave(depth);
        let line = node.start_position().row;
        match node.kind() {
            "preproc_def" | "preproc_function_def" | "preproc_include" => {
                return ControlFlow::Continue(Walk::Skip);
            }
            "namespace_definition" => {
                let name = node.child_by_field_name("name");
                let names = name.map_or_else(Vec::new, |name| segments(file.text(name)));
                spaces.enter(depth, names);
            }
            "using_declaration" | "namespace_alias_definition" => {
                let target = children(node).into_iter().last();
                let path = target.map_or_else(Vec::new, |target| segments(file.text(target)));
                let Some(last) = path.last() else {
                    return ControlFlow::Continue(Walk::Skip);
                };
                let full = path.join(".");
                if wanted.contains(last) {
                    uses.import(full.clone(), line);
                }
                if node.kind() == "namespace_alias_definition" {
                    let name = node.child_by_field_name("name");
                    let name = name.map(|name| file.text(name).to_owned());
                    imports.names.extend(name.map(|name| (name, full)));
                } else if has_token(node, "namespace") {
                    imports.spaces.push((full, line));
                } else {
                    imports.names.insert(last.clone(), full);
                }
                return ControlFlow::Continue(Walk::Skip);
            }
            "qualified_identifier" => {
                let is_inner = ancestors
                    .last()
                    .is_some_and(|parent| parent.kind() == "qualified_identifier");
                if !is_inner {
                    let (path, is_absolute) = qualified_path(file, node);
                    found.push((path, is_absolute, line, spaces.prefixes(true)));
                }
            }
            "identifier" | "type_identifier" if wanted.contains(file.text(node)) => {
                match ancestors.last() {
                    Some(parent) if is_part(*parent) => {}
                    Some(parent) if is_declared(*parent, node) => {
                        bound.insert(file.text(node));
                    }
                    _ => {
                        let path = vec![file.text(node).to_owned()];
                        found.push((path, false, line, spaces.prefixes(true)));
                    }
                }
            }
            _ => {}
        }
        ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    for (path, is_absolute, line, prefixes) in found {
        if path.len() == 1 && !is_absolute && bound.contains(path[0].as_str()) {
            continue;
        }
        let prefixes = match is_absolute {
            true => vec![String::new()],
            false => prefixes,
        };
        // `lib::Rate::A` は、`lib::Rate` も指す。
        let Some(end) = path.iter().rposition(|name| wanted.contains(name)) else {
            continue;
        };
        uses.name(
            imports.candidates(&prefixes, &path[..end], &path[end]),
            line,
        );
    }
    uses
}

/// `lib::Rate::A` の名前と、先頭に `::` があるか。
fn qualified_path(file: &File<'_, '_>, node: Node<'_>) -> (Vec<String>, bool) {
    let is_absolute = node.child_by_field_name("scope").is_none();
    let mut path = Vec::new();
    let mut current = node;
    loop {
        let name = |node: Node<'_>| match node.child_by_field_name("name") {
            // `vector<int>` の、型の引数を除いた名前。
            Some(name) if node.kind().starts_with("template_") => file.text(name).to_owned(),
            _ => file.text(node).to_owned(),
        };
        if current.kind() != "qualified_identifier" {
            path.push(name(current));
            return (path, is_absolute);
        }
        path.extend(current.child_by_field_name("scope").map(name));
        let Some(next) = current.child_by_field_name("name") else {
            return (path, is_absolute);
        };
        current = next;
    }
}

/// `a::b` の一部として読む名前か。
fn is_part(parent: Node<'_>) -> bool {
    matches!(
        parent.kind(),
        "qualified_identifier" | "destructor_name" | "dependent_name"
    )
}

/// `parent` の中の `node` が、宣言する名前か。
fn is_declared(parent: Node<'_>, node: Node<'_>) -> bool {
    let is = |field| {
        parent
            .child_by_field_name(field)
            .is_some_and(|part| part.id() == node.id())
    };
    match parent.kind() {
        "class_specifier" | "struct_specifier" | "union_specifier" | "enum_specifier" => {
            is("name") && parent.child_by_field_name("body").is_some()
        }
        "reference_declarator"
        | "parenthesized_declarator"
        | "type_parameter_declaration"
        | "optional_type_parameter_declaration"
        | "structured_binding_declarator" => true,
        "alias_declaration" | "enumerator" | "concept_definition" => is("name"),
        _ => {
            let mut cursor = parent.walk();
            parent
                .children_by_field_name("declarator", &mut cursor)
                .any(|part| part.id() == node.id())
        }
    }
}
