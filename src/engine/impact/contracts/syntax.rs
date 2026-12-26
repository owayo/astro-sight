//! 継承句と型の直下のメソッドだけを読む。メソッド内の関数は実装に数えない。

use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;
use std::ops::ControlFlow;
use tree_sitter::Node;

#[derive(Default, Debug)]
pub(super) struct Decl {
    pub name: String,
    pub bases: Vec<String>,
    pub methods: Vec<Method>,
    pub line: usize,
    pub kind: &'static str,
    pub abstract_type: bool,
    pub opaque: bool,
    pub extension: bool,
    pub implementation: bool,
}
#[derive(Debug)]
pub(super) struct Method {
    pub instance: bool,
    pub name: String,
    pub arity: usize,
    pub line: usize,
    pub required: bool,
    pub can_override: bool,
    pub overrides: bool,
    pub flexible: bool,
}

struct Syntax {
    types: &'static [&'static str],
    bases: &'static [&'static str],
    methods: &'static [&'static str],
}

fn syntax(lang: LangId) -> Option<Syntax> {
    let (types, bases, methods): (&[_], &[_], &[_]) = match lang {
        LangId::Java => (
            &[
                "class_declaration",
                "interface_declaration",
                "enum_declaration",
                "record_declaration",
                "object_creation_expression",
            ],
            &["superclass", "super_interfaces", "extends_interfaces"],
            &["method_declaration"],
        ),
        LangId::Kotlin => (
            &["class_declaration", "object_declaration", "object_literal"],
            &["delegation_specifier"],
            &["function_declaration"],
        ),
        LangId::CSharp => (
            &[
                "class_declaration",
                "struct_declaration",
                "record_declaration",
                "interface_declaration",
            ],
            &["base_list"],
            &["method_declaration"],
        ),
        LangId::Swift => (
            &["class_declaration", "protocol_declaration"],
            &["inheritance_specifier"],
            &["protocol_function_declaration", "function_declaration"],
        ),
        LangId::Rust => (
            &["trait_item", "impl_item"],
            &[],
            &["function_signature_item", "function_item"],
        ),
        LangId::Php => (
            &[
                "interface_declaration",
                "class_declaration",
                "enum_declaration",
                "trait_declaration",
            ],
            &["base_clause", "class_interface_clause"],
            &["method_declaration"],
        ),
        LangId::Python => (
            &["class_definition"],
            &["argument_list"],
            &["function_definition"],
        ),
        LangId::Typescript | LangId::Tsx => (
            &[
                "class_declaration",
                "abstract_class_declaration",
                "interface_declaration",
            ],
            &["extends_clause", "implements_clause", "extends_type_clause"],
            &[
                "abstract_method_signature",
                "method_signature",
                "method_definition",
            ],
        ),
        LangId::Cpp => (
            &["class_specifier", "struct_specifier"],
            &["base_class_clause"],
            &["field_declaration", "function_definition"],
        ),
        LangId::Go => (
            &["type_spec", "var_spec", "method_declaration"],
            &[],
            &["method_elem", "method_declaration"],
        ),
        LangId::C
        | LangId::Javascript
        | LangId::Bash
        | LangId::Ruby
        | LangId::Zig
        | LangId::Xojo => return None,
    };
    Some(Syntax {
        types,
        bases,
        methods,
    })
}

fn named(n: Node<'_>) -> Vec<Node<'_>> {
    n.named_children(&mut n.walk())
        .filter(|c| !c.is_extra())
        .collect()
}
fn child<'a>(n: Node<'a>, kind: &str) -> Option<Node<'a>> {
    n.named_children(&mut n.walk()).find(|c| c.kind() == kind)
}
fn text<'s>(n: Node<'_>, src: &'s [u8]) -> &'s str {
    n.utf8_text(src).unwrap_or("")
}
fn keyword(n: Node<'_>, src: &[u8], word: &str) -> bool {
    n.children(&mut n.walk()).any(|c| {
        c.kind() == word
            || match c.kind() {
                "modifier"
                | "override_modifier"
                | "abstract_modifier"
                | "visibility_modifier"
                | "virtual_specifier"
                | "member_modifier"
                | "inheritance_modifier" => text(c, src) == word,
                "modifiers" => c
                    .children(&mut c.walk())
                    .any(|t| t.kind() == word || text(t, src) == word),
                _ => false,
            }
    })
}

