//! Java のメソッド変更で、別の型に束縛された呼び出しだけを追随判定から除く。
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::{ApiClosureCaches, ParsedRefFile, ReferenceOwner, parsed_ref_file_shared};
use crate::engine::tree_walk::{Children, Walk, any_node, walk_preorder};
use crate::language::LangId;
use crate::models::reference::SymbolReference;

#[derive(Default)]
pub(super) struct Receivers {
    target: String,
    others: HashSet<String>,
}

fn plain_class(node: Node<'_>) -> bool {
    node.kind() == "class_declaration"
        && node.child_by_field_name("superclass").is_none()
        && node.child_by_field_name("interfaces").is_none()
}

fn package<'a>(root: Node<'_>, src: &'a [u8]) -> Option<&'a str> {
    let Some(pkg) = root
        .named_children(&mut root.walk())
        .find(|n| n.kind() == "package_declaration")
    else {
        return Some("");
    };
    pkg.named_children(&mut pkg.walk())
        .find(|n| matches!(n.kind(), "identifier" | "scoped_identifier"))?
        .utf8_text(src)
        .ok()
}

fn qualified(pkg: &str, ty: &str) -> String {
    if pkg.is_empty() || ty.contains('.') {
        ty.to_owned()
    } else {
        format!("{pkg}.{ty}")
    }
}

fn clean(file: &ParsedRefFile) -> bool {
    file.lang_id == LangId::Java
        && !file.tree.root_node().has_error()
        && memchr::memmem::find(&file.source, br"\u").is_none()
}

impl Receivers {
    pub(super) fn resolve(
        dir: &str,
        owner: &str,
        target: &SymbolReference,
        defs: &[&SymbolReference],
        caches: &mut ApiClosureCaches,
    ) -> Option<Self> {
        let mut proof = Self::default();
        for def in defs {
            if !def.path.ends_with(".java") {
                return None;
            }
            let file = parsed_ref_file_shared(dir, &def.path, caches).filter(|f| clean(f))?;
            let root = file.tree.root_node();
            let src = &file.source;
            let class = root.named_children(&mut root.walk()).find(|c| {
                plain_class(*c)
                    && c.child_by_field_name("body").is_some_and(|body| {
                        body.named_children(&mut body.walk()).any(|m| {
                            m.kind() == "method_declaration"
                                && m.child_by_field_name("name").is_some_and(|n| {
                                    n.start_position()
                                        == tree_sitter::Point::new(def.line, def.column)
                                })
                        })
                    })
            })?;
            let ty = class.child_by_field_name("name")?.utf8_text(src).ok()?;
            let full = qualified(package(root, src)?, ty);
            if def.path == target.path && ty == owner {
                proof.target = full;
            } else if ty != owner {
                proof.others.insert(full);
            } else {
                return None;
            }
        }
        (!proof.target.is_empty() && !proof.target.starts_with("java.")).then_some(proof)
    }

    pub(super) fn classify(
        &self,
        dir: &str,
        r: &SymbolReference,
        caches: &mut ApiClosureCaches,
    ) -> Option<ReferenceOwner> {
        if !r.path.ends_with(".java") {
            return None;
        }
        let file = parsed_ref_file_shared(dir, &r.path, caches)?;
        let sites = caches
            .java_calls
            .entry(r.path.clone())
            .or_insert_with(|| calls(&file).unwrap_or_default());
        let ty = sites.get(&(r.line, r.column))?;
        // java.* の型はアプリ側のクラスを継承できず、対象クラスにも明示的な親型はない。
        if *ty == self.target {
            Some(ReferenceOwner::Target)
        } else if ty.starts_with("java.") || self.others.contains(ty) {
            Some(ReferenceOwner::Other)
        } else {
            None
        }
    }
}

type Bindings<'a> = HashMap<&'a str, Option<&'a str>>;

fn bind<'a>(decl: Node<'_>, src: &'a [u8], bindings: &mut Bindings<'a>) {
    let ty = decl.child_by_field_name("type").and_then(|mut t| {
        if t.kind() == "generic_type" {
            t = t.named_child(0)?;
        }
        if !matches!(t.kind(), "type_identifier" | "scoped_type_identifier") {
            return None;
        }
        t.utf8_text(src).ok().filter(|name| *name != "var")
    });
    for name in decl
        .children_by_field_name("declarator", &mut decl.walk())
        .filter_map(|n| n.child_by_field_name("name"))
        .chain(decl.child_by_field_name("name"))
    {
        if let Ok(key) = name.utf8_text(src) {
            bindings.insert(key, ty);
        }
    }
}

