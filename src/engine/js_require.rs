//! `require("./rates")` と `await import("./rates")` で受けたもの。

use tree_sitter::Node;

use crate::engine::js_string::{decoded, quoted_contents};

/// 取り込む先と、その公開名。公開名が無ければ、モジュール全体。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Required {
    pub(crate) specifier: String,
    pub(crate) name: Option<String>,
}

/// `value` が `require("./rates")` か `await import("./rates")` で、その直後の属性が 1 つまでなら、受けるもの。
pub(crate) fn required(value: Node<'_>, source: &[u8]) -> Option<Required> {
    let mut current = value;
    let mut name = None;
    loop {
        current = match current.kind() {
            "parenthesized_expression" | "await_expression" => current.named_child(0)?,
            "member_expression" if name.is_none() => {
                let property = current.child_by_field_name("property")?;
                name = Some(property.utf8_text(source).ok()?.to_owned());
                current.child_by_field_name("object")?
            }
            "call_expression" => break,
            _ => return None,
        };
    }
    let function = current.child_by_field_name("function")?.utf8_text(source);
    let arguments = current.child_by_field_name("arguments")?;
    let module = arguments.named_child(0)?;
    let is_import = matches!(function, Ok("require" | "import"));
    if !is_import || module.kind() != "string" || arguments.named_child(1).is_some() {
        return None;
    }
    let specifier = decoded(quoted_contents(module.utf8_text(source).ok()?)?)?;
    Some(Required {
        specifier: specifier.into_owned(),
        name,
    })
}

/// `required` を `target` で受けた名前と、その指すもの。`{ convert: toYen }` なら、`toYen` と `convert`。
pub(crate) fn bindings<'t>(
    target: Node<'t>,
    required: &Required,
    source: &[u8],
) -> Vec<(Node<'t>, Required)> {
    if target.kind() == "identifier" {
        return vec![(target, required.clone())];
    }
    if target.kind() != "object_pattern" || required.name.is_some() {
        return Vec::new();
    }
    let mut cursor = target.walk();
    target
        .named_children(&mut cursor)
        .filter_map(|entry| {
            let (key, local) = match entry.kind() {
                "shorthand_property_identifier_pattern" => (entry, entry),
                "object_assignment_pattern" => {
                    let name = entry.child_by_field_name("left")?;
                    (name, name)
                }
                "pair_pattern" => (
                    entry.child_by_field_name("key")?,
                    entry.child_by_field_name("value")?,
                ),
                _ => return None,
            };
            let local = match local.kind() {
                "assignment_pattern" => local.child_by_field_name("left")?,
                _ => local,
            };
            let is_name = matches!(
                local.kind(),
                "identifier" | "shorthand_property_identifier_pattern"
            );
            let required = Required {
                specifier: required.specifier.clone(),
                name: Some(property_name(key, source)?),
            };
            is_name.then_some((local, required))
        })
        .collect()
}

/// 属性かキーの名前。計算したキーなら `None`。
pub(crate) fn property_name(key: Node<'_>, source: &[u8]) -> Option<String> {
    let text = key.utf8_text(source).ok()?;
    let name = match key.kind() {
        "string" => decoded(quoted_contents(text)?)?,
        "property_identifier"
        | "type_identifier"
        | "shorthand_property_identifier"
        | "shorthand_property_identifier_pattern" => decoded(text)?,
        _ => return None,
    };
    Some(name.into_owned())
}
