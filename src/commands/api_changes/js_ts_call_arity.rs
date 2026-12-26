//! JS / TS / TSX の変更済み直接呼び出しが、変更後の引数個数を満たすか確認する。

use tree_sitter::Node;

use super::ref_index::{ApiClosureCaches, parsed_ref_file};
use crate::engine::node_index::NameNodes;
use crate::language::LangId;
use crate::models::reference::SymbolReference;

#[derive(Clone, Copy)]
pub(super) struct CallContract {
    min: usize,
    max: Option<usize>,
}

fn text<'a>(node: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    std::str::from_utf8(source.get(node.byte_range())?).ok()
}

fn contains_identifier(node: Node<'_>, source: &[u8], name: &str) -> bool {
    let mut found = false;
    visit_identifiers(node, source, &mut |text| found |= text == name);
    found
}

/// `node` の部分木の識別子の字面を `visit` へ渡す。
fn visit_identifiers(node: Node<'_>, source: &[u8], visit: &mut dyn FnMut(&str)) {
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        if matches!(
            current.kind(),
            "identifier" | "property_identifier" | "shorthand_property_identifier_pattern"
        ) && let Some(text) = text(current, source)
        {
            visit(text);
        }
        let mut cursor = current.walk();
        stack.extend(current.named_children(&mut cursor));
    }
}