/// 型引数やコンストラクター引数は継承先ではない。
fn type_name(mut n: Node<'_>, src: &[u8]) -> Option<String> {
    loop {
        n = match n.kind() {
            "identifier"
            | "name"
            | "type_identifier"
            | "simple_identifier"
            | "property_identifier"
            | "field_identifier" => return Some(text(n, src).to_owned()),
            "scoped_type_identifier"
            | "qualified_identifier"
            | "qualified_name"
            | "user_type"
            | "nested_type_identifier"
            | "attribute"
            | "member_expression" => named(n)
                .into_iter()
                .rev()
                .find(|c| !matches!(c.kind(), "type_arguments" | "type_argument_list"))?,
            "generic_type"
            | "generic_name"
            | "template_type"
            | "constructor_invocation"
            | "explicit_delegation"
            | "pointer_type"
            | "parenthesized_expression"
            | "unary_expression"
            | "subscript"
            | "generic_type_with_turbofish" => n.named_child(0)?,
            _ => return None,
        }
    }
}

fn method(
    lang: LangId,
    n: Node<'_>,
    src: &[u8],
    interface: bool,
    decorated: bool,
) -> Option<Method> {
    let decl = if lang == LangId::Cpp {
        let d = n.child_by_field_name("declarator")?;
        if d.kind() != "function_declarator" {
            return None;
        }
        d
    } else {
        n
    };
    let name = if lang == LangId::Cpp {
        decl.child_by_field_name("declarator")
    } else {
        decl.child_by_field_name("name")
            .or_else(|| child(decl, "simple_identifier"))
    }?;
    let name = type_name(name, src)?;
    let params = decl
        .child_by_field_name("parameters")
        .or_else(|| child(decl, "function_value_parameters"));
    let args = if lang == LangId::Swift {
        named(n)
            .into_iter()
            .filter(|c| c.kind() == "parameter")
            .collect()
    } else {
        named(params?)
    };
    let mut arity = 0;
    let mut flexible = false;
    for arg in args {
        if matches!(
            arg.kind(),
            "positional_separator"
                | "keyword_separator"
                | "receiver_parameter"
                | "self_parameter"
                | "attribute_item"
        ) {
            continue;
        }
        flexible |= matches!(
            arg.kind(),
            "list_splat_pattern"
                | "dictionary_splat_pattern"
                | "variadic_parameter"
                | "variadic_parameter_declaration"
                | "optional_parameter"
                | "default_parameter"
                | "typed_default_parameter"
        ) || keyword(arg, src, "...")
            || keyword(arg, src, "=")
            || keyword(arg, src, "params");
        arity += if lang == LangId::Go {
            arg.children_by_field_name("name", &mut arg.walk())
                .count()
                .max(1)
        } else {
            1
        };
    }
    let body = n.child_by_field_name("body").is_some() || child(n, "function_body").is_some();
    let required = match lang {
        LangId::Cpp => n
            .child_by_field_name("default_value")
            .is_some_and(|v| text(v, src) == "0"),
        LangId::Python => decorated,
        LangId::Go => n.kind() == "method_elem",
        LangId::Rust => n.kind() == "function_signature_item",
        LangId::Swift => {
            n.kind() == "protocol_function_declaration" && !keyword(n, src, "optional")
        }
        LangId::Typescript | LangId::Tsx => {
            matches!(n.kind(), "abstract_method_signature" | "method_signature")
                && !keyword(n, src, "?")
        }
        LangId::Kotlin | LangId::Java | LangId::CSharp | LangId::Php => {
            !body && (interface || keyword(n, src, "abstract")) && !keyword(n, src, "private")
        }
        LangId::C
        | LangId::Javascript
        | LangId::Bash
        | LangId::Ruby
        | LangId::Zig
        | LangId::Xojo => false,
    };
    let overrides = keyword(n, src, "override")
        || keyword(decl, src, "override")
        || (lang == LangId::Java
            && child(n, "modifiers").is_some_and(|m| {
                named(m)
                    .iter()
                    .any(|a| matches!(text(*a, src), "@Override" | "@java.lang.Override"))
            }));
    let can_override = required
        || (!keyword(n, src, "static")
            && !keyword(n, src, "private")
            && !keyword(n, src, "final")
            && match lang {
                LangId::Cpp | LangId::CSharp => keyword(n, src, "virtual") || overrides,
                LangId::Kotlin => interface || overrides || keyword(n, src, "open"),
                LangId::Java | LangId::Typescript | LangId::Tsx | LangId::Php | LangId::Swift => {
                    true
                }
                _ => false,
            });
    Some(Method {
        instance: !keyword(n, src, "private") && !keyword(n, src, "static"),
        name,
        arity,
        line: n.start_position().row,
        required,
        can_override,
        overrides,
        flexible,
    })
}

