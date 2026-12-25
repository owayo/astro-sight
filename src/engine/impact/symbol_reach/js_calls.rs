//! JavaScript・TypeScript の関数の見出しの変更で、これまでの呼び出しを直さなくてよいもの。

use tree_sitter::Node;

use crate::engine::callable_contract::bound_function;
use crate::language::LangId;

struct Function<'a> {
    /// 引数のほかの部分。`async`・`function*`・型引数・戻り値の型。
    outside: Vec<&'a str>,
    parameters: Vec<Parameter<'a>>,
}

struct Parameter<'a> {
    /// 名前か、分割代入の書き方。
    pattern: &'a str,
    is_name: bool,
    is_optional: bool,
    is_rest: bool,
    ty: Option<&'a str>,
}

/// 旧新の宣言 `old`・`new` の両方で、同じ呼び出しが使えるか。
pub(super) fn keeps_calls(
    lang: LangId,
    (old, old_source): (Node<'_>, &[u8]),
    (new, new_source): (Node<'_>, &[u8]),
) -> bool {
    let old = Function::read(old, old_source, lang);
    let new = Function::read(new, new_source, lang);
    let (Some(old), Some(new)) = (old, new) else {
        return false;
    };
    // TypeScript では、余った引数がエラーになる。
    let may_drop = lang == LangId::Javascript;
    old.outside == new.outside
        && (may_drop || old.parameters.len() <= new.parameters.len())
        && !is_reordered(&old.parameters, &new.parameters)
        && new
            .parameters
            .iter()
            .enumerate()
            .all(|(index, new)| match old.parameters.get(index) {
                Some(old) => {
                    let is_same = old.pattern == new.pattern || old.is_name && new.is_name;
                    is_same
                        && old.is_rest == new.is_rest
                        && old.ty == new.ty
                        && (new.is_optional || !old.is_optional)
                }
                None => new.is_optional || new.is_rest,
            })
}

/// 残った引数の位置が変わったか。
fn is_reordered(old: &[Parameter<'_>], new: &[Parameter<'_>]) -> bool {
    old.iter().enumerate().any(|(index, old)| {
        let place = new.iter().position(|new| new.pattern == old.pattern);
        place.is_some_and(|place| place != index)
    })
}

impl<'a> Function<'a> {
    fn read(declaration: Node<'a>, source: &'a [u8], lang: LangId) -> Option<Self> {
        let function = bound_function(declaration, lang).unwrap_or(declaration);
        let text = |node: Node<'_>| node.utf8_text(source).ok();
        let mut outside = Vec::new();
        let mut cursor = function.walk();
        for child in function.children(&mut cursor) {
            if matches!(
                child.kind(),
                "async" | "*" | "get" | "set" | "static" | "type_parameters" | "type_annotation"
            ) {
                outside.push(text(child)?);
            }
        }
        let list = function.child_by_field_name("parameters");
        let mut parameters = Vec::new();
        if let Some(list) = list {
            let mut cursor = list.walk();
            for parameter in list.named_children(&mut cursor) {
                if parameter.kind() != "comment" {
                    parameters.push(Parameter::read(parameter, source)?);
                }
            }
        } else {
            // `value => value`。
            let parameter = function.child_by_field_name("parameter")?;
            parameters.push(Parameter::read(parameter, source)?);
        }
        Some(Self {
            outside,
            parameters,
        })
    }
}

impl<'a> Parameter<'a> {
    fn read(parameter: Node<'a>, source: &'a [u8]) -> Option<Self> {
        let field = |name| parameter.child_by_field_name(name);
        let (pattern, is_optional) = match parameter.kind() {
            "assignment_pattern" => (field("left")?, true),
            "required_parameter" => (field("pattern")?, field("value").is_some()),
            "optional_parameter" => (field("pattern")?, true),
            _ => (parameter, false),
        };
        Some(Self {
            pattern: pattern.utf8_text(source).ok()?,
            is_name: pattern.kind() == "identifier",
            is_optional,
            is_rest: pattern.kind() == "rest_pattern",
            ty: field("type").and_then(|ty| ty.utf8_text(source).ok()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;

    fn keeps(old: &str, new: &str, lang: LangId) -> bool {
        let read = |parameters: &str| {
            let source = format!("{parameters} {{}}\n");
            let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
            assert!(!tree.root_node().has_error(), "{source}");
            (tree, source)
        };
        let ((old_tree, old), (new_tree, new)) = (read(old), read(new));
        keeps_calls(
            lang,
            (old_tree.root_node().named_child(0).unwrap(), old.as_bytes()),
            (new_tree.root_node().named_child(0).unwrap(), new.as_bytes()),
        )
    }

    #[test]
    fn calls_keep_working_after_harmless_header_changes() {
        for (old, new) in [
            ("function f(a, b)", "function f(x, y)"),
            ("function f(a)", "function f(a = 1)"),
            ("function f(a)", "function f(a, ...rest)"),
            ("function f(a, b)", "function f(a)"),
            ("function f({ a })", "function f({ a }, b = 1)"),
        ] {
            assert!(keeps(old, new, LangId::Javascript), "{old} -> {new}");
        }
        for (old, new) in [
            ("function f(a)", "function f(a, b)"),
            ("function f(a = 1)", "function f(a)"),
            ("function f(a, b)", "function f(b, a)"),
            ("function f(a, b)", "function f(b)"),
            ("function f(a)", "function f({ a })"),
            ("function f(a)", "async function f(a)"),
            ("function f(a)", "function* f(a)"),
            ("function f(a)", "function f(...a)"),
        ] {
            assert!(!keeps(old, new, LangId::Javascript), "{old} -> {new}");
        }
        for (old, new) in [
            ("function f(a: number, b: number)", "function f(a: number)"),
            ("function f(a: number)", "function f(a: string)"),
            (
                "function f(a: number): number",
                "function f(a: number): string",
            ),
        ] {
            assert!(!keeps(old, new, LangId::Typescript), "{old} -> {new}");
        }
    }
}
