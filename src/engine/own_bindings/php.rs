//! PHP。`$convert`・`->convert` は、関数と別の名前空間にある。
//!
//! 修飾の無い呼び出しは、書いた名前空間の関数を指し、無ければ名前空間の無い関数を指す。

use tree_sitter::Node;

use super::{Import, Place, Reader, is_field, named_children};

pub(super) fn visit(reader: &mut Reader<'_, '_>, node: Node<'_>, ancestors: &[Node<'_>]) {
    match node.kind() {
        "program" => reader.found.places.push(Place::default()),
        "namespace_definition" => {
            let name = namespace(node, reader.source);
            reader.found.places.push(Place {
                falls_back: !name.is_empty(),
                name,
                ..Place::default()
            });
        }
        "namespace_use_declaration" => {
            let imports = imports(node, reader.source);
            if let Some(place) = reader.found.places.last_mut() {
                place.imports.extend(imports);
            }
        }
        "function_definition" => {
            // `if (!function_exists('convert')) { … }` の中の定義は、無いことがある。
            let is_direct = ancestors.last().is_some_and(|parent| {
                parent.kind() == "program"
                    || parent.kind() == "compound_statement"
                        && ancestors
                            .iter()
                            .rev()
                            .nth(1)
                            .is_some_and(|outer| outer.kind() == "namespace_definition")
            });
            if let Some(name) = node.child_by_field_name("name").filter(|_| is_direct) {
                let name = reader.text(name).to_ascii_lowercase();
                if let Some(place) = reader.found.places.last_mut() {
                    place.functions.insert(name);
                }
            }
        }
        "name" => {
            if let Some(&parent) = ancestors.last() {
                name(reader, node, parent);
            }
        }
        _ => {}
    }
}

fn name(reader: &mut Reader<'_, '_>, node: Node<'_>, parent: Node<'_>) {
    let is = |field: &str| is_field(parent, field, node);
    match parent.kind() {
        "variable_name" | "const_element" => reader.not_callable(node),
        "member_access_expression" | "nullsafe_member_access_expression" if is("name") => {
            reader.not_callable(node);
        }
        "class_constant_access_expression" if named_children(parent).last() == Some(&node) => {
            reader.not_callable(node);
        }
        // 名前付き引数。
        "argument" if is("name") => reader.not_callable(node),
        "member_call_expression" | "nullsafe_member_call_expression" | "scoped_call_expression"
            if is("name") =>
        {
            reader.not_free(node);
        }
        "function_call_expression" if is("function") && reader.wanted(node).is_some() => {
            // `namespace A;` は、次の `namespace` まで続く。
            let index = reader.found.places.len() - 1;
            reader
                .found
                .unqualified
                .insert(node.start_position(), index);
        }
        "method_declaration" if is("name") => reader.not_free(node),
        "function_definition" if is("name") && reader.wanted(node).is_some() => {
            let index = reader.found.places.len() - 1;
            reader.found.declared.insert(node.start_position(), index);
        }
        _ => {}
    }
}

/// `namespace` の宣言 `definition` の、小文字にした名前。`namespace { … }` では空。
pub(super) fn namespace(definition: Node<'_>, source: &[u8]) -> String {
    let name = definition
        .child_by_field_name("name")
        .and_then(|name| name.utf8_text(source).ok());
    name.unwrap_or_default().to_ascii_lowercase()
}

/// `use function Demo\Shop\{convert as conv, other};` の関数。
fn imports(declaration: Node<'_>, source: &[u8]) -> Vec<Import> {
    let text = |node: Node<'_>| {
        let text = node.utf8_text(source).unwrap_or_default();
        text.trim_start_matches('\\').to_ascii_lowercase()
    };
    // `use Demo\Shop;` は、関数を取り込まない。
    if !declaration
        .utf8_text(source)
        .is_ok_and(|text| text.to_ascii_lowercase().contains("function"))
    {
        return Vec::new();
    }
    let mut prefix = String::new();
    let mut clauses = Vec::new();
    for child in named_children(declaration) {
        match child.kind() {
            "namespace_name" => prefix = text(child),
            "namespace_use_group" => clauses.extend(named_children(child)),
            "namespace_use_clause" => clauses.push(child),
            _ => {}
        }
    }
    let mut found = Vec::new();
    for clause in clauses {
        let alias = clause.child_by_field_name("alias");
        let written = named_children(clause).into_iter().find(|child| {
            Some(*child) != alias && matches!(child.kind(), "name" | "qualified_name")
        });
        let Some(written) = written.map(text) else {
            continue;
        };
        let path = if prefix.is_empty() {
            written
        } else {
            format!("{prefix}\\{written}")
        };
        let (place, name) = path.rsplit_once('\\').unwrap_or(("", &path));
        found.push(Import::One {
            place: place.to_owned(),
            name: name.to_owned(),
            local: alias.map_or_else(|| name.to_owned(), text),
        });
    }
    found
}
