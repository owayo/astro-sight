//! C#: `using` で名前空間を取り込み、囲む名前空間の宣言は、内側から順に探す。

use std::collections::HashSet;
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::declared::segments;
use super::scope::{Imports, MAX_NAMES, Place, Spaces};
use super::{File, Uses, Wanted};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

pub(super) fn uses(file: &File<'_, '_>, wanted: &Wanted) -> Uses {
    let mut uses = Uses::default();
    let mut imports = Imports::default();
    let mut spaces = Spaces::default();
    let mut bound: HashSet<&str> = HashSet::new();
    let mut found = Vec::new();
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(file.root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        spaces.leave(depth);
        match node.kind() {
            "using_directive" => {
                read_using(file, node, &spaces, wanted, &mut imports, &mut uses);
                return ControlFlow::Continue(Walk::Skip);
            }
            "file_scoped_namespace_declaration" | "namespace_declaration" => {
                let name = node.child_by_field_name("name");
                let names = name.map_or_else(Vec::new, |name| segments(file.text(name)));
                match node.kind() {
                    "namespace_declaration" => spaces.enter(depth, names),
                    _ => spaces.file = names,
                }
            }
            "identifier" if wanted.contains(file.text(node)) => {
                let name = file.text(node);
                match place(file, node, &ancestors) {
                    Place::Declared => {
                        bound.insert(name);
                    }
                    Place::Value => {}
                    Place::Named(left) => {
                        let line = node.start_position().row;
                        found.push((name, left, line, spaces.prefixes(true)));
                    }
                }
            }
            _ => {}
        }
        ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    for (name, left, line, prefixes) in found {
        // `global::Lib.Calc`。
        let is_absolute = left.first().is_some_and(|first| first == "global");
        let left = left.get(usize::from(is_absolute)..).unwrap_or_default();
        if left.is_empty() && !is_absolute && bound.contains(name) {
            continue;
        }
        let prefixes = match is_absolute {
            true => vec![String::new()],
            false => prefixes,
        };
        uses.name(imports.candidates(&prefixes, left, name), line);
        if let Some(last) = uses
            .list
            .last_mut()
            .filter(|_| left.is_empty() && !is_absolute)
        {
            last.bare = Some(name.to_owned());
        }
    }
    uses
}

fn read_using(
    file: &File<'_, '_>,
    node: Node<'_>,
    spaces: &Spaces,
    wanted: &Wanted,
    imports: &mut Imports,
    uses: &mut Uses,
) {
    let line = node.start_position().row;
    let alias = node.child_by_field_name("name");
    let mut cursor = node.walk();
    let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
    let has = |kind: &str| children.iter().any(|child| child.kind() == kind);
    let target = children
        .iter()
        .filter(|child| child.is_named() && Some(child.id()) != alias.map(|alias| alias.id()))
        .find(|child| !child.is_extra());
    let Some(target) = target else {
        return;
    };
    let mut path = segments(file.text(*target));
    if path.first().is_some_and(|first| first == "global") {
        path.remove(0);
    }
    let Some(last) = path.last().cloned() else {
        return;
    };
    let full = path.join(".");
    // 名前空間の中に書いた `using` は、囲む名前空間からの経路でも指せる。
    let prefixes = spaces.prefixes(true);
    if wanted.contains(&last) {
        uses.import(full.clone(), line);
        if let Some(using) = uses.list.last_mut() {
            let inner = prefixes.iter().filter(|prefix| !prefix.is_empty());
            let inner = inner.map(|prefix| super::Candidate {
                full: format!("{prefix}{full}"),
                via: None,
            });
            using.candidates.splice(0..0, inner);
        }
    }
    if let Some(alias) = alias {
        imports.names.insert(file.text(alias).to_owned(), full);
    } else if has("static") {
        // メンバーだけを取り込む。
    } else if has("global") {
        uses.global.push((full, line));
    } else {
        imports.spaces.push((full, line));
    }
}

/// `A.B` のように、名前だけを並べた式。`global::` は、先頭に `global` を置く。
fn names(file: &File<'_, '_>, node: Node<'_>) -> Option<Vec<String>> {
    let mut names = Vec::new();
    let mut current = node;
    while names.len() <= MAX_NAMES {
        let (left, name) = match current.kind() {
            "identifier" => {
                names.push(file.text(current).to_owned());
                names.reverse();
                return Some(names);
            }
            "generic_name" => {
                current = current.named_child(0)?;
                continue;
            }
            "qualified_name" => ("qualifier", "name"),
            "member_access_expression" => ("expression", "name"),
            "alias_qualified_name" => ("alias", "name"),
            _ => return None,
        };
        let name = current.child_by_field_name(name)?;
        names.push(segments(file.text(name)).into_iter().next()?);
        current = current.child_by_field_name(left)?;
    }
    None
}

fn place(file: &File<'_, '_>, node: Node<'_>, ancestors: &[Node<'_>]) -> Place {
    let mut node = node;
    let mut ancestors = ancestors;
    // `ICalc<int>` は、全体で 1 つの名前。
    if let Some((parent, outer)) = ancestors.split_last()
        && parent.kind() == "generic_name"
    {
        node = *parent;
        ancestors = outer;
    }
    let Some(parent) = ancestors.last() else {
        return Place::Value;
    };
    let is = |field| {
        parent
            .child_by_field_name(field)
            .is_some_and(|part| part.id() == node.id())
    };
    let left = match parent.kind() {
        "qualified_name" if is("name") => "qualifier",
        "member_access_expression" if is("name") => "expression",
        "alias_qualified_name" if is("name") => "alias",
        "alias_qualified_name" => return Place::Value,
        // `[Calc]` は、`CalcAttribute` も指す。
        "attribute" => return Place::Value,
        "argument" | "name_colon" | "name_equals" if is("name") => return Place::Value,
        "name_colon" | "name_equals" | "goto_statement" => return Place::Value,
        // `new Report { Calc = 1 }` の `Calc`。
        "assignment_expression"
            if is("left")
                && ancestors
                    .iter()
                    .nth_back(1)
                    .is_some_and(|outer| outer.kind() == "initializer_expression") =>
        {
            return Place::Value;
        }
        _ if is("name") => return Place::Declared,
        _ => return Place::Named(Vec::new()),
    };
    match parent
        .child_by_field_name(left)
        .and_then(|left| names(file, left))
    {
        Some(left) => Place::Named(left),
        None => Place::Value,
    }
}
