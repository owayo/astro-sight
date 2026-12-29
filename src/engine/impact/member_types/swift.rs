//! 型を書いたクロージャが返す Swift の列挙ケース。

use std::collections::HashMap;

use tree_sitter::{Node, Point};

use super::{children, spelling};
use crate::language::LangId;

#[derive(Clone, PartialEq, Eq, Hash)]
pub(in crate::engine::impact) struct Case {
    pub(in crate::engine::impact) ty: String,
    pub(in crate::engine::impact) name: String,
    labels: Vec<String>,
}

/// クロージャの本体が呼び出し 1 つで、その変数か配列に関数型を書いたときだけ読む。
fn closure_type<'t>(call: Node<'t>, ancestors: &[Node<'t>]) -> Option<Node<'t>> {
    let [outer @ .., lambda, body] = ancestors else {
        return None;
    };
    if lambda.kind() != "lambda_literal"
        || body.kind() != "statements"
        || children(*lambda) != [*body]
        || body.named_child_count() != 1
        || body.named_child(0) != Some(call)
    {
        return None;
    }
    let (property, value) = match outer {
        [.., property, array] if array.kind() == "array_literal" => (property, array),
        [.., property] => (property, lambda),
        _ => return None,
    };
    if property.kind() != "property_declaration"
        || property.child_by_field_name("value") != Some(*value)
    {
        return None;
    }
    let [_, pattern, annotation, _] = children(*property)[..] else {
        return None;
    };
    if pattern.kind() != "pattern" || annotation.kind() != "type_annotation" {
        return None;
    }
    let ty = annotation.child_by_field_name("name")?;
    let function = match (value.kind(), ty.kind()) {
        ("array_literal", "array_type") => ty.child_by_field_name("name")?,
        ("lambda_literal", "function_type") => ty,
        _ => return None,
    };
    let result = function.child_by_field_name("name")?;
    let [name] = children(result)[..] else {
        return None;
    };
    (function.kind() == "function_type"
        && result.kind() == "user_type"
        && name.kind() == "type_identifier")
        .then_some(name)
}

pub(super) fn closure_case(
    call: Node<'_>,
    ancestors: &[Node<'_>],
    source: &[u8],
) -> Option<(Point, Case)> {
    let prefix = call.named_child(0)?;
    if prefix.kind() != "prefix_expression" {
        return None;
    }
    let name = prefix.child_by_field_name("target")?;
    if name.kind() != "simple_identifier" || &source[prefix.start_byte()..name.start_byte()] != b"."
    {
        return None;
    }
    let ty = closure_type(call, ancestors)?;
    let [_, suffix] = children(call)[..] else {
        return None;
    };
    let [args] = children(suffix)[..] else {
        return None;
    };
    if suffix.kind() != "call_suffix" || args.kind() != "value_arguments" {
        return None;
    }
    let mut labels = Vec::new();
    for arg in children(args) {
        if arg.kind() != "value_argument" || arg.child_by_field_name("value").is_none() {
            return None;
        }
        let label = arg
            .child_by_field_name("name")
            .map_or("_", |v| spelling(LangId::Swift, v, source));
        labels.push(label.to_owned());
    }
    Some((
        name.start_position(),
        Case {
            ty: spelling(LangId::Swift, ty, source).to_owned(),
            name: spelling(LangId::Swift, name, source).to_owned(),
            labels,
        },
    ))
}

fn case_labels(params: Node<'_>, source: &[u8]) -> Option<Vec<String>> {
    let mut labels = Vec::new();
    let mut label = None;
    for part in children(params) {
        match part.kind() {
            "simple_identifier" if label.is_none() => {
                label = Some(spelling(LangId::Swift, part, source))
            }
            "user_type" => labels.push(label.take().unwrap_or("_").to_owned()),
            _ => return None,
        }
    }
    (label.is_none() && !labels.is_empty()).then_some(labels)
}

/// 同じ名前のケースや関数が複数あれば、どれを指すか断定しない。
pub(super) fn declarations(root: Node<'_>, source: &[u8]) -> Vec<Case> {
    let mut found = Vec::new();
    for declaration in children(root) {
        let Some(body) = declaration
            .child_by_field_name("body")
            .filter(|v| v.kind() == "enum_class_body")
        else {
            continue;
        };
        let Some(ty) = declaration.child_by_field_name("name") else {
            continue;
        };
        let mut names = HashMap::new();
        for entry in children(body) {
            let parts = children(entry);
            for (index, &name) in parts.iter().enumerate() {
                if name.kind() != "simple_identifier" {
                    continue;
                }
                let labels = parts
                    .get(index + 1)
                    .filter(|p| entry.kind() == "enum_entry" && p.kind() == "enum_type_parameters")
                    .and_then(|p| case_labels(*p, source));
                names
                    .entry(spelling(LangId::Swift, name, source))
                    .and_modify(|labels| *labels = None)
                    .or_insert(labels);
            }
        }
        for (name, labels) in names {
            if let Some(labels) = labels {
                found.push(Case {
                    ty: spelling(LangId::Swift, ty, source).to_owned(),
                    name: name.to_owned(),
                    labels,
                });
            }
        }
    }
    found
}