fn go_decl(n: Node<'_>, src: &[u8]) -> Option<Decl> {
    let mut decl = Decl {
        line: n.start_position().row,
        ..Decl::default()
    };
    match n.kind() {
        "type_spec" => {
            decl.name = type_name(n.child_by_field_name("name")?, src)?;
            let body = n.child_by_field_name("type")?;
            decl.kind = "interface";
            decl.abstract_type = body.kind() == "interface_type";
            if decl.abstract_type {
                for c in named(body) {
                    if c.kind() == "method_elem" {
                        decl.methods.extend(method(LangId::Go, c, src, true, false));
                    } else {
                        decl.opaque = true;
                    }
                }
            } else {
                decl.kind = "struct";
                decl.opaque = body.kind() != "struct_type"
                    || child(body, "field_declaration_list").is_some_and(|fields| {
                        named(fields)
                            .iter()
                            .any(|f| f.child_by_field_name("name").is_none())
                    });
            }
        }
        "method_declaration" => {
            let receiver = n.child_by_field_name("receiver")?.named_child(0)?;
            decl.name = type_name(receiver.child_by_field_name("type")?, src)?;
            decl.extension = true;
            decl.methods.push(method(LangId::Go, n, src, false, false)?);
        }
        "var_spec" => {
            if text(n.child_by_field_name("name")?, src) != "_" {
                return None;
            }
            let base = n.child_by_field_name("type")?;
            if base.kind() != "type_identifier" {
                return None;
            }
            let call = n.child_by_field_name("value")?.named_child(0)?;
            let func = call.child_by_field_name("function")?;
            let args = call.child_by_field_name("arguments")?;
            let pointer = func.named_child(0)?;
            if func.kind() != "parenthesized_expression"
                || pointer.kind() != "unary_expression"
                || !keyword(pointer, src, "*")
                || args.named_child_count() != 1
                || args.named_child(0)?.kind() != "nil"
            {
                return None;
            }
            decl.name = type_name(pointer.child_by_field_name("operand")?, src)?;
            decl.bases.push(type_name(base, src)?);
            decl.implementation = true;
        }
        _ => return None,
    }
    Some(decl)
}