/// `declare function` の内側の署名だけを取り出す。名前空間やクラスの中には入らない。
pub(super) fn ambient_function(decl: Node<'_>) -> Option<Node<'_>> {
    if decl.kind() != "ambient_declaration" {
        return None;
    }
    decl.named_children(&mut decl.walk())
        .find(|n| n.kind() == "function_signature")
}

/// 直下 (export 文の中を含む) の関数宣言とオーバーロードの宣言を、名前で引く索引。
pub(super) fn index_call_targets(root: Node<'_>, source: &[u8]) -> NameNodes {
    let mut targets = NameNodes::default();
    let mut cursor = root.walk();
    for statement in root.named_children(&mut cursor) {
        let declaration = if statement.kind() == "export_statement" {
            statement
                .child_by_field_name("declaration")
                .unwrap_or(statement)
        } else {
            statement
        };
        let declaration = ambient_function(declaration).unwrap_or(declaration);
        if matches!(
            declaration.kind(),
            "function_declaration" | "generator_function_declaration" | "function_signature"
        ) && let Some(name) = declaration
            .child_by_field_name("name")
            .and_then(|node| text(node, source))
        {
            targets.insert(name, declaration);
        }
    }
    targets
}

fn visit_import_names(node: Node<'_>, source: &[u8], visit: &mut dyn FnMut(&str)) {
    let Some(clause) = node
        .named_child(0)
        .filter(|child| child.kind() == "import_clause")
    else {
        return;
    };
    let mut cursor = clause.walk();
    for part in clause.named_children(&mut cursor) {
        match part.kind() {
            "identifier" | "namespace_import" => visit_identifiers(part, source, visit),
            "named_imports" => {
                let mut specifier_cursor = part.walk();
                for specifier in part.named_children(&mut specifier_cursor) {
                    if specifier.kind() == "import_specifier"
                        && let Some(name) = specifier
                            .child_by_field_name("alias")
                            .or_else(|| specifier.child_by_field_name("name"))
                            .and_then(|binding| text(binding, source))
                    {
                        visit(name);
                    }
                }
            }
            _ => {}
        }
    }
}

/// 名前を束縛する宣言・代入・import と、別の束縛をその名前で公開する export を、名前で引く索引。
pub(super) fn index_rebindings(root: Node<'_>, source: &[u8]) -> NameNodes {
    let mut bindings = NameNodes::default();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let mut bind = |name: &str| bindings.insert(name, node);
        match node.kind() {
            "function_declaration" | "generator_function_declaration" | "class_declaration" => {
                if let Some(name) = node
                    .child_by_field_name("name")
                    .and_then(|child| text(child, source))
                {
                    bind(name);
                }
            }
            "variable_declarator" => {
                if let Some(child) = node.child_by_field_name("name") {
                    visit_identifiers(child, source, &mut bind);
                }
            }
            "assignment_expression" | "augmented_assignment_expression" | "for_in_statement" => {
                if let Some(child) = node.child_by_field_name("left") {
                    visit_identifiers(child, source, &mut bind);
                }
            }
            "import_statement" => visit_import_names(node, source, &mut bind),
            "export_specifier" => {
                if let Some(alias) = node
                    .child_by_field_name("alias")
                    .and_then(|alias| text(alias, source))
                    && node
                        .child_by_field_name("name")
                        .and_then(|original| text(original, source))
                        != Some(alias)
                {
                    bind(alias);
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    bindings
}

fn uses_arguments(function: Node<'_>, source: &[u8]) -> bool {
    let Some(body) = function.child_by_field_name("body") else {
        return true;
    };
    contains_identifier(body, source, "arguments")
}

impl CallContract {
    fn from_function(function: Node<'_>, source: &[u8], lang: LangId) -> Option<Self> {
        if function.kind() != "function_signature" && uses_arguments(function, source) {
            return None;
        }
        let params = function.child_by_field_name("parameters")?;
        let mut min = 0;
        let mut max = 0;
        let mut rest = false;
        let mut saw_optional_marker = false;
        let mut cursor = params.walk();
        for param in params.named_children(&mut cursor) {
            if param.kind() == "comment" {
                continue;
            }
            if max >= 64 || rest {
                return None;
            }
            let (required, is_rest) = match lang {
                LangId::Javascript => match param.kind() {
                    "identifier" | "object_pattern" | "array_pattern" => (true, false),
                    "assignment_pattern" => (false, false),
                    "rest_pattern" => (false, true),
                    _ => return None,
                },
                LangId::Typescript | LangId::Tsx => match param.kind() {
                    "required_parameter" | "optional_parameter" => {
                        let pattern = param.child_by_field_name("pattern")?;
                        if text(pattern, source) == Some("this") {
                            return None;
                        }
                        let is_rest = pattern.kind() == "rest_pattern";
                        if is_rest {
                            let annotation = param.child_by_field_name("type")?;
                            if annotation.named_child(0)?.kind() != "array_type"
                                || param.child_by_field_name("value").is_some()
                                || param.kind() == "optional_parameter"
                            {
                                return None;
                            }
                        }
                        let required = param.kind() == "required_parameter"
                            && param.child_by_field_name("value").is_none()
                            && !is_rest;
                        if param.kind() == "optional_parameter" {
                            saw_optional_marker = true;
                        }
                        (required, is_rest)
                    }
                    _ => return None,
                },
                _ => return None,
            };
            if required && saw_optional_marker {
                return None;
            }
            if is_rest {
                rest = true;
            } else {
                max += 1;
                if required {
                    min = max;
                }
            }
        }
        Some(Self {
            min,
            max: (!rest).then_some(max),
        })
    }

    fn accepts_call(self, call: Node<'_>) -> bool {
        let Some(arguments) = call.child_by_field_name("arguments") else {
            return false;
        };
        if arguments.kind() != "arguments" {
            return false;
        }
        let mut count = 0;
        let mut cursor = arguments.walk();
        for argument in arguments.named_children(&mut cursor) {
            if argument.kind() == "comment" {
                continue;
            }
            if argument.kind() == "spread_element" {
                return false;
            }
            count += 1;
        }
        count >= self.min && self.max.is_none_or(|max| count <= max)
    }
}

fn contract_for_target(
    dir: &str,
    target_path: &str,
    name: &str,
    caches: &mut ApiClosureCaches,
) -> Option<CallContract> {
    let target = parsed_ref_file(dir, target_path, caches)?;
    if !matches!(
        target.lang_id,
        LangId::Javascript | LangId::Typescript | LangId::Tsx
    ) || target.tree.root_node().has_error()
    {
        return None;
    }
    let tree = target.js_tree();
    let function = tree.call_target(name)?;
    if tree.rebinds(function, name) {
        return None;
    }
    CallContract::from_function(function, &target.source, target.lang_id)
}

fn plain_member_chain(node: Node<'_>) -> bool {
    let mut current = node;
    loop {
        if current.kind() == "identifier" {
            return true;
        }
        if current.kind() != "member_expression"
            || current.child_by_field_name("optional_chain").is_some()
            || !current
                .child_by_field_name("property")
                .is_some_and(|property| property.kind() == "property_identifier")
        {
            return false;
        }
        let Some(object) = current.child_by_field_name("object") else {
            return false;
        };
        current = object;
    }
}

/// arity は閉包の必要条件だけ。JSX は既存の props 判定を維持する。
pub(super) fn changed_call_matches_signature(
    dir: &str,
    target_path: &str,
    name: &str,
    reference_name: &str,
    reference: &SymbolReference,
    caches: &mut ApiClosureCaches,
) -> bool {
    // JSX の props 契約は arity と別に扱う。従来の分類へそのまま渡す。
    let is_jsx = {
        let Some(caller) = parsed_ref_file(dir, &reference.path, caches) else {
            return false;
        };
        if caller.tree.root_node().has_error() {
            return false;
        }
        let point = tree_sitter::Point {
            row: reference.line,
            column: reference.column,
        };
        caller
            .tree
            .root_node()
            .descendant_for_point_range(point, point)
            .is_some_and(|node| {
                super::ref_index::jsx_name_opening_tag(node, &caller.source).is_some()
            })
    };
    if is_jsx {
        return true;
    }
    let key = (target_path.to_owned(), name.to_owned());
    let contract = if let Some(cached) = caches.js_call_contracts.get(&key) {
        *cached
    } else {
        let loaded = contract_for_target(dir, target_path, name, caches);
        caches.js_call_contracts.insert(key, loaded);
        loaded
    };
    let Some(contract) = contract else {
        return false;
    };
    let Some(caller) = parsed_ref_file(dir, &reference.path, caches) else {
        return false;
    };
    if !matches!(
        caller.lang_id,
        LangId::Javascript | LangId::Typescript | LangId::Tsx
    ) || caller.tree.root_node().has_error()
    {
        return false;
    }
    let point = tree_sitter::Point {
        row: reference.line,
        column: reference.column,
    };
    let Some(callee) = caller
        .tree
        .root_node()
        .descendant_for_point_range(point, point)
    else {
        return false;
    };
    if !matches!(callee.kind(), "identifier" | "property_identifier")
        || text(callee, &caller.source) != Some(reference_name)
    {
        return false;
    }
    let mut function = callee;
    if callee.kind() == "property_identifier" {
        let Some(member) = callee
            .parent()
            .filter(|parent| parent.kind() == "member_expression")
        else {
            return false;
        };
        if member.child_by_field_name("property").map(|node| node.id()) != Some(callee.id())
            || !plain_member_chain(member)
        {
            return false;
        }
        function = member;
    }
    while let Some(parent) = function.parent() {
        if parent.kind() != "parenthesized_expression" {
            break;
        }
        function = parent;
    }
    let Some(call) = function
        .parent()
        .filter(|parent| parent.kind() == "call_expression")
    else {
        return false;
    };
    if call.child_by_field_name("function").map(|node| node.id()) != Some(function.id()) {
        return false;
    }
    // 明示した型引数の個数・制約はここでは証明しない。
    if call.child_by_field_name("type_arguments").is_some() {
        return false;
    }
    let Some(arguments) = call.child_by_field_name("arguments") else {
        return false;
    };
    if caller
        .source
        .get(function.end_byte()..arguments.start_byte())
        .is_some_and(|gap| gap.windows(2).any(|pair| pair == b"?."))
    {
        return false;
    }
    contract.accepts_call(call)
}

#[cfg(test)]
mod tests {
    use super::super::js_names::{JsNames, JsTree};
    use super::*;

    fn contract(source: &str, lang: LangId) -> Option<CallContract> {
        let tree = crate::engine::parser::parse_source(source.as_bytes(), lang).ok()?;
        let root = tree.root_node();
        if root.has_error() {
            return None;
        }
        let names = JsNames::default();
        let tree = JsTree::new(root, source.as_bytes(), &names);
        let function = tree.call_target("render")?;
        if tree.rebinds(function, "render") {
            return None;
        }
        CallContract::from_function(function, source.as_bytes(), lang)
    }

    #[test]
    fn js_ts_function_arity_contract_counts_required_optional_default_and_rest() {
        for (source, lang, expected) in [
            (
                "export function render(a: string, b: string) { return a + b; }",
                LangId::Typescript,
                Some((2, Some(2))),
            ),
            (
                "export function render(a: string, b?: string) { return a; }",
                LangId::Typescript,
                Some((1, Some(2))),
            ),
            (
                "export function render(a = 'x', b: string) { return b; }",
                LangId::Typescript,
                Some((2, Some(2))),
            ),
            (
                "export function render(a: string, ...rest: string[]) { return a; }",
                LangId::Tsx,
                Some((1, None)),
            ),
            (
                "export function render(a: string, ...rest: [string, number]) { return a; }",
                LangId::Typescript,
                None,
            ),
            (
                "export function render(this: object, a: string) { return a; }",
                LangId::Typescript,
                None,
            ),
            (
                "export function render(a?: string, b: string) { return b; }",
                LangId::Typescript,
                None,
            ),
            (
                "export function render(a, b = 'x') { return a; }",
                LangId::Javascript,
                Some((1, Some(2))),
            ),
            (
                "export function render({a}) { return a; }",
                LangId::Javascript,
                Some((1, Some(1))),
            ),
            (
                "export function render(a, ...rest) { return a; }",
                LangId::Javascript,
                Some((1, None)),
            ),
            (
                "export function render(a) { return arguments[0]; }",
                LangId::Javascript,
                None,
            ),
            (
                "export function render(a) { return a; }\nrender = wrap(render);",
                LangId::Javascript,
                None,
            ),
            (
                "export function render(a) { return a; }\nimport { render as other } from './x';",
                LangId::Javascript,
                Some((1, Some(1))),
            ),
            (
                "export function render(a) { return a; }\nimport { fast as render } from './x';",
                LangId::Javascript,
                None,
            ),
            (
                "export function render(a) { return a; }\nfunction render(b) { return b; }",
                LangId::Javascript,
                None,
            ),
            (
                "export function render(a: string): string;\nexport function render(a: string) { return a; }",
                LangId::Typescript,
                None,
            ),
        ] {
            let actual = contract(source, lang).map(|contract| (contract.min, contract.max));
            assert_eq!(actual, expected, "{source}");
        }
    }

    #[test]
    fn js_binding_scan_rejects_shorthand_loops_and_export_aliases() {
        for suffix in [
            "({ render } = impl);",
            "for (render of items) {}",
            "for (render in obj) {}",
            "export { fast as render };",
        ] {
            let source = format!("function render(a) {{ return a; }}\n{suffix}");
            let tree = crate::engine::parser::parse_source(source.as_bytes(), LangId::Javascript)
                .expect("JavaScript parse");
            let root = tree.root_node();
            assert!(!root.has_error(), "{source}");
            let names = JsNames::default();
            let tree = JsTree::new(root, source.as_bytes(), &names);
            let function = tree.call_target("render").expect("function");
            assert!(tree.rebinds(function, "render"), "{source}");
        }
    }
}
