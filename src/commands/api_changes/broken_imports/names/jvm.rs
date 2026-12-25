//! Java・Kotlin: package の名前で import し、同じ package の宣言は import なしで指す。

use std::collections::HashSet;
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::declared::segments;
use super::scope::{Imports, MAX_NAMES, Place};
use super::{File, Uses, Wanted};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

pub(super) fn uses(file: &File<'_, '_>, wanted: &Wanted) -> Uses {
    let mut uses = Uses::default();
    let mut imports = Imports::default();
    let mut package = Vec::new();
    // 同じ名前の、手元の宣言。
    let mut bound: HashSet<&str> = HashSet::new();
    let mut found: Vec<(&str, Vec<String>, usize)> = Vec::new();
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(file.root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        match node.kind() {
            "package_declaration" | "package_header" => {
                package = import_path(file, node);
                return ControlFlow::Continue(Walk::Skip);
            }
            "import_declaration" | "import_header" => {
                read_import(file, node, wanted, &mut imports, &mut uses);
                return ControlFlow::Continue(Walk::Skip);
            }
            "identifier" | "type_identifier" | "simple_identifier"
                if wanted.contains(file.text(node)) =>
            {
                let name = file.text(node);
                let place = match file.lang {
                    LangId::Kotlin => kotlin_place(file, node, &ancestors),
                    _ => java_place(file, node, &ancestors),
                };
                match place {
                    Place::Declared => {
                        bound.insert(name);
                    }
                    Place::Value => {}
                    Place::Named(left) => found.push((name, left, node.start_position().row)),
                }
            }
            _ => {}
        }
        ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    let package = match package.is_empty() {
        true => String::new(),
        false => format!("{}.", package.join(".")),
    };
    let prefixes = [package, String::new()];
    for (name, left, line) in found {
        if left.is_empty() && bound.contains(name) {
            continue;
        }
        uses.name(imports.candidates(&prefixes, &left, name), line);
    }
    uses
}

/// `package`・`import` に書いた経路。
fn import_path(file: &File<'_, '_>, node: Node<'_>) -> Vec<String> {
    let mut cursor = node.walk();
    let path = node
        .named_children(&mut cursor)
        .find(|child| matches!(child.kind(), "identifier" | "scoped_identifier"));
    path.map_or_else(Vec::new, |path| segments(file.text(path)))
}

fn read_import(
    file: &File<'_, '_>,
    node: Node<'_>,
    wanted: &Wanted,
    imports: &mut Imports,
    uses: &mut Uses,
) {
    let line = node.start_position().row;
    let mut path = import_path(file, node);
    let mut cursor = node.walk();
    let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
    let has = |kind: &str| children.iter().any(|child| child.kind() == kind);
    // Kotlin の `*` には、節が無い。
    let is_all = has("asterisk") || file.text(node).trim_end().ends_with('*');
    let alias = children.iter().find(|child| child.kind() == "import_alias");
    let alias = alias.and_then(|alias| alias.named_child(0));
    let local = alias.map(|alias| file.text(alias).to_owned());
    let local = local.or_else(|| path.last().cloned()).unwrap_or_default();
    if is_all {
        if !has("static") {
            imports.spaces.push((path.join("."), line));
        }
    } else if has("static") {
        // `import static shop.Rates.convert;` は、クラスのメンバーを取り込む。
        imports.names.insert(local, path.join("."));
        path.pop();
    } else {
        imports.names.insert(local, path.join("."));
    }
    if path.last().is_some_and(|name| wanted.contains(name)) {
        uses.import(path.join("."), line);
    }
}

/// `a.b` のように、名前だけを並べた式。
fn names(file: &File<'_, '_>, node: Node<'_>) -> Option<Vec<String>> {
    let mut names = Vec::new();
    let mut current = node;
    while names.len() <= MAX_NAMES {
        let (left, name) = match current.kind() {
            "identifier" | "type_identifier" | "simple_identifier" => {
                names.push(file.text(current).to_owned());
                names.reverse();
                return Some(names);
            }
            "field_access" => (
                current.child_by_field_name("object")?,
                current.child_by_field_name("field")?,
            ),
            "scoped_identifier" => (
                current.child_by_field_name("scope")?,
                current.child_by_field_name("name")?,
            ),
            "scoped_type_identifier" => (current.named_child(0)?, current.named_child(1)?),
            "navigation_expression" => (
                current.named_child(0)?,
                current.named_child(1)?.named_child(0)?,
            ),
            _ => return None,
        };
        names.push(file.text(name).to_owned());
        current = left;
    }
    None
}

/// `left` を修飾に書いた名前。
fn qualified(file: &File<'_, '_>, left: Option<Node<'_>>) -> Place {
    match left.and_then(|left| names(file, left)) {
        Some(left) => Place::Named(left),
        None => Place::Value,
    }
}

fn java_place(file: &File<'_, '_>, node: Node<'_>, ancestors: &[Node<'_>]) -> Place {
    let Some(parent) = ancestors.last() else {
        return Place::Value;
    };
    let is = |field| {
        parent
            .child_by_field_name(field)
            .is_some_and(|part| part.id() == node.id())
    };
    match parent.kind() {
        "field_access" if is("field") => qualified(file, parent.child_by_field_name("object")),
        "scoped_identifier" if is("name") => qualified(file, parent.child_by_field_name("scope")),
        "scoped_type_identifier" => match parent.named_child(0) {
            Some(first) if first.id() != node.id() => qualified(file, Some(first)),
            _ => Place::Named(Vec::new()),
        },
        "method_invocation" if is("name") => Place::Value,
        "method_reference" if parent.named_child(0).is_some_and(|n| n.id() != node.id()) => {
            Place::Value
        }
        "element_value_pair" if is("key") => Place::Value,
        "labeled_statement" | "break_statement" | "continue_statement" => Place::Value,
        "marker_annotation" | "annotation" => Place::Named(Vec::new()),
        "type_parameter" | "inferred_parameters" => Place::Declared,
        "lambda_expression" if is("parameters") => Place::Declared,
        _ if is("name") => Place::Declared,
        _ => Place::Named(Vec::new()),
    }
}

fn kotlin_place(file: &File<'_, '_>, node: Node<'_>, ancestors: &[Node<'_>]) -> Place {
    let [.., outer, parent] = ancestors else {
        return Place::Named(Vec::new());
    };
    match parent.kind() {
        "navigation_suffix" => qualified(file, outer.named_child(0)),
        "user_type" => {
            let mut cursor = parent.walk();
            let left = parent
                .named_children(&mut cursor)
                .take_while(|child| child.id() != node.id())
                .filter(|child| child.kind() == "type_identifier");
            Place::Named(left.map(|name| file.text(name).to_owned()).collect())
        }
        // `f(total = 1)` の `total`。
        "value_argument" if parent.named_child_count() > 1 => match parent.named_child(0) {
            Some(first) if first.id() == node.id() => Place::Value,
            _ => Place::Named(Vec::new()),
        },
        "class_declaration"
        | "object_declaration"
        | "type_alias"
        | "type_parameter"
        | "enum_entry"
        | "function_declaration"
        | "variable_declaration"
        | "parameter"
        | "class_parameter"
        | "companion_object" => Place::Declared,
        _ => Place::Named(Vec::new()),
    }
}
