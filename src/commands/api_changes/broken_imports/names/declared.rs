//! ファイルに書いた宣言の、使う側から見た修飾名。

use std::ops::ControlFlow;

use tree_sitter::Node;

use super::{Declarations, Declared, File, cpp, go};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

/// PHP の関数と定数は、クラスと名前の表が別なので、末尾の印で区別する。
pub(super) const FUNCTION: char = '(';
pub(super) const CONSTANT: char = '=';
pub(super) const MARKS: [char; 2] = [FUNCTION, CONSTANT];

/// 名前空間の種類。
pub(super) const SPACE: &str = "namespace";

/// 宣言の形。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Shape {
    /// 名前空間。本体が無ければ、後ろの宣言のすべてに効く。
    Space,
    /// 中に別の型を持てる型。
    Type(&'static str),
    /// 関数・定数・型の別名。型の中のものは数えない。
    Value(&'static str),
    /// 中を読まない。
    Skip,
}

use Shape::{Skip, Space, Type, Value};

/// 宣言の節の名前と、その形。
pub(super) fn shapes(lang: LangId) -> &'static [(&'static str, Shape)] {
    match lang {
        LangId::Java => &[
            ("package_declaration", Space),
            ("class_declaration", Type("class")),
            ("record_declaration", Type("class")),
            ("enum_declaration", Type("enum")),
            ("interface_declaration", Type("interface")),
            ("annotation_type_declaration", Type("interface")),
            ("method_declaration", Skip),
            ("constructor_declaration", Skip),
            ("field_declaration", Skip),
            ("static_initializer", Skip),
        ],
        LangId::Kotlin => &[
            ("package_header", Space),
            ("class_declaration", Type("class")),
            ("object_declaration", Type("class")),
            ("function_declaration", Value("function")),
            ("property_declaration", Value("variable")),
            ("type_alias", Value("type")),
            ("companion_object", Skip),
            ("anonymous_initializer", Skip),
        ],
        LangId::CSharp => &[
            ("namespace_declaration", Space),
            ("file_scoped_namespace_declaration", Space),
            ("class_declaration", Type("class")),
            ("record_declaration", Type("class")),
            ("struct_declaration", Type("struct")),
            ("enum_declaration", Type("enum")),
            ("interface_declaration", Type("interface")),
            ("delegate_declaration", Value("type")),
            ("method_declaration", Skip),
            ("constructor_declaration", Skip),
            ("property_declaration", Skip),
            ("field_declaration", Skip),
        ],
        LangId::Php => &[
            ("namespace_definition", Space),
            ("class_declaration", Type("class")),
            ("enum_declaration", Type("enum")),
            ("interface_declaration", Type("interface")),
            ("trait_declaration", Type("trait")),
            ("function_definition", Value("function")),
            ("const_declaration", Value("constant")),
            ("method_declaration", Skip),
            ("property_declaration", Skip),
        ],
        LangId::Go => &[
            ("function_declaration", Value("function")),
            ("type_declaration", Value("type")),
            ("const_declaration", Value("constant")),
            ("var_declaration", Value("variable")),
            ("method_declaration", Skip),
        ],
        LangId::Ruby => &[
            ("module", Type("module")),
            ("class", Type("class")),
            ("assignment", Value("constant")),
            ("method", Skip),
            ("singleton_method", Skip),
            ("singleton_class", Skip),
        ],
        LangId::Cpp => &[
            ("namespace_definition", Space),
            ("class_specifier", Type("class")),
            ("struct_specifier", Type("struct")),
            ("union_specifier", Type("struct")),
            ("enum_specifier", Type("enum")),
            ("function_definition", Value("function")),
            ("declaration", Value("function")),
            ("alias_declaration", Value("type")),
            ("type_definition", Value("type")),
            ("concept_definition", Value("type")),
            ("using_declaration", Value("type")),
            ("namespace_alias_definition", Value("namespace")),
            ("compound_statement", Skip),
        ],
        LangId::C
        | LangId::Rust
        | LangId::Python
        | LangId::Javascript
        | LangId::Typescript
        | LangId::Tsx
        | LangId::Swift
        | LangId::Bash
        | LangId::Zig
        | LangId::Xojo => &[],
    }
}

/// 宣言を囲む名前空間か型。
struct Outer {
    depth: usize,
    /// `prefix` に足した名前の数。
    names: usize,
    is_type: bool,
    is_minor: bool,
}