fn calls(file: &ParsedRefFile) -> Option<HashMap<(usize, usize), String>> {
    if !clean(file) {
        return None;
    }
    let src = &file.source;
    let root = file.tree.root_node();
    let pkg = package(root, src)?;
    let mut imports = HashMap::new();
    let mut sites = HashMap::new();
    for import in root
        .named_children(&mut root.walk())
        .filter(|n| n.kind() == "import_declaration")
    {
        if import
            .children(&mut import.walk())
            .any(|n| matches!(n.kind(), "static" | "asterisk"))
        {
            return None;
        }
        let path = import
            .named_children(&mut import.walk())
            .find(|n| n.kind() == "scoped_identifier")?
            .utf8_text(src)
            .ok()?;
        let short = path.rsplit_once('.')?.1;
        if imports.insert(short, path).is_some() {
            return None;
        }
    }
    for class in root
        .named_children(&mut root.walk())
        .filter(|n| plain_class(*n))
    {
        if class.child_by_field_name("type_parameters").is_some() {
            continue;
        }
        let body = class.child_by_field_name("body")?;
        let mut fields = Bindings::new();
        for decl in body.named_children(&mut body.walk()) {
            match decl.kind() {
                "field_declaration" => bind(decl, src, &mut fields),
                "class_declaration"
                | "interface_declaration"
                | "record_declaration"
                | "enum_declaration" => return None,
                _ => {}
            }
        }
        for method in body
            .named_children(&mut body.walk())
            .filter(|n| matches!(n.kind(), "method_declaration" | "constructor_declaration"))
        {
            if method.child_by_field_name("type_parameters").is_some() {
                continue;
            }
            let Some(block) = method.child_by_field_name("body") else {
                continue;
            };
            // パターン変数は if の後にも有効になり得る。フィールドや import との取り違えを避ける。
            if any_node(block, Children::Named, |n| {
                matches!(
                    n.kind(),
                    "instanceof_expression"
                        | "class_declaration"
                        | "record_declaration"
                        | "enum_declaration"
                        | "interface_declaration"
                )
            }) {
                continue;
            }
            let params = method.child_by_field_name("parameters")?;
            let mut locals = Bindings::new();
            for param in params
                .named_children(&mut params.walk())
                .filter(|n| !n.is_extra())
            {
                if param.kind() != "formal_parameter" {
                    return None;
                }
                bind(param, src, &mut locals);
            }
            // ローカル変数は宣言より後ろだけに効く。別の束縛を導入し得る内側のスコープは保留する。
            let _: ControlFlow<()> = walk_preorder(block, Children::Named, |node, depth| {
                match node.kind() {
                    "block" if depth > 0 => return ControlFlow::Continue(Walk::Skip),
                    "lambda_expression"
                    | "class_body"
                    | "for_statement"
                    | "enhanced_for_statement"
                    | "try_with_resources_statement"
                    | "switch_expression"
                    | "if_statement"
                    | "while_statement" => return ControlFlow::Continue(Walk::Skip),
                    "local_variable_declaration" if depth == 1 => bind(node, src, &mut locals),
                    "method_invocation" => {
                        let ty = node
                            .child_by_field_name("object")
                            .and_then(|object| match object.kind() {
                                "identifier" => {
                                    let name = object.utf8_text(src).ok()?;
                                    locals
                                        .get(name)
                                        .or_else(|| fields.get(name))
                                        .copied()
                                        .unwrap_or(Some(name))
                                }
                                "field_access"
                                    if object.child_by_field_name("object")?.kind() == "this" =>
                                {
                                    let field =
                                        object.child_by_field_name("field")?.utf8_text(src).ok()?;
                                    *fields.get(field)?
                                }
                                _ => None,
                            });
                        if let Some(ty) = ty
                            && let Some(name) = node.child_by_field_name("name")
                        {
                            let pos = name.start_position();
                            let full = imports
                                .get(ty)
                                .map_or_else(|| qualified(pkg, ty), |s| s.to_string());
                            sites.insert((pos.row, pos.column), full);
                        }
                    }
                    _ => {}
                }
                ControlFlow::Continue(Walk::Descend)
            });
        }
    }
    Some(sites)
}
