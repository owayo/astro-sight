//! 名前で呼ばれない入口を、候補と同じ構文木上で判定する。

use std::collections::HashMap;
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::{ExportedSymbols, bare_name};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Usage {
    #[default]
    Ordinary,
    Unverified,
    Implicit,
}

/// 明示的な入口は除き、登録や外部呼び出しの可能性だけがあるものは通常の参照も調べる。
pub(super) fn filter(
    root: Node<'_>,
    source: &[u8],
    lang: LangId,
    symbols: &mut ExportedSymbols,
    starts: &mut Vec<(usize, usize)>,
) -> Vec<String> {
    let mut uncertain = Vec::new();
    let kinds = declaration_kinds(lang);
    if symbols.is_empty() || (kinds.is_empty() && lang != LangId::Rust) {
        return uncertain;
    }
    let positions: HashMap<_, _> = starts
        .iter()
        .copied()
        .enumerate()
        .map(|(i, p)| (p, i))
        .collect();
    let mut usages = vec![Usage::Ordinary; symbols.len()];
    let mut ancestors = Vec::new();
    let mut pending = None;
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        let pos = node.start_position();
        if let Some(&index) = positions.get(&(pos.row, pos.column))
            && kinds.contains(&node.kind())
        {
            let (name, kind, _) = &symbols[index];
            let usage = classify(lang, node, &ancestors, source, bare_name(name), kind);
            usages[index] = usages[index].max(usage);
        }
        // Rust の属性は宣言の直前の兄弟。コメントと他の属性を挟める。
        if lang == LangId::Rust && pending.is_none_or(|d| depth <= d) {
            if pending.is_some_and(|d| depth < d) {
                pending = None;
            }
            match node.kind() {
                "attribute_item" => {
                    if let Some(attr) = node.named_child(0)
                        && let Some(name) = attr.named_child(0)
                        && !matches!(
                            text(name, source)
                                .rsplit("::")
                                .next()
                                .unwrap_or("")
                                .trim_start_matches("r#"),
                            "cfg"
                                | "cfg_attr"
                                | "allow"
                                | "deny"
                                | "warn"
                                | "forbid"
                                | "expect"
                                | "doc"
                                | "derive"
                                | "repr"
                                | "inline"
                                | "cold"
                                | "must_use"
                                | "deprecated"
                                | "non_exhaustive"
                                | "track_caller"
                                | "skip"
                                | "test"
                                | "no_mangle"
                                | "export_name"
                                | "link_section"
                                | "unsafe"
                        )
                    {
                        pending = Some(depth);
                    }
                }
                "line_comment" | "block_comment" => {}
                _ => {
                    if pending.take().is_some()
                        && let Some(&index) = positions.get(&(pos.row, pos.column))
                    {
                        usages[index] = Usage::Unverified;
                    }
                }
            }
        }
        ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    for (symbol, usage) in symbols.iter().zip(&usages) {
        if *usage == Usage::Unverified {
            uncertain.push(symbol.0.clone());
        }
    }
    let mut keep = usages.iter();
    symbols.retain(|_| keep.next() != Some(&Usage::Implicit));
    let mut keep = usages.iter();
    starts.retain(|_| keep.next() != Some(&Usage::Implicit));
    uncertain
}

fn text<'s>(node: Node<'_>, source: &'s [u8]) -> &'s str {
    node.utf8_text(source).unwrap_or("")
}

fn child<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
    node.named_children(&mut node.walk())
        .find(|n| n.kind() == kind)
}

fn parameters(node: Node<'_>) -> Vec<Node<'_>> {
    // Zig の parameters にはフィールド名が付かない。
    let Some(params) = node
        .child_by_field_name("parameters")
        .or_else(|| child(node, "parameters"))
    else {
        return Vec::new();
    };
    params
        .named_children(&mut params.walk())
        .filter(|n| !n.is_extra())
        .collect()
}

fn declaration_kinds(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::Go | LangId::Php => &["method_declaration"],
        LangId::Ruby => &["method"],
        LangId::Python => &["function_definition", "class_definition"],
        LangId::Java | LangId::CSharp => &["method_declaration", "class_declaration"],
        LangId::Kotlin => &["function_declaration", "class_declaration"],
        LangId::Javascript | LangId::Typescript | LangId::Tsx => &["method_definition"],
        LangId::Cpp => &["function_definition"],
        LangId::Zig => &["function_declaration"],
        // Rust の属性は宣言の外にある。
        LangId::Rust | LangId::Bash | LangId::C | LangId::Swift | LangId::Xojo => &[],
    }
}