pub(super) struct Reader<'a, 'f, 'tree> {
    pub(super) file: &'a File<'f, 'tree>,
    separator: &'a str,
    /// 本体の無い名前空間の宣言。
    space: Vec<String>,
    /// 囲む名前空間と型の名前。
    prefix: Vec<String>,
    outers: Vec<Outer>,
    pub(super) found: Declarations,
}

pub(super) fn read(file: &File<'_, '_>, separator: &str) -> Declarations {
    let mut reader = Reader {
        file,
        separator,
        space: Vec::new(),
        prefix: Vec::new(),
        outers: Vec::new(),
        found: Declarations::default(),
    };
    let shapes = shapes(file.lang);
    if file.lang == LangId::Go {
        go::declare_package(&mut reader);
    }
    if !shapes.is_empty() {
        let _: ControlFlow<()> = walk_preorder(file.root, Children::Named, |node, depth| {
            let shape = shapes.iter().find(|(kind, _)| *kind == node.kind());
            ControlFlow::Continue(reader.visit(node, depth, shape.map(|(_, shape)| *shape)))
        });
    }
    if file.lang == LangId::Php {
        super::php::declare_aliases(&mut reader);
    }
    reader.found
}

impl<'tree> Reader<'_, '_, 'tree> {
    fn visit(&mut self, node: Node<'tree>, depth: usize, shape: Option<Shape>) -> Walk {
        while self.outers.last().is_some_and(|outer| outer.depth >= depth) {
            let names = self.outers.pop().map_or(0, |outer| outer.names);
            self.prefix.truncate(self.prefix.len() - names);
        }
        let Some(shape) = shape else {
            return Walk::Descend;
        };
        let lang = self.file.lang;
        let is_minor = self.outers.iter().any(|outer| outer.is_minor) || is_hidden(self.file, node);
        match shape {
            Skip => Walk::Skip,
            Space => {
                let names = space_names(self.file, node);
                let has_body = node.child_by_field_name("body").is_some();
                if !has_body {
                    self.space = names;
                    self.declare_spaces(0);
                    return Walk::Skip;
                }
                // 名前の無い名前空間の宣言は、ほかのファイルから見えない。`inline` のものは、名前を書かずに指せる。
                let is_inline = node.child(0).is_some_and(|child| child.kind() == "inline");
                let is_minor = names.is_empty() && !is_inline;
                self.open(
                    depth,
                    if is_inline { Vec::new() } else { names },
                    false,
                    is_minor,
                );
                self.declare_spaces(self.outers.last().map_or(0, |outer| outer.names));
                Walk::Descend
            }
            Type(kind) => {
                let Some(names) = names_of(self.file, node).into_iter().next() else {
                    return Walk::Descend;
                };
                // C++ の本体の無い型は、使うために名前を書いただけのもの。
                let has_body = node.child_by_field_name("body").is_some();
                self.declare(&names, kind, is_minor || lang == LangId::Cpp && !has_body);
                if node.kind() == "enum_specifier" {
                    cpp::declare_enumerators(self, node, is_minor);
                }
                self.open(depth, names, true, false);
                Walk::Descend
            }
            Value(_) if lang != LangId::Ruby && self.outers.iter().any(|outer| outer.is_type) => {
                Walk::Skip
            }
            Value(_) if lang == LangId::Cpp => cpp::declare(self, node, is_minor),
            Value(kind) if lang == LangId::Go => {
                go::declare(self, node, kind);
                Walk::Skip
            }
            Value(kind) => {
                for mut names in names_of(self.file, node) {
                    if let (LangId::Php, Some(name)) = (lang, names.last_mut()) {
                        name.push(if kind == "function" {
                            FUNCTION
                        } else {
                            CONSTANT
                        });
                    }
                    // `Shop = Money` の後は、`Shop::Rates` も指せる。
                    if lang == LangId::Ruby {
                        let mut path = self.path();
                        path.extend(names.iter().cloned());
                        self.found.opaque.push(path.join("."));
                    }
                    self.declare(&names, kind, is_minor);
                }
                Walk::Skip
            }
        }
    }

    fn open(&mut self, depth: usize, names: Vec<String>, is_type: bool, is_minor: bool) {
        self.outers.push(Outer {
            depth,
            names: names.len(),
            is_type,
            is_minor,
        });
        self.prefix.extend(names);
    }

    /// 囲む名前空間の経路。
    pub(super) fn path(&self) -> Vec<String> {
        self.space.iter().chain(&self.prefix).cloned().collect()
    }

