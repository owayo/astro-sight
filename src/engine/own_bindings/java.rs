//! Java。メソッドの名前は、書ける位置が構文で決まる。変数とフィールドは別の名前空間にある。

use tree_sitter::Node;

use super::{Reader, is_field, named_children};

pub(super) fn visit(reader: &mut Reader<'_, '_>, node: Node<'_>, ancestors: &[Node<'_>]) {
    if node.kind() != "identifier" {
        return;
    }
    let Some(&parent) = ancestors.last() else {
        return;
    };
    let may_be_method = match parent.kind() {
        "method_invocation" | "method_declaration" | "annotation_type_element_declaration" => {
            is_field(parent, "name", node)
        }
        // 注釈の要素は、メソッドとして宣言する。
        "element_value_pair" => is_field(parent, "key", node),
        "method_reference" => named_children(parent).last() == Some(&node),
        // record の構成要素は、同じ名前のメソッドを作る。
        "formal_parameter" => ancestors
            .iter()
            .rev()
            .nth(2)
            .is_some_and(|owner| owner.kind() == "record_declaration"),
        "scoped_identifier" | "import_declaration" => true,
        _ => false,
    };
    if !may_be_method {
        reader.not_callable(node);
    }
}
