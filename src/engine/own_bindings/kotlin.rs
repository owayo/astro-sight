//! Kotlin。変数と関数は、使う形で分かれる。
//!
//! 関数の名前を書けるのは、呼び出しの前・`::convert`・中置の呼び出しだけ。局所の `val convert` があっても
//! `convert(1)` は関数を探すので、呼び出しの形は変数では外さない。修飾の無い呼び出しは、パッケージと import で
//! 届くかを決める。

use tree_sitter::Node;

use super::{Import, Place, Reader, named_children};

pub(super) fn visit(reader: &mut Reader<'_, '_>, node: Node<'_>, ancestors: &[Node<'_>]) {
    let outer = |depth: usize| ancestors.iter().rev().nth(depth).copied();
    match node.kind() {
        "source_file" => {
            let name = package(node, reader.source);
            let imports = imports(node, reader.source);
            reader.found.places.push(Place {
                name,
                imports,
                ..Place::default()
            });
        }
        // `"$convert"` は、変数を読む。
        "interpolated_identifier" => {
            reader.not_callable(node);
            return;
        }
        "simple_identifier" => {}
        _ => return,
    }
    let Some(parent) = outer(0) else {
        return;
    };
    let is_first = |outer: Node<'_>, node: Node<'_>| named_children(outer).first() == Some(&node);
    match parent.kind() {
        "call_expression" => unqualified(reader, node),
        "callable_reference" => {
            // `row::convert` は、`row` の型のメソッドか拡張関数。
            if named_children(parent).len() == 1 {
                unqualified(reader, node);
            }
        }
        // `row convert 1`
        "infix_expression" if !is_infix_function(parent, node) => reader.not_callable(node),
        "navigation_suffix" => {
            let is_called = outer(1).zip(outer(2)).is_some_and(|(path, call)| {
                call.kind() == "call_expression" && is_first(call, path)
            });
            if !is_called {
                reader.not_callable(node);
            }
        }
        "function_declaration" => {
            if outer(1).is_some_and(|outer| outer.kind() == "source_file") {
                if reader.wanted(node).is_some() {
                    reader.found.declared.insert(node.start_position(), 0);
                }
            } else {
                reader.not_free(node);
            }
        }
        "infix_expression" | "identifier" => {}
        _ => reader.not_callable(node),
    }
}

fn unqualified(reader: &mut Reader<'_, '_>, name: Node<'_>) {
    if reader.wanted(name).is_some() {
        reader.found.unqualified.insert(name.start_position(), 0);
    }
}

fn is_infix_function(expression: Node<'_>, name: Node<'_>) -> bool {
    named_children(expression).get(1) == Some(&name)
}

/// ファイルのパッケージ。書いていなければ空。
pub(super) fn package(root: Node<'_>, source: &[u8]) -> String {
    let header = named_children(root)
        .into_iter()
        .find(|child| child.kind() == "package_header");
    header.map_or(String::new(), |header| path(header, source).join("."))
}

/// `import demo.shop.convert as conv` の `demo`・`shop`・`convert`。
fn path(header: Node<'_>, source: &[u8]) -> Vec<String> {
    let identifier = named_children(header)
        .into_iter()
        .find(|child| child.kind() == "identifier");
    let words = identifier.map_or(Vec::new(), named_children);
    words
        .into_iter()
        .filter_map(|word| word.utf8_text(source).ok())
        .map(|word| word.trim_matches('`').to_owned())
        .collect()
}

fn imports(root: Node<'_>, source: &[u8]) -> Vec<Import> {
    let mut found = Vec::new();
    for list in named_children(root) {
        if list.kind() != "import_list" {
            continue;
        }
        for header in named_children(list) {
            let mut path = path(header, source);
            let mut cursor = header.walk();
            let is_all = header
                .children(&mut cursor)
                .any(|child| child.kind() == "wildcard_import" || child.kind() == ".*");
            let is_all = is_all
                || header
                    .utf8_text(source)
                    .is_ok_and(|text| text.contains('*'));
            if is_all {
                found.push(Import::All(path.join(".")));
                continue;
            }
            let Some(name) = path.pop() else {
                continue;
            };
            let alias = named_children(header)
                .into_iter()
                .find(|child| child.kind() == "import_alias")
                .and_then(|alias| named_children(alias).first().copied())
                .and_then(|alias| alias.utf8_text(source).ok());
            found.push(Import::One {
                place: path.join("."),
                local: alias.map_or_else(|| name.clone(), str::to_owned),
                name,
            });
        }
    }
    found
}