    pub(super) fn declare(&mut self, names: &[String], kind: &'static str, is_minor: bool) {
        let mut path = self.path();
        path.extend(names.iter().cloned());
        let full = path.join(".");
        for name in &mut path {
            name.truncate(name.trim_end_matches(MARKS).len());
        }
        let Some(name) = path.last().cloned() else {
            return;
        };
        // 名前の表は、PHP のクラスと名前空間と関数では大文字と小文字を区別しない。
        let is_folded = self.file.lang == LangId::Php && kind != "constant";
        self.found.names.push(Declared {
            full: if is_folded {
                full.to_ascii_lowercase()
            } else {
                full
            },
            name,
            label: path.join(self.separator),
            kind,
            is_minor,
        });
    }

    /// 囲む名前空間のうち、最後の `count` 個 (0 なら全部) の接頭辞を宣言する。
    fn declare_spaces(&mut self, count: usize) {
        let path = self.path();
        let first = path.len() - if count == 0 { path.len() } else { count };
        for end in first + 1..=path.len() {
            let label = path[..end].join(self.separator);
            let full = path[..end].join(".");
            let is_folded = self.file.lang == LangId::Php;
            self.found.names.push(Declared {
                full: if is_folded {
                    full.to_ascii_lowercase()
                } else {
                    full
                },
                name: label.clone(),
                label,
                kind: SPACE,
                is_minor: false,
            });
        }
    }
}

/// `a.b`・`a::b`・`a\b` を分けた名前。
pub(super) fn segments(text: &str) -> Vec<String> {
    let parts = text.split(['.', ':', '\\']).map(str::trim);
    let parts = parts.filter(|part| !part.is_empty());
    parts.map(str::to_owned).collect()
}

fn space_names(file: &File<'_, '_>, node: Node<'_>) -> Vec<String> {
    let name = node.child_by_field_name("name").or_else(|| {
        let mut cursor = node.walk();
        node.named_children(&mut cursor)
            .find(|child| matches!(child.kind(), "scoped_identifier" | "identifier"))
    });
    name.map_or_else(Vec::new, |name| segments(file.text(name)))
}

pub(super) fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

/// 宣言の名前。いくつも宣言する文では、いくつも返す。
fn names_of(file: &File<'_, '_>, node: Node<'_>) -> Vec<Vec<String>> {
    let is_name = |node: &Node<'_>| matches!(node.kind(), "type_identifier" | "simple_identifier");
    let names = match (file.lang, node.kind()) {
        (LangId::Kotlin, "property_declaration") => {
            let mut open = children(node);
            open.retain(|child| child.kind().ends_with("variable_declaration"));
            let mut names = Vec::new();
            while let Some(child) = open.pop() {
                if child.kind() == "multi_variable_declaration" {
                    open.extend(children(child));
                } else {
                    names.extend(children(child).into_iter().find(is_name));
                }
            }
            names
        }
        (LangId::Kotlin, _) => children(node)
            .into_iter()
            .find(is_name)
            .into_iter()
            .collect(),
        (LangId::Php, "const_declaration") => children(node)
            .into_iter()
            .filter(|child| child.kind() == "const_element")
            .filter_map(|element| element.named_child(0))
            .collect(),
        (LangId::Ruby, "assignment") => node
            .child_by_field_name("left")
            .filter(|left| matches!(left.kind(), "constant" | "scope_resolution"))
            .into_iter()
            .collect(),
        _ => node.child_by_field_name("name").into_iter().collect(),
    };
    names
        .into_iter()
        .map(|name| segments(file.text(name)))
        .filter(|names| !names.is_empty())
        .collect()
}

/// 同じファイルか、囲む型の中からしか見えない宣言か。
fn is_hidden(file: &File<'_, '_>, node: Node<'_>) -> bool {
    if !matches!(file.lang, LangId::Java | LangId::Kotlin | LangId::CSharp) {
        return false;
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor).any(|child| {
        matches!(child.kind(), "modifiers" | "modifier")
            && file
                .text(child)
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| word == "private")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declaration_shapes_exist_in_every_grammar() {
        for &lang in LangId::ALL_TREE_SITTER {
            for (kind, _) in shapes(lang) {
                let id = lang.ts_language().id_for_node_kind(kind, true);
                assert_ne!(id, 0, "{lang}: {kind}");
            }
        }
    }
}
