//! 同じファイルの構造体のフィールドから型を確かめられるメソッド呼び出し。
use super::*;
use tree_sitter::Node;

#[derive(Default)]
pub(super) struct Fields {
    pub(super) tuple: Vec<usize>,
    elements: HashMap<String, String>,
    pub(super) is_element: bool,
}

impl Fields {
    pub(super) fn is_empty(&self) -> bool {
        self.tuple.is_empty() && self.elements.is_empty()
    }
}

fn vec_type(node: Node<'_>, source: &[u8]) -> bool {
    node.kind() == "generic_type"
        && node.child_by_field_name("type").is_some_and(|base| {
            base.kind() == "type_identifier" && base.utf8_text(source) == Ok("Vec")
        })
}

fn only_child(node: Node<'_>) -> Option<Node<'_>> {
    if node.named_child_count() == 1 {
        node.named_child(0)
    } else {
        None
    }
}

fn field_element<'a>(ty: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    let element = if vec_type(ty, source) {
        only_child(ty.child_by_field_name("type_arguments")?)?
    } else {
        let array = if ty.kind() == "reference_type" {
            ty.child_by_field_name("type")?
        } else {
            ty
        };
        if array.kind() != "array_type" {
            return None;
        }
        array.child_by_field_name("element")?
    };
    if element.kind() == "type_identifier" {
        element.utf8_text(source).ok()
    } else {
        None
    }
}

/// ファイル直下にある無条件の構造体だけを扱う。Vec の束縛は旧新の crate を読んでから確かめる。
pub(super) fn local_structs(root: Node<'_>, source: &[u8]) -> HashMap<String, Fields> {
    let mut structs = HashMap::new();
    let mut attributes = AttributeRun::default();
    // ファイルに取り込む外部 trait が iter や filter の解決を変え得る。
    let named_fields = !root.named_children(&mut root.walk()).any(|item| {
        matches!(
            item.kind(),
            "use_declaration" | "extern_crate_declaration" | "inner_attribute_item"
        )
    });
    let mut elements = HashSet::new();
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
        let mut fields = Fields::default();
        if item.child_by_field_name("type_parameters").is_none()
            && let Some(body) = item.child_by_field_name("body")
            && !body
                .named_children(&mut body.walk())
                .any(|child| child.kind() == "attribute_item")
        {
            if body.kind() == "ordered_field_declaration_list" {
                fields.tuple.extend(
                    body.children_by_field_name("type", &mut body.walk())
                        .enumerate()
                        .filter_map(|(index, ty)| vec_type(ty, source).then_some(index)),
                );
            } else if named_fields {
                for field in body.named_children(&mut body.walk()) {
                    if let Some(ident) = field
                        .child_by_field_name("name")
                        .and_then(|n| n.utf8_text(source).ok())
                        && let Some(element) = field
                            .child_by_field_name("type")
                            .and_then(|ty| field_element(ty, source))
                    {
                        fields.elements.insert(ident.to_owned(), element.to_owned());
                        elements.insert(element);
                    }
                }
            }
        }
        structs.insert(name.to_owned(), fields);
    }
    for element in elements {
        if let Some(fields) = structs.get_mut(element) {
            fields.is_element = true;
        }
    }
    structs
}

/// 単一の引数を取る filter / map のクロージャから、要素に対する直接のメソッド呼び出しを取り出す。
pub(super) fn closure_method<'a>(
    call: Node<'_>,
    source: &[u8],
    fields: &'a Fields,
) -> Option<(usize, &'a str, String)> {
    let select = call.child_by_field_name("function")?;
    let adapter = select
        .child_by_field_name("field")?
        .utf8_text(source)
        .ok()?;
    if !matches!(adapter, "map" | "filter") {
        return None;
    }
    let iter = select.child_by_field_name("value")?;
    let field = iter.child_by_field_name("function")?;
    if iter.child_by_field_name("arguments")?.named_child_count() != 0
        || field.child_by_field_name("field")?.utf8_text(source) != Ok("iter")
    {
        return None;
    }
    let receiver = field.child_by_field_name("value")?;
    if receiver.kind() != "field_expression"
        || receiver.child_by_field_name("value")?.kind() != "self"
    {
        return None;
    }
    let element = fields.elements.get(
        receiver
            .child_by_field_name("field")?
            .utf8_text(source)
            .ok()?,
    )?;
    let closure = only_child(call.child_by_field_name("arguments")?)?;
    let param = only_child(closure.child_by_field_name("parameters")?)?;
    if closure.kind() != "closure_expression" || param.kind() != "identifier" {
        return None;
    }
    let body = closure.child_by_field_name("body")?;
    let body = if body.kind() == "block" {
        only_child(body)?
    } else {
        body
    };
    let function = body.child_by_field_name("function")?;
    let value = function.child_by_field_name("value")?;
    if body.kind() != "call_expression"
        || body.child_by_field_name("arguments")?.named_child_count() != 0
        || function.kind() != "field_expression"
        || value.kind() != "identifier"
        || value.utf8_text(source).ok()? != param.utf8_text(source).ok()?
    {
        return None;
    }
    let member = function.child_by_field_name("field")?;
    Some((member.id(), element, reference_name(member, source)?))
}

pub(super) fn shared_method(item: Node<'_>, source: &[u8]) -> bool {
    item.kind() == "function_item"
        && item
            .child_by_field_name("parameters")
            .and_then(only_child)
            .is_some_and(|param| {
                param.kind() == "self_parameter" && param.utf8_text(source) == Ok("&self")
            })
}

pub(super) fn method_key(path: &str, element: &str, name: &str) -> String {
    format!("@element-method:{path}:{element}:{name}")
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
