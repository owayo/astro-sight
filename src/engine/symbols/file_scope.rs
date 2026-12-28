//! ファイル直下の宣言。一覧と差分比較で同じ範囲を使い、dead-code の候補には足さない。

use std::ops::ControlFlow;

use tree_sitter::Node;

use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::engine::type_members::children;
use crate::language::LangId;
use crate::models::symbol::{Symbol, SymbolKind};

pub(crate) struct Binding<'t> {
    pub(crate) name: Node<'t>,
    pub(crate) declaration: Node<'t>,
    pub(crate) kind: SymbolKind,
    pub(crate) owner: Option<Node<'t>>,
    pub(crate) public: bool,
    /// 明示した型、型別名の宣言、マクロの引数部。初期値と展開結果は含めない。
    pub(crate) contract: Vec<Node<'t>>,
}

impl Binding<'_> {
    pub(super) fn symbol(&self, source: &[u8]) -> Symbol {
        Symbol {
            name: text(self.name, source).to_owned(),
            kind: self.kind,
            range: self.declaration.range().into(),
            doc: None,
            complexity: (self.kind == SymbolKind::Function).then_some(1),
            container: self.owner.map(|owner| text(owner, source).to_owned()),
            children: Vec::new(),
            name_range: None,
            name_span: Some(self.name.range().into()),
        }
    }
}

fn text<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    node.utf8_text(source).unwrap_or_default()
}

fn child<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).find(|n| n.kind() == kind)
}

fn pattern_wrappers(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::Python => &[
            "pattern_list",
            "tuple_pattern",
            "list_pattern",
            "list_splat_pattern",
        ],
        LangId::Swift => &["property_declaration", "pattern"],
        LangId::Kotlin => &["property_declaration", "multi_variable_declaration"],
        LangId::Go
        | LangId::Java
        | LangId::CSharp
        | LangId::Php
        | LangId::Rust
        | LangId::C
        | LangId::Cpp
        | LangId::Typescript
        | LangId::Tsx
        | LangId::Ruby
        | LangId::Javascript
        | LangId::Zig
        | LangId::Bash
        | LangId::Xojo => &[],
    }
}

/// 分解の入れ子だけをたどる。属性や添字など、代入先に含まれる参照には降りない。
fn visit_bindings<'t>(
    root: Node<'t>,
    lang: LangId,
    binding: &str,
    mut visit: impl FnMut(Node<'t>),
) {
    let wrappers = pattern_wrappers(lang);
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
        let kind = node.kind();
        if kind == binding {
            visit(node);
        }
        ControlFlow::Continue(if wrappers.contains(&kind) {
            Walk::Descend
        } else {
            Walk::Skip
        })
    });
}

/// 直下の宣言を包む節だけをたどる。関数やクラスの本体には入らない。
fn containers(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::Go => &[
            "const_declaration",
            "var_declaration",
            "var_spec_list",
            "type_declaration",
        ],
        LangId::Python => &["expression_statement"],
        LangId::Java => &["annotation_type_declaration", "annotation_type_body"],
        LangId::CSharp => &[
            "namespace_declaration",
            "file_scoped_namespace_declaration",
            "declaration_list",
        ],
        LangId::Php => &[
            "namespace_definition",
            "compound_statement",
            "const_declaration",
        ],
        LangId::Rust => &["mod_item", "declaration_list"],
        LangId::C => &[
            "preproc_ifdef",
            "preproc_if",
            "preproc_else",
            "preproc_elif",
            "linkage_specification",
            "declaration_list",
        ],
        LangId::Cpp => &[
            "preproc_ifdef",
            "preproc_if",
            "preproc_else",
            "preproc_elif",
            "linkage_specification",
            "declaration_list",
            "namespace_definition",
        ],
        LangId::Typescript | LangId::Tsx => &["export_statement"],
        LangId::Swift
        | LangId::Kotlin
        | LangId::Ruby
        | LangId::Javascript
        | LangId::Zig
        | LangId::Bash
        | LangId::Xojo => &[],
    }
}

