//! 同じファイルの構造体の `self.N` を経由するメソッド呼び出しの receiver。
use super::*;
use tree_sitter::Node;

/// ファイル直下の属性のない構造体と、`Vec<...>` と書かれたタプルフィールドの番号。
/// Vec の束縛は全ファイルを読んでから確かめる。フィールドに cfg 等があれば番号を決めない。
pub(super) fn local_structs(root: Node<'_>, source: &[u8]) -> HashMap<String, Vec<usize>> {
    let mut structs = HashMap::new();
    let mut attributes = AttributeRun::default();
    for item in root.named_children(&mut root.walk()) {
        let (preceding, _) = attributes.visit(item, 0);
        if item.kind() != "struct_item" || !preceding.is_empty() {
            continue;
        }
        let Some(name) = item
            .child_by_field_name("name")
            .and_then(|n| n.utf8_text(source).ok())
        else {
            continue;
        };
        let mut fields = Vec::new();
        if item.child_by_field_name("type_parameters").is_none()
            && let Some(body) = item.child_by_field_name("body")
            && body.kind() == "ordered_field_declaration_list"
            && !body
                .named_children(&mut body.walk())
                .any(|child| child.kind() == "attribute_item")
        {
            for (index, ty) in body
                .children_by_field_name("type", &mut body.walk())
                .enumerate()
            {
                if ty.kind() == "generic_type"
                    && ty.child_by_field_name("type").is_some_and(|base| {
                        base.kind() == "type_identifier" && base.utf8_text(source) == Ok("Vec")
                    })
                {
                    fields.push(index);
                }
            }
        }
        structs.insert(name.to_owned(), fields);
    }
    structs
}

pub(super) fn plain_method(item: Node<'_>, source: &[u8]) -> bool {
    item.kind() == "function_item"
        && item.child_by_field_name("parameters").is_some_and(|p| {
            p.named_children(&mut p.walk())
                .any(|n| n.kind() == "self_parameter")
        })
        && item
            .child_by_field_name("body")
            .is_some_and(|body| stable_body(body, source))
}

pub(super) fn on_vec_field(method: Node<'_>, source: &[u8], fields: &[usize]) -> bool {
    if fields.is_empty() {
        return false;
    }
    let Some(value) = method.child_by_field_name("value") else {
        return false;
    };
    value.kind() == "field_expression"
        && value
            .child_by_field_name("value")
            .is_some_and(|base| base.kind() == "self")
        && value
            .child_by_field_name("field")
            .and_then(|n| n.utf8_text(source).ok()?.parse::<usize>().ok())
            .is_some_and(|n| fields.binary_search(&n).is_ok())
}

impl PrefixTypes<'_, '_> {
    pub(super) fn is_prelude_vec(&mut self, path: &str, scope: &[String]) -> bool {
        if !self.prelude_type("Vec")
            || !self.root_prelude("std")
            || self
                .dependencies
                .is_none_or(|names| names.contains("std") || names.contains("core"))
        {
            return false;
        }
        let version = self.version;
        let Some(PlacedFile { file, .. }) = self.placed(path) else {
            return false;
        };
        let resolver = Resolver::new(Some(version as &dyn CrateFiles), file.clone(), None, None);
        prelude_only(&resolver, &file, scope, "Vec")
    }
}
