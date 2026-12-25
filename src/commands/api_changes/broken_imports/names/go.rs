//! Go: フォルダの経路で import し、package 句の名前か、付けた別名で指す。
//!
//! 修飾名は `フォルダ:package の名前.宣言の名前` とする。別名を付けた import からは package の名前に依らずに
//! 指せるので、package の名前を `*` にしたものも持つ。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::declared::{Reader, SPACE};
use super::{Candidate, Declared, File, Trees, Uses, Wanted};
use crate::engine::go_scope::{GoFile, GoName, package_name};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

fn directory(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(directory, _)| directory)
}

fn is_test(path: &str) -> bool {
    path.ends_with("_test.go")
}

/// 変更後の木で、Go のファイルのあるフォルダ。
pub(super) fn packages(trees: &Trees<'_>) -> HashSet<String> {
    let files = trees.files().iter();
    files
        .filter(|path| path.ends_with(".go") && !is_test(path))
        .map(|path| format!("{}:", directory(path)))
        .collect()
}

pub(super) fn declare_package(reader: &mut Reader<'_, '_, '_>) {
    let path = reader.file.path;
    if !is_test(path) {
        let directory = directory(path);
        let label = if directory.is_empty() { "." } else { directory };
        reader.found.names.push(Declared {
            full: format!("{directory}:"),
            name: label.to_owned(),
            label: label.to_owned(),
            kind: SPACE,
            is_minor: false,
        });
    }
}

/// ファイル直下の宣言。小文字の名前は、`impact` が追う。
pub(super) fn declare(reader: &mut Reader<'_, '_, '_>, node: Node<'_>, kind: &'static str) {
    let file = reader.file;
    let Some(package) = package_name(file.root, file.source).filter(|_| !is_test(file.path)) else {
        return;
    };
    let mut names = Vec::new();
    let mut open = vec![node];
    while let Some(node) = open.pop() {
        let mut cursor = node.walk();
        if node.kind() == "function_declaration" || node.kind().ends_with("_spec") {
            names.extend(node.children_by_field_name("name", &mut cursor));
        } else if node.kind() == "type_alias" {
            names.extend(node.child_by_field_name("name"));
        } else {
            open.extend(node.named_children(&mut cursor));
        }
    }
    let directory = directory(file.path);
    for name in names.into_iter().map(|name| file.text(name)) {
        for package in [package.as_str(), "*"] {
            reader.found.names.push(Declared {
                full: format!("{directory}:{package}.{name}"),
                name: name.to_owned(),
                label: format!("{package}.{name}"),
                kind,
                is_minor: !name.starts_with(char::is_uppercase),
            });
        }
    }
}

/// `path` のファイルを含むモジュールの、フォルダと経路。
fn module(file: &File<'_, '_>) -> Option<(String, String)> {
    let mut directory = directory(file.path);
    loop {
        let path = match directory.is_empty() {
            true => "go.mod".to_owned(),
            false => format!("{directory}/go.mod"),
        };
        if let Ok(text) = std::fs::read_to_string(file.dir.join(path)) {
            let mut lines = text.lines();
            let name = lines.find_map(|line| line.trim().strip_prefix("module "))?;
            let name = name.split("//").next()?.trim().trim_matches('"');
            return Some((directory.to_owned(), name.to_owned()));
        }
        if directory.is_empty() {
            return None;
        }
        directory = self::directory(directory);
    }
}

struct Import {
    directory: String,
    line: usize,
}

pub(super) fn uses(file: &File<'_, '_>, wanted: &Wanted) -> Uses {
    let mut uses = Uses::default();
    let module = module(file);
    let resolve = |path: &str| {
        let (directory, name) = module.as_ref()?;
        let rest = path.strip_prefix(name.as_str())?;
        let rest = match rest.strip_prefix('/') {
            Some(rest) => rest,
            None if rest.is_empty() => "",
            None => return None,
        };
        Some(match (directory.is_empty(), rest.is_empty()) {
            (true, _) => rest.to_owned(),
            (false, true) => directory.clone(),
            (false, false) => format!("{directory}/{rest}"),
        })
    };
    let mut aliases: HashMap<String, Import> = HashMap::new();
    let mut named: Vec<Import> = Vec::new();
    let mut dotted: Vec<Import> = Vec::new();
    let names = GoFile::read(file.root, file.source, |name| wanted.contains(name));
    let mut found: Vec<(Node<'_>, Option<Node<'_>>)> = Vec::new();
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(file.root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        match node.kind() {
            "import_spec" => {
                let path = node.child_by_field_name("path");
                let path = path.map(|path| file.text(path).trim_matches(['"', '`']));
                if let Some(directory) = path.and_then(resolve) {
                    let line = node.start_position().row;
                    uses.import(format!("{directory}:"), line);
                    let import = Import { directory, line };
                    let name = node.child_by_field_name("name");
                    match name.map(|name| (name.kind(), file.text(name))) {
                        None => named.push(import),
                        Some(("dot", _)) => dotted.push(import),
                        Some(("package_identifier", name)) => {
                            aliases.insert(name.to_owned(), import);
                        }
                        Some(_) => {}
                    }
                }
                return ControlFlow::Continue(Walk::Skip);
            }
            "identifier" | "type_identifier" | "field_identifier"
                if wanted.contains(file.text(node)) =>
            {
                let parent = ancestors.last().copied();
                let qualifier = parent.and_then(|parent| {
                    let field = match parent.kind() {
                        "selector_expression" => "operand",
                        "qualified_type" => "package",
                        _ => return None,
                    };
                    parent
                        .child_by_field_name(field)
                        .filter(|part| part.id() != node.id())
                });
                if qualifier.is_some() || names.name_at(node.start_position()) == Some(GoName::Bare)
                {
                    found.push((node, qualifier));
                }
            }
            _ => {}
        }
        ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    let own = names.package.map(|package| (directory(file.path), package));
    for (node, qualifier) in found {
        let name = file.text(node);
        let through = |import: &Import, package: &str| Candidate {
            full: format!("{}:{package}.{name}", import.directory),
            via: Some(import.line),
        };
        let candidates: Vec<Candidate> = match qualifier {
            Some(qualifier) => {
                let qualifier = file.text(qualifier);
                match aliases.get(qualifier) {
                    Some(import) => vec![through(import, "*")],
                    None => named.iter().map(|one| through(one, qualifier)).collect(),
                }
            }
            None => {
                let own = own.iter().map(|(directory, package)| Candidate {
                    full: format!("{directory}:{package}.{name}"),
                    via: None,
                });
                own.chain(dotted.iter().map(|one| through(one, "*")))
                    .collect()
            }
        };
        uses.name(candidates, node.start_position().row);
    }
    uses
}
