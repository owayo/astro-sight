//! Zig。局所の名前は、外側の宣言と同じ綴りにできない。
//!
//! だから、引数か変数に隠れた裸の名前も、ファイルの直下に同じ名前の関数があるときの裸の名前も、別のファイルの
//! 関数を指さない。`rates.convert` は、取り込んだファイルの関数でありうるので残す。

use tree_sitter::Node;

use super::{Reader, enclosing, is_field, named_children};

pub(super) fn visit(reader: &mut Reader<'_, '_>, node: Node<'_>, ancestors: &[Node<'_>]) {
    let parent = ancestors.last().copied();
    match node.kind() {
        "container_field" => {
            if let Some(name) = node.child_by_field_name("name") {
                reader.not_callable(name);
            }
        }
        "function_declaration" => {
            let list = named_children(node)
                .into_iter()
                .find(|child| child.kind() == "parameters");
            for parameter in list.map_or(Vec::new(), named_children) {
                if let Some(name) = parameter.child_by_field_name("name") {
                    reader.variable(name, name.end_byte()..node.end_byte());
                }
            }
            if parent.is_some_and(|parent| parent.kind() == "source_file")
                && let Some(name) = node
                    .child_by_field_name("name")
                    .and_then(|name| reader.wanted(name))
            {
                reader.own_functions.insert(name);
            }
        }
        // `if (opt) |convert| { … }`
        "payload" => {
            if let Some(statement) = parent {
                for name in named_children(node) {
                    reader.variable(name, name.end_byte()..statement.end_byte());
                }
            }
        }
        "variable_declaration" => {
            let parts = named_children(node);
            let name = parts.first().filter(|name| name.kind() == "identifier");
            let block = parent.filter(|parent| parent.kind() == "block");
            if let (Some(&name), Some(block)) = (name, block) {
                let value = parts.last().copied().filter(|value| *value != name);
                let range = node.end_byte()..block.end_byte();
                // `const convert = rates.convert;` は、変えた関数の別名かもしれない。
                if reader.mentions(value, name) {
                    reader.unknown(name, range);
                } else {
                    reader.variable(name, range);
                }
            }
        }
        "identifier" => {
            let Some(parent) = parent else {
                return;
            };
            if parent.kind() != "field_expression" || !is_field(parent, "member", node) {
                reader.bare(node, 0);
                return;
            }
            // `Row{ .convert = 1 }` の `.convert`。
            let is_initialized = parent.child_by_field_name("object").is_none()
                && enclosing(ancestors, &["assignment_expression"])
                    .is_some_and(|assignment| is_field(assignment, "left", parent));
            if is_initialized {
                reader.not_callable(node);
            }
        }
        _ => {}
    }
}
