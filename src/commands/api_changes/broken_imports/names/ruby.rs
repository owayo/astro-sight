//! Ruby: 定数は、囲む `module` と `class` を内側から順に探す。`include` した module の中も探す。

use std::ops::ControlFlow;

use tree_sitter::Node;

use super::declared::segments;
use super::scope::{Imports, Spaces};
use super::{File, Uses, Wanted};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

pub(super) fn uses(file: &File<'_, '_>, wanted: &Wanted) -> Uses {
    let mut uses = Uses::default();
    let mut spaces = Spaces::default();
    let mut imports = Imports::default();
    let mut found: Vec<(Vec<String>, bool, usize, Vec<String>)> = Vec::new();
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(file.root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        spaces.leave(depth);
        match node.kind() {
            "module" | "class" => {
                let name = node.child_by_field_name("name");
                let names = name.map_or_else(Vec::new, |name| segments(file.text(name)));
                spaces.enter(depth, names);
            }
            "call" => {
                let method = node.child_by_field_name("method");
                let method = method.map(|method| file.text(method));
                let arguments = node.child_by_field_name("arguments");
                if matches!(method, Some("include" | "extend" | "prepend"))
                    && let Some(arguments) = arguments
                {
                    let mut cursor = arguments.walk();
                    for module in arguments.named_children(&mut cursor) {
                        if let Some((path, _)) = constant_path(file, module) {
                            let line = module.start_position().row;
                            imports.spaces.push((path.join("."), line));
                        }
                    }
                }
            }
            "constant" | "scope_resolution" => {
                if let Some((mut path, is_absolute)) = constant_path(file, node) {
                    let is = |kinds: &[&str], field| {
                        ancestors.last().is_some_and(|parent| {
                            let part = parent.child_by_field_name(field);
                            kinds.contains(&parent.kind())
                                && part.is_some_and(|part| part.id() == node.id())
                        })
                    };
                    // `Rational(1)` と `def Rational(value)` は、定数ではなくメソッドを指す。
                    if is(&["call"], "method") || is(&["method", "singleton_method"], "name") {
                        return ControlFlow::Continue(Walk::Skip);
                    }
                    if is(&["module", "class"], "name") || is(&["assignment"], "left") {
                        // `class Shop::Rates` の `Shop` は、宣言済みの名前を指す。
                        path.pop();
                    }
                    if !path.is_empty() {
                        let line = node.start_position().row;
                        found.push((path, is_absolute, line, spaces.prefixes(false)));
                    }
                    return ControlFlow::Continue(Walk::Skip);
                }
            }
            _ => {}
        }
        ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    for (path, is_absolute, line, prefixes) in found {
        // `Shop::Rates::LIMIT` は、途中の `Shop` と `Shop::Rates` も指す。いちばん外の、消えたものだけを出す。
        let Some(end) = path.iter().position(|name| wanted.contains(name)) else {
            continue;
        };
        let (left, name) = (&path[..end], &path[end]);
        let candidates = match is_absolute {
            true => Imports::default().candidates(&[String::new()], left, name),
            false => imports.candidates(&prefixes, left, name),
        };
        uses.name(candidates, line);
        if let Some(last) = uses.list.last_mut() {
            // `include Shop` の行が壊れていれば、それを通した利用は出さない。
            let is_include =
                |(space, row): &(String, usize)| *row == line && *space == path[..=end].join(".");
            last.is_import = imports.spaces.iter().any(is_include);
        }
    }
    uses
}

/// 定数だけを `::` で並べた名前と、先頭に `::` があるか。
fn constant_path(file: &File<'_, '_>, node: Node<'_>) -> Option<(Vec<String>, bool)> {
    let mut names = Vec::new();
    let mut current = node;
    let is_absolute = loop {
        match current.kind() {
            "constant" => {
                names.push(file.text(current).to_owned());
                break false;
            }
            "scope_resolution" => {
                let name = current.child_by_field_name("name")?;
                if name.kind() != "constant" {
                    return None;
                }
                names.push(file.text(name).to_owned());
                match current.child_by_field_name("scope") {
                    Some(scope) => current = scope,
                    None => break true,
                }
            }
            _ => return None,
        }
    };
    names.reverse();
    Some((names, is_absolute))
}