fn declaration(lang: LangId, n: Node<'_>, src: &[u8], grammar: &Syntax) -> Option<Decl> {
    if lang == LangId::Go {
        return go_decl(n, src);
    }
    let rust_impl = n.kind() == "impl_item";
    let anonymous = matches!(n.kind(), "object_creation_expression" | "object_literal");
    let interface = matches!(
        n.kind(),
        "interface_declaration" | "protocol_declaration" | "trait_item"
    ) || (lang == LangId::Kotlin && keyword(n, src, "interface"));
    let body = n
        .child_by_field_name("body")
        .or_else(|| child(n, "class_body"));
    if body.is_none() && lang != LangId::Kotlin {
        return None;
    }
    let name = if anonymous {
        "<anonymous>".to_owned()
    } else if rust_impl {
        type_name(n.child_by_field_name("type")?, src)?
    } else {
        type_name(
            n.child_by_field_name("name")
                .or_else(|| child(n, "type_identifier"))?,
            src,
        )?
    };
    let mut decl = Decl {
        name,
        line: n.start_position().row,
        abstract_type: interface
            || n.kind() == "abstract_class_declaration"
            || keyword(n, src, "abstract")
            || n.kind() == "trait_declaration",
        kind: match n.kind() {
            "trait_item" => "trait",
            "protocol_declaration" => "protocol",
            _ if interface => "interface",
            _ => "class",
        },
        opaque: n.has_error()
            || keyword(n, src, "partial")
            || child(n, "type_constraints").is_some(),
        extension: lang == LangId::Swift && keyword(n, src, "extension"),
        implementation: rust_impl,
        ..Decl::default()
    };
    if rust_impl {
        decl.bases
            .push(type_name(n.child_by_field_name("trait")?, src)?);
    } else if n.kind() == "object_creation_expression" {
        decl.bases
            .push(type_name(n.child_by_field_name("type")?, src)?);
    } else {
        let mut clauses = named(n);
        if let Some(heritage) = child(n, "class_heritage") {
            clauses.extend(named(heritage));
        }
        for clause in clauses
            .into_iter()
            .filter(|c| grammar.bases.contains(&c.kind()))
        {
            let items = child(clause, "type_list").unwrap_or(clause);
            for base in named(items) {
                if base.kind() == "access_specifier" {
                    continue;
                }
                if base.kind() == "explicit_delegation" {
                    decl.opaque = true;
                }
                if let Some(mut name) = type_name(base, src) {
                    if lang == LangId::Java {
                        let ty = if base.kind() == "generic_type" {
                            base.named_child(0).unwrap_or(base)
                        } else {
                            base
                        };
                        if ty.kind() == "scoped_type_identifier" {
                            if let Some(full) = super::super::java_types::path_text(text(ty, src)) {
                                name = full;
                            } else {
                                decl.opaque = true;
                            }
                        }
                    }
                    if lang == LangId::Python && matches!(name.as_str(), "ABC" | "object") {
                        continue;
                    }
                    decl.bases.push(name);
                } else {
                    decl.opaque = true;
                }
            }
        }
    }
    if let Some(body) = body {
        let mut members = named(body);
        if let Some(enum_members) = child(body, "enum_body_declarations") {
            members.extend(named(enum_members));
        }
        for item in members {
            let mut decorated = false;
            let mut m = item;
            if lang == LangId::Python && item.kind() == "decorated_definition" {
                decorated = named(item).iter().any(|c| {
                    c.kind() == "decorator"
                        && matches!(text(*c, src), "@abstractmethod" | "@abc.abstractmethod")
                });
                if let Some(def) = item.child_by_field_name("definition") {
                    m = def;
                }
            }
            if matches!(
                m.kind(),
                "macro_invocation" | "use_declaration" | "preproc_if" | "preproc_ifdef"
            ) || (lang == LangId::Rust && child(m, "macro_invocation").is_some())
            {
                decl.opaque = true;
            }
            if !grammar.methods.contains(&m.kind()) {
                continue;
            }
            if let Some(member) = method(lang, m, src, interface, decorated) {
                decl.abstract_type |= member.required;
                decl.methods.push(member);
            }
        }
    }
    Some(decl)
}

/// Java の同名型をパッケージで分ける。解決できないワイルドカードは推測しない。
fn qualify_java(root: Node<'_>, src: &[u8], out: &mut [Decl]) {
    use super::super::java_types::{package, path_text};
    let package = package(root, src);
    let mut imports = std::collections::HashMap::new();
    for import in named(root)
        .into_iter()
        .filter(|n| n.kind() == "import_declaration")
    {
        if child(import, "asterisk").is_some() || keyword(import, src, "static") {
            continue;
        }
        if let Some(path) = child(import, "scoped_identifier")
            && let Some(full) = path_text(text(path, src))
            && let Some((_, name)) = full.rsplit_once('.')
        {
            imports.insert(name.to_owned(), full);
        }
    }
    for d in out {
        if let Some(pkg) = &package {
            d.name = format!("{pkg}.{}", d.name);
        }
        for base in &mut d.bases {
            if base.contains('.') {
                continue;
            }
            if let Some(full) = imports.get(base) {
                base.clone_from(full);
            } else if let Some(pkg) = &package {
                *base = format!("{pkg}.{base}");
            }
        }
    }
}

pub(super) fn read(lang: LangId, root: Node<'_>, src: &[u8]) -> Vec<Decl> {
    let mut out = Vec::new();
    let Some(grammar) = syntax(lang) else {
        return out;
    };
    let _ = walk_preorder::<()>(root, Children::Named, |n, _| {
        if grammar.types.contains(&n.kind())
            && let Some(decl) = declaration(lang, n, src, &grammar)
        {
            out.push(decl);
        }
        ControlFlow::Continue(Walk::Descend)
    });
    if lang == LangId::Java {
        qualify_java(root, src, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn implementation_kinds_exist_in_every_grammar() {
        for &lang in LangId::ALL_TREE_SITTER {
            let Some(s) = syntax(lang) else {
                continue;
            };
            for name in s.types.iter().chain(s.methods).chain(s.bases) {
                assert_ne!(
                    lang.ts_language().id_for_node_kind(name, true),
                    0,
                    "{lang}: {name}"
                );
            }
        }
    }
}