pub(crate) fn read<'t>(root: Node<'t>, source: &[u8], lang: LangId) -> Vec<Binding<'t>> {
    use SymbolKind::{Constant, Function, Interface, Macro, Type, Variable};
    let mut result = Vec::new();
    let mut parents: Vec<Node<'t>> = Vec::new();
    let mut exported = false;
    let wrappers = containers(lang);
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        parents.truncate(depth);
        let parent = parents.last().copied();
        parents.push(node);
        if depth == 0 {
            return ControlFlow::Continue(Walk::Descend);
        }
        if node.is_extra() {
            return ControlFlow::Continue(Walk::Skip);
        }
        let kind = node.kind();
        let field = |key| node.child_by_field_name(key);
        let word = |word: &str| children(node).into_iter().any(|n| text(n, source) == word);
        let modifier = |word: &str| {
            child(node, "modifiers")
                .is_some_and(|n| children(n).into_iter().any(|m| text(m, source) == word))
        };
        let mut add = |name: Option<Node<'t>>, kind, public, contract: Vec<Node<'t>>| {
            let name = name.filter(|n| !n.is_missing() && n.end_byte() > n.start_byte())?;
            if lang == LangId::Go && text(name, source) == "_" {
                return None;
            }
            let owner = match lang {
                LangId::Java if kind == Function => parents
                    .get(depth - 2)
                    .and_then(|n| n.child_by_field_name("name")),
                LangId::Cpp | LangId::CSharp => parents
                    .iter()
                    .rev()
                    .find(|n| matches!(n.kind(), "namespace_definition" | "namespace_declaration"))
                    .and_then(|n| n.child_by_field_name("name")),
                _ => None,
            };
            result.push(Binding {
                name,
                kind,
                declaration: node,
                public,
                owner,
                contract,
            });
            Some(())
        };
        let one = |n: Option<Node<'t>>| n.into_iter().collect();
        match (lang, kind) {
            (LangId::Go, "const_spec" | "var_spec" | "type_alias") => {
                let k = match kind {
                    "const_spec" => Constant,
                    "var_spec" => Variable,
                    _ => Type,
                };
                let mut cursor = node.walk();
                let values = field("value").map(children).unwrap_or_default();
                for (index, name) in node.children_by_field_name("name", &mut cursor).enumerate() {
                    if values
                        .get(index)
                        .is_some_and(|n| n.kind() == "func_literal")
                    {
                        continue;
                    }
                    let public = text(name, source).starts_with(char::is_uppercase);
                    add(Some(name), k, public, one(field("type")));
                }
            }
            (LangId::Python, "assignment") => {
                if let Some(left) = field("left")
                    && !field("right").is_some_and(|n| n.kind() == "lambda")
                {
                    visit_bindings(left, lang, "identifier", |name| {
                        add(
                            Some(name),
                            Variable,
                            !text(name, source).starts_with('_'),
                            one(field("type")),
                        );
                    });
                }
            }
            (LangId::Python, "type_alias_statement") => {
                let name = field("left").and_then(|n| child(n, "identifier"));
                add(
                    name,
                    Type,
                    name.is_some_and(|n| !text(n, source).starts_with('_')),
                    vec![node],
                );
            }
            (LangId::Ruby, "assignment") => {
                add(
                    field("left").filter(|n| n.kind() == "constant"),
                    Constant,
                    true,
                    vec![],
                );
            }
            (LangId::Php, "const_element") => {
                add(
                    node.named_child(0).filter(|n| n.kind() == "name"),
                    Constant,
                    true,
                    vec![],
                );
            }
            (LangId::Swift, "property_declaration") => {
                let k = if word("let") { Constant } else { Variable };
                let public = modifier("public") || modifier("open");
                let ty = child(node, "type_annotation");
                visit_bindings(node, lang, "pattern", |pattern| {
                    // タプル直下の識別子はラベル。葉の pattern だけが名前を束縛する。
                    if child(pattern, "pattern").is_none() {
                        add(child(pattern, "simple_identifier"), k, public, one(ty));
                    }
                });
            }
            (LangId::Swift, "typealias_declaration") => {
                add(
                    field("name"),
                    Type,
                    modifier("public") || modifier("open"),
                    vec![node],
                );
            }
            (LangId::Kotlin, "property_declaration") => {
                let k = if modifier("const") {
                    Constant
                } else {
                    Variable
                };
                let public = !modifier("private") && !modifier("internal");
                visit_bindings(node, lang, "variable_declaration", |binding| {
                    let ty = children(binding)
                        .into_iter()
                        .find(|n| n.kind() != "simple_identifier");
                    add(
                        child(binding, "simple_identifier").filter(|n| text(*n, source) != "_"),
                        k,
                        public,
                        one(ty),
                    );
                });
            }
            (LangId::Kotlin, "type_alias") => {
                add(
                    child(node, "type_identifier"),
                    Type,
                    !modifier("private") && !modifier("internal"),
                    vec![node],
                );
            }
            (LangId::Java, "annotation_type_declaration") => {
                add(field("name"), Interface, true, vec![]);
            }
            (LangId::Java, "annotation_type_element_declaration") => {
                add(field("name"), Function, true, one(field("type")));
            }
            (LangId::CSharp, "delegate_declaration") => {
                add(field("name"), Type, word("public"), vec![node]);
            }
            (LangId::Typescript | LangId::Tsx, "type_alias_declaration") => {
                add(
                    field("name"),
                    Type,
                    parent.is_some_and(|p| p.kind() == "export_statement"),
                    one(field("value")),
                );
            }
            (LangId::Rust, "attribute_item") => {
                exported |= child(node, "attribute")
                    .and_then(|a| a.named_child(0))
                    .is_some_and(|n| text(n, source) == "macro_export");
                return ControlFlow::Continue(Walk::Skip);
            }
            (LangId::Rust, "macro_definition") => {
                let patterns = children(node)
                    .into_iter()
                    .filter_map(|n| n.child_by_field_name("left"))
                    .collect();
                add(field("name"), Macro, exported, patterns);
            }
            (LangId::C | LangId::Cpp, "preproc_def" | "preproc_function_def") => {
                let guard = parent
                    .filter(|n| n.kind() == "preproc_ifdef")
                    .and_then(|n| n.child_by_field_name("name"));
                if let Some(name) = field("name")
                    && !guard.is_some_and(|g| text(g, source) == text(name, source))
                {
                    add(Some(name), Macro, true, one(field("parameters")));
                }
            }
            (LangId::Cpp, "alias_declaration") => {
                add(field("name"), Type, true, one(field("type")));
            }
            (LangId::C | LangId::Cpp, "declaration" | "type_definition") => {
                let k = if kind == "type_definition" {
                    Some(Type)
                } else if lang == LangId::Cpp && (word("constexpr") || word("const")) {
                    Some(Constant)
                } else if word("extern") {
                    Some(Variable)
                } else {
                    None
                };
                if let Some(k) = k {
                    let public = !word("static")
                        && !parents.iter().any(|n| {
                            n.kind() == "namespace_definition"
                                && n.child_by_field_name("name").is_none()
                        });
                    let ty = field("type");
                    let qualifiers: Vec<_> = children(node)
                        .into_iter()
                        .filter(|n| Some(*n) == ty || n.kind() == "type_qualifier")
                        .collect();
                    let mut cursor = node.walk();
                    for d in node.children_by_field_name("declarator", &mut cursor) {
                        let decl = if d.kind() == "init_declarator" {
                            d.child_by_field_name("declarator").unwrap_or(d)
                        } else {
                            d
                        };
                        let mut name = decl;
                        while let Some(inner) =
                            name.child_by_field_name("declarator").or_else(|| {
                                (name.kind() == "parenthesized_declarator")
                                    .then(|| name.named_child(0))
                                    .flatten()
                            })
                        {
                            if name.kind() == "function_declarator" && k != Type {
                                break;
                            }
                            name = inner;
                        }
                        if matches!(name.kind(), "type_identifier" | "identifier") {
                            let mut contract = qualifiers.clone();
                            contract.push(decl);
                            add(Some(name), k, public, contract);
                        }
                    }
                }
            }
            _ => {}
        }
        exported = false;
        ControlFlow::Continue(if wrappers.contains(&kind) {
            Walk::Descend
        } else {
            Walk::Skip
        })
    });
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csharp_file_scoped_namespace_only_exposes_top_level_delegates() {
        let source = b"namespace Shop;\npublic delegate int Compute(int n);\nclass Outer { public delegate void Nested(); }";
        let tree = crate::engine::parser::parse_source(source, LangId::CSharp).unwrap();
        let bindings = read(tree.root_node(), source, LangId::CSharp);
        assert_eq!(bindings.len(), 1);
        assert_eq!(text(bindings[0].name, source), "Compute");
    }

    #[test]
    fn wrappers_exist_in_each_grammar() {
        for &lang in LangId::ALL_TREE_SITTER {
            let grammar = lang.ts_language();
            for kind in containers(lang).iter().chain(pattern_wrappers(lang)) {
                assert!(
                    tree_sitter::Query::new(&grammar, &format!("({kind}) @wrapper")).is_ok(),
                    "{lang} {kind}"
                );
            }
        }
    }
}
