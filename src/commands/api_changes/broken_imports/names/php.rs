//! PHP: `use` で付けた名前か、今の名前空間からの経路で指す。先頭の `\` は、いちばん外を表す。
//!
//! 使わない `use` は実行しても壊れないので、付けた名前を使っているときだけ、`use` の行を出す。

use std::collections::{BTreeMap, HashMap};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::declared::{CONSTANT, FUNCTION, Reader, segments};
use super::{Candidate, Declared, File, Uses, Wanted};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

/// 名前の表。
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Table {
    Class,
    Function,
    Constant,
}

impl Table {
    /// 修飾名。大文字と小文字は、定数でだけ区別する。
    fn full(self, path: &[String]) -> String {
        let path = path.join(".");
        match self {
            Self::Class => path.to_ascii_lowercase(),
            Self::Function => format!("{}{FUNCTION}", path.to_ascii_lowercase()),
            Self::Constant => format!("{path}{CONSTANT}"),
        }
    }
}

struct Alias {
    path: Vec<String>,
    line: usize,
}

pub(super) fn uses(file: &File<'_, '_>, wanted: &Wanted) -> Uses {
    let mut space: Vec<String> = Vec::new();
    let mut aliases: HashMap<(Table, String), Alias> = HashMap::new();
    // 使っている `use` の行と、その先。
    let mut used: BTreeMap<usize, String> = BTreeMap::new();
    let mut uses = Uses::default();
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(file.root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        match node.kind() {
            "namespace_definition" => {
                let name = node.child_by_field_name("name");
                space = name.map_or_else(Vec::new, |name| segments(file.text(name)));
                aliases.clear();
            }
            "namespace_use_declaration" => {
                read_use(file, node, &mut aliases);
                return ControlFlow::Continue(Walk::Skip);
            }
            "name" | "qualified_name" => {
                let table = ancestors.last().and_then(|parent| table_of(*parent, node));
                if let Some(table) = table {
                    let text = file.text(node);
                    let path = segments(text);
                    let is_wanted = path.last().is_some_and(|name| wanted.contains(name));
                    let line = node.start_position().row;
                    let first = path.first().map(|first| first.to_ascii_lowercase());
                    // 修飾した名前の先頭は、クラスの表で引く。
                    let key = match path.len() {
                        1 => (table, first.unwrap_or_default()),
                        _ => (Table::Class, first.unwrap_or_default()),
                    };
                    if text.starts_with('\\') {
                        if is_wanted {
                            uses.name(vec![of(table.full(&path))], line);
                        }
                    } else if let Some(alias) = aliases.get(&key) {
                        if path.len() == 1 {
                            used.insert(alias.line, table.full(&alias.path));
                        } else if is_wanted {
                            let rest = path.iter().skip(1);
                            let full: Vec<String> =
                                alias.path.iter().chain(rest).cloned().collect();
                            uses.name(vec![of(table.full(&full))], line);
                        }
                    } else if is_wanted && (table == Table::Class || path.len() > 1) {
                        // 修飾の無い関数と定数は、無ければ組み込みのものを指す。
                        let full: Vec<String> = space.iter().chain(&path).cloned().collect();
                        uses.name(vec![of(table.full(&full))], line);
                    }
                }
                return ControlFlow::Continue(Walk::Skip);
            }
            _ => {}
        }
        ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    for (line, full) in used {
        uses.import(full, line);
    }
    uses
}

fn of(full: String) -> Candidate {
    Candidate { full, via: None }
}

/// `parent` に書いた名前 `node` の表。宣言の名前などは `None`。
fn table_of(parent: Node<'_>, node: Node<'_>) -> Option<Table> {
    let is_first = || {
        parent
            .named_child(0)
            .is_some_and(|first| first.id() == node.id())
    };
    let is = |field| {
        parent
            .child_by_field_name(field)
            .is_some_and(|part| part.id() == node.id())
    };
    match parent.kind() {
        "named_type"
        | "object_creation_expression"
        | "base_clause"
        | "class_interface_clause"
        | "use_declaration"
        | "attribute" => Some(Table::Class),
        "scoped_call_expression" | "scoped_property_access_expression" => {
            is("scope").then_some(Table::Class)
        }
        "class_constant_access_expression" => is_first().then_some(Table::Class),
        "binary_expression" if is("right") => {
            let operator = parent.child_by_field_name("operator");
            let is_instance = operator.is_some_and(|operator| operator.kind() == "instanceof");
            Some(if is_instance {
                Table::Class
            } else {
                Table::Constant
            })
        }
        "function_call_expression" => is("function").then_some(Table::Function),
        "binary_expression"
        | "return_statement"
        | "argument"
        | "assignment_expression"
        | "echo_statement"
        | "expression_statement"
        | "parenthesized_expression"
        | "array_element_initializer"
        | "conditional_expression" => Some(Table::Constant),
        _ => None,
    }
}

fn read_use(
    file: &File<'_, '_>,
    declaration: Node<'_>,
    aliases: &mut HashMap<(Table, String), Alias>,
) {
    let table = |node: Node<'_>| {
        let mut cursor = node.walk();
        node.children(&mut cursor)
            .find_map(|child| match child.kind() {
                "function" => Some(Table::Function),
                "const" => Some(Table::Constant),
                _ => None,
            })
    };
    let outer = table(declaration);
    let mut prefix = Vec::new();
    let mut open = vec![declaration];
    while let Some(node) = open.pop() {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "namespace_name" if node.id() == declaration.id() => {
                    prefix = segments(file.text(child));
                }
                "namespace_use_group" => open.push(child),
                "namespace_use_clause" => {
                    let alias = child.child_by_field_name("alias");
                    let name = child.named_child(0);
                    let Some(name) = name.map(|name| segments(file.text(name))) else {
                        continue;
                    };
                    let path: Vec<String> = prefix.iter().cloned().chain(name).collect();
                    let local = alias.map(|alias| file.text(alias).to_owned());
                    let Some(local) = local.or_else(|| path.last().cloned()) else {
                        continue;
                    };
                    let table = table(child).or(outer).unwrap_or(Table::Class);
                    let line = child.start_position().row;
                    aliases.insert((table, local.to_ascii_lowercase()), Alias { path, line });
                }
                _ => {}
            }
        }
    }
}

/// `class_alias("Core\\Calc", "Lib\\Calc")` で付けた名前。
pub(super) fn declare_aliases(reader: &mut Reader<'_, '_, '_>) {
    let file = reader.file;
    if memchr::memmem::find(file.source, b"class_alias").is_none() {
        return;
    }
    let mut found = Vec::new();
    let _: ControlFlow<()> = walk_preorder(file.root, Children::Named, |node, _| {
        if node.kind() == "function_call_expression"
            && let Some(name) = node.child_by_field_name("function")
            && file.text(name).trim_start_matches('\\') == "class_alias"
            && let Some(arguments) = node.child_by_field_name("arguments")
            && let Some(alias) = arguments.named_child(1)
        {
            let text = file.text(alias).trim_matches(['"', '\'']);
            found.push(segments(text));
        }
        ControlFlow::Continue(Walk::Descend)
    });
    for path in found {
        let label = path.join("\\");
        reader.found.names.push(Declared {
            full: Table::Class.full(&path),
            name: label.clone(),
            label,
            kind: "class",
            is_minor: true,
        });
    }
}