fn classify(
    lang: LangId,
    node: Node<'_>,
    ancestors: &[Node<'_>],
    source: &[u8],
    name: &str,
    kind: &str,
) -> Usage {
    use Usage::{Implicit, Ordinary, Unverified};
    let owner = || ancestors.iter().rev().nth(1).copied();
    let arity = || parameters(node).len();
    match lang {
        LangId::Go => go_method(node, source, name),
        LangId::Ruby => {
            let count = arity();
            if match name {
                "<=>" | "==" | "===" | "=~" | "+" | "-" | "*" | "/" | "%" | "**" | "<<" | ">>"
                | "<" | ">" | "<=" | ">=" | "&" | "|" | "^" => count == 1,
                "[]" | "method_missing" => count >= 1,
                "[]=" => count >= 2,
                "respond_to_missing?" => (1..=2).contains(&count),
                "+@" | "-@" | "~" | "!" => count == 0,
                _ => false,
            } {
                Implicit
            } else {
                Ordinary
            }
        }
        LangId::Php => {
            let name = name.to_ascii_lowercase();
            match name.as_str() {
                "__invoke" | "__destruct" | "__clone" | "__wakeup" | "__sleep" | "__serialize"
                | "__debuginfo" | "__tostring" => Implicit,
                "__get" | "__isset" | "__unset" | "__unserialize" | "__set_state"
                    if arity() == 1 =>
                {
                    Implicit
                }
                "__set" | "__call" | "__callstatic" if arity() == 2 => Implicit,
                "jsonserialize"
                    if arity() == 0
                        && owner()
                            .and_then(|n| child(n, "class_interface_clause"))
                            .is_some_and(|n| {
                                n.named_children(&mut n.walk()).any(|id| {
                                    text(id, source)
                                        .trim_start_matches('\\')
                                        .eq_ignore_ascii_case("JsonSerializable")
                                })
                            }) =>
                {
                    Implicit
                }
                _ => Ordinary,
            }
        }
        LangId::Python => {
            let decorator = ancestors
                .last()
                .filter(|n| n.kind() == "decorated_definition");
            if decorator.is_some_and(|parent| {
                parent.named_children(&mut parent.walk()).any(|d| {
                    d.kind() == "decorator"
                        && !matches!(
                            text(d, source).trim_start_matches('@').trim(),
                            "property"
                                | "classmethod"
                                | "staticmethod"
                                | "abstractmethod"
                                | "override"
                                | "final"
                                | "dataclass"
                        )
                })
            }) {
                return Unverified;
            }
            let parent = ancestors
                .iter()
                .rev()
                .nth(1 + usize::from(decorator.is_some()))
                .copied();
            if let Some(bases) = parent.and_then(|n| n.child_by_field_name("superclasses")) {
                for base in bases.named_children(&mut bases.walk()) {
                    let base = bare_name(text(base, source));
                    if match (base, name) {
                        ("Thread", "run") => arity() == 1,
                        ("Handler", "emit") | ("JSONEncoder", "default") => arity() == 2,
                        ("BaseHTTPRequestHandler" | "SimpleHTTPRequestHandler", verb) => {
                            verb.starts_with("do_") && arity() == 1
                        }
                        _ => false,
                    } {
                        return Unverified;
                    }
                }
            }
            Ordinary
        }
        LangId::Java | LangId::Kotlin | LangId::CSharp => {
            if kind == "class" && lang == LangId::CSharp && extension_class(node, source) {
                return Implicit;
            }
            let annotation = annotations(node, source);
            if annotation != Ordinary || node.kind() == "class_declaration" {
                return annotation;
            }
            match (lang, name) {
                (LangId::Java, "toString") if arity() == 0 => Implicit,
                (LangId::Java, "run")
                    if arity() == 0
                        && owner()
                            .and_then(|n| n.child_by_field_name("interfaces"))
                            .is_some_and(|n| {
                                text(n, source)
                                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                                    .any(|s| s == "Runnable")
                            }) =>
                {
                    Unverified
                }
                (LangId::CSharp, "Dispose") if arity() == 0 => Unverified,
                (LangId::CSharp, "Deconstruct")
                    if arity() >= 2
                        && parameters(node).iter().all(|n| {
                            child(*n, "modifier").is_some_and(|m| text(m, source) == "out")
                        }) =>
                {
                    Unverified
                }
                _ => Ordinary,
            }
        }
        LangId::Javascript | LangId::Typescript | LangId::Tsx => {
            if (name == "toJSON" && arity() <= 1) || (name == "toString" && arity() == 0) {
                return Unverified;
            }
            let base = owner()
                .and_then(|n| child(n, "class_heritage"))
                .map(|n| text(n, source));
            if let Some(base) = base
                && base.starts_with("extends ")
            {
                let base = bare_name(
                    base.trim_start_matches("extends ")
                        .split(['<', ' '])
                        .next()
                        .unwrap_or(""),
                );
                if matches!(
                    (base, name),
                    (
                        "Component" | "PureComponent",
                        "componentDidMount"
                            | "componentDidUpdate"
                            | "componentWillUnmount"
                            | "render"
                    ) | (
                        "HTMLElement",
                        "connectedCallback"
                            | "disconnectedCallback"
                            | "adoptedCallback"
                            | "attributeChangedCallback"
                    )
                ) {
                    return Unverified;
                }
            }
            Ordinary
        }
        LangId::Cpp => {
            let mut current = node;
            while let Some(decl) = current.child_by_field_name("declarator") {
                if decl.kind() == "function_declarator" {
                    if child(decl, "virtual_specifier")
                        .is_some_and(|m| text(m, source) == "override")
                    {
                        return Implicit;
                    }
                    if matches!(name, "begin" | "end")
                        && parameters(decl).is_empty()
                        && (ancestors
                            .last()
                            .is_some_and(|n| n.kind() == "field_declaration_list")
                            || child(decl, "qualified_identifier").is_some())
                    {
                        return Unverified;
                    }
                    break;
                }
                current = decl;
            }
            Ordinary
        }
        LangId::Zig => {
            if (name == "main" && ancestors.len() == 1 && arity() == 0)
                || (name == "format"
                    && matches!(arity(), 2 | 4)
                    && ancestors.last().is_some_and(|n| {
                        matches!(
                            n.kind(),
                            "struct_declaration" | "enum_declaration" | "union_declaration"
                        )
                    }))
            {
                Unverified
            } else {
                Ordinary
            }
        }
        LangId::Rust | LangId::Bash | LangId::C | LangId::Swift | LangId::Xojo => Ordinary,
    }
}

fn go_types(field: Option<Node<'_>>) -> Vec<Node<'_>> {
    let Some(list) = field else {
        return Vec::new();
    };
    // 括弧のない単一の戻り値は型ノードそのもの。
    if list.kind() != "parameter_list" {
        return vec![list];
    }
    let mut types = Vec::new();
    for p in list
        .named_children(&mut list.walk())
        .filter(|n| !n.is_extra())
    {
        let count = p
            .children_by_field_name("name", &mut p.walk())
            .count()
            .max(1);
        let ty = p.child_by_field_name("type").unwrap_or(p);
        types.extend(std::iter::repeat_n(ty, count));
    }
    types
}

fn go_method(node: Node<'_>, source: &[u8], name: &str) -> Usage {
    let params = go_types(node.child_by_field_name("parameters"));
    let results = go_types(node.child_by_field_name("result"));
    let ty = |n: &Node<'_>| text(*n, source);
    let possible = match (name, params.as_slice(), results.as_slice()) {
        ("ServeHTTP", [writer, request], []) => {
            let request = ty(request);
            bare_name(ty(writer)) == "ResponseWriter"
                && request.starts_with('*')
                && bare_name(request) == "Request"
        }
        ("MarshalJSON", [], [data, err]) => {
            data.kind() == "slice_type"
                && data
                    .child_by_field_name("element")
                    .is_some_and(|element| text(element, source) == "byte")
                && ty(err) == "error"
        }
        ("Error", [], [message]) => ty(message) == "string",
        ("Len", [], [n]) => ty(n) == "int",
        ("Less", [i, j], [ok]) => ty(i) == "int" && ty(j) == "int" && ty(ok) == "bool",
        ("Swap", [i, j], []) => ty(i) == "int" && ty(j) == "int",
        _ => false,
    };
    if possible {
        Usage::Unverified
    } else {
        Usage::Ordinary
    }
}

fn extension_class(node: Node<'_>, source: &[u8]) -> bool {
    let Some(body) = node.child_by_field_name("body") else {
        return false;
    };
    let mut extensions = false;
    for method in body
        .named_children(&mut body.walk())
        .filter(|n| !n.is_extra())
    {
        if method.kind() != "method_declaration"
            || !parameters(method).first().is_some_and(|param| {
                child(*param, "modifier").is_some_and(|m| text(m, source) == "this")
            })
        {
            return false;
        }
        extensions = true;
    }
    extensions
}

fn annotations(node: Node<'_>, source: &[u8]) -> Usage {
    let mut result = Usage::Ordinary;
    for group in node
        .named_children(&mut node.walk())
        .filter(|n| matches!(n.kind(), "modifiers" | "attribute_list"))
    {
        for attr in group
            .named_children(&mut group.walk())
            .filter(|n| matches!(n.kind(), "annotation" | "marker_annotation" | "attribute"))
        {
            let raw = text(attr, source)
                .trim_start_matches('@')
                .split('(')
                .next()
                .unwrap_or("")
                .trim();
            let name = bare_name(raw);
            match name.strip_suffix("Attribute").unwrap_or(name) {
                "RestController" | "Controller" | "RequestMapping" | "GetMapping"
                | "PostMapping" | "PutMapping" | "DeleteMapping" | "PatchMapping" | "Scheduled"
                | "ApiController" | "HttpGet" | "HttpPost" | "HttpDelete" | "HttpPut" | "Fact"
                | "Theory" => return Usage::Implicit,
                "SuppressWarnings" | "Suppress" | "Deprecated" | "Override" | "Nullable"
                | "NotNull" | "Obsolete" => {}
                _ => result = Usage::Unverified,
            }
        }
    }
    result
}

#[test]
fn runtime_declaration_kinds_exist_in_every_grammar() {
    for &lang in LangId::ALL_TREE_SITTER {
        let grammar = lang.ts_language();
        for kind in declaration_kinds(lang) {
            assert!(
                tree_sitter::Query::new(&grammar, &format!("({kind}) @probe")).is_ok(),
                "{lang}: {kind}"
            );
        }
    }
}
