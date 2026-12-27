//! 引数やローカル変数の型から、呼び出される inherent メソッドを確かめる。

use super::rust_owner_alias::{Names, items_with_attributes};
use super::rust_path_owner::RustPathOwnerProjectProof;
use crate::engine::bounded_read::read_file_limited;
use crate::engine::change_evidence::MAX_EVIDENCE_SOURCE_BYTES;
use crate::engine::parser;
use crate::engine::rust_scope::RustScopeIndex;
use crate::engine::tree_walk::{Children, Walk, any_node, walk_preorder};
use crate::language::LangId;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::Path;
use tree_sitter::{Node, Point};

fn field<'a>(node: Node<'_>, key: &str, source: &'a [u8]) -> Option<&'a str> {
    node.child_by_field_name(key)?.utf8_text(source).ok()
}

fn self_parameter<'a>(method: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    let first = method.child_by_field_name("parameters")?.named_child(0)?;
    (first.kind() == "self_parameter").then(|| first.utf8_text(source).ok())?
}

// 型名を直接宣言する単一の項目と、通常の inherent impl のメソッドを選ぶ。
// 属性で切り替わる宣言やジェネリックな特殊化は証拠にしない。
fn method<'t>(root: Node<'t>, source: &[u8], owner: &str, name: &str) -> Option<Node<'t>> {
    let mut cursor = root.walk();
    let mut nominal = false;
    let mut found = None;
    for (item, attributed) in items_with_attributes(root.named_children(&mut cursor)) {
        if field(item, "name", source) == Some(owner) {
            if nominal
                || attributed
                || !matches!(item.kind(), "struct_item" | "enum_item")
                || item.child_by_field_name("type_parameters").is_some()
            {
                return None;
            }
            nominal = true;
        }
        if item.kind() != "impl_item"
            || item.child_by_field_name("trait").is_some()
            || field(item, "type", source) != Some(owner)
        {
            continue;
        }
        let body = item.child_by_field_name("body")?;
        for (entry, decorated) in items_with_attributes(body.named_children(&mut body.walk())) {
            if entry.kind() == "function_item" && field(entry, "name", source) == Some(name) {
                if attributed
                    || decorated
                    || found.is_some()
                    || item.child_by_field_name("type_parameters").is_some()
                    || item
                        .named_children(&mut item.walk())
                        .any(|n| n.kind() == "where_clause")
                    || entry.child_by_field_name("type_parameters").is_some()
                {
                    return None;
                }
                found = Some(entry);
            }
        }
    }
    nominal.then_some(found)?
}

fn empty_or_primitive_return(method: Node<'_>, root: Node<'_>, source: &[u8]) -> bool {
    let mut cursor = method.walk();
    if method
        .named_children(&mut cursor)
        .any(|n| matches!(n.kind(), "where_clause" | "function_modifiers"))
    {
        return false;
    }
    let Some(names) = Names::collect(root, source, &[]) else {
        return false;
    };
    let primitive = |ty: Node<'_>| {
        ty.kind() == "primitive_type"
            && ty.utf8_text(source).is_ok_and(|name| {
                names.globs.is_empty()
                    && !names.items.contains(name)
                    && !names.imports.contains_key(name)
            })
    };
    let Some(params) = method.child_by_field_name("parameters") else {
        return false;
    };
    params
        .named_children(&mut params.walk())
        .filter(|p| !p.is_extra())
        .skip(1)
        .all(|p| p.kind() == "parameter" && p.child_by_field_name("type").is_some_and(primitive))
        && method
            .child_by_field_name("return_type")
            .is_none_or(|ty| ty.kind() == "unit_type" || primitive(ty))
}

fn stable_source(project: &RustPathOwnerProjectProof, path: &Path) -> Option<Vec<u8>> {
    let checked = project.root.join(path).canonicalize().ok()?;
    if !checked.starts_with(project.canonical_root.as_ref()?) {
        return None;
    }
    read_file_limited(&checked, MAX_EVIDENCE_SOURCE_BYTES as u64)
}

fn qualified_parameter(
    project: &RustPathOwnerProjectProof,
    file: &Path,
    ty: Node<'_>,
    source: &[u8],
    name: &str,
) -> Option<()> {
    let inner = ty.child_by_field_name("type")?;
    if ty.kind() != "reference_type"
        || !ty
            .children(&mut ty.walk())
            .all(|child| child.kind() == "&" || child == inner)
    {
        return None;
    }
    let path = inner.utf8_text(source).ok()?.strip_prefix("crate::")?;
    let mut parts = path.split("::").map(str::to_owned).collect::<Vec<_>>();
    if !parts.iter().all(|part| {
        !part.is_empty() && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    }) {
        return None;
    }
    let owner = parts.pop()?;
    let module = project.ordinary_private_module(file)?;
    let target = project.declared_module_file(&module.src, &parts)?;
    if !project.unrelocated(file) || !project.unrelocated(&target) {
        return None;
    }
    let declaration = |bytes: &[u8]| {
        let tree = parser::parse_source(bytes, LangId::Rust).ok()?;
        let root = tree.root_node();
        if root.has_error() {
            return None;
        }
        let decl = method(root, bytes, &owner, name)?;
        (self_parameter(decl, bytes)? == "&self" && empty_or_primitive_return(decl, root, bytes))
            .then(|| decl.byte_range())
    };
    let bytes = stable_source(project, &target)?;
    let current = &bytes[declaration(&bytes)?];
    if let Some(old) = project.reexport_old_sources.get(&target) {
        let old = old.as_deref()?;
        if current != &old[declaration(old)?] {
            return None;
        }
    }
    Some(())
}

/// 型名が子モジュールに現れても、同じファイルで宣言した単位構造体の
/// inherent メソッドなら、別ファイルで非公開にしたメソッドには届かない。
pub(super) fn local_unit_calls(root: Node<'_>, source: &[u8], name: &str) -> HashSet<Point> {
    let mut calls = HashSet::new();
    let units: HashSet<_> = items_with_attributes(root.named_children(&mut root.walk()))
        .filter(|(item, attributed)| {
            !attributed
                && item.kind() == "struct_item"
                && item.child_by_field_name("body").is_none()
        })
        .filter_map(|(item, _)| field(item, "name", source))
        .collect();
    if units.is_empty() {
        return calls;
    }
    let Some(names) = super::rust_std_origin::RustStdOriginIndex::from_source(root, source) else {
        return calls;
    };
    let Some(locals) = RustScopeIndex::build(root, source) else {
        return calls;
    };
    let mut path = Vec::<Node>::new();
    let mut bindings = HashMap::new();
    let mut methods = HashMap::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        path.truncate(depth);
        match node.kind() {
            "mod_item" | "token_tree" | "attribute_item" => {
                return ControlFlow::Continue(Walk::Skip);
            }
            "let_declaration" if node.child_by_field_name("type").is_none() => {
                if let Some(pattern) = node.child_by_field_name("pattern")
                    && pattern.kind() == "identifier"
                    && let Some(value) = node.child_by_field_name("value")
                    && value.kind() == "identifier"
                    && let Ok(ty) = value.utf8_text(source)
                    && units.contains(ty)
                    && let Some(block) = path.last()
                    && block.kind() == "block"
                    && names.file_type(block.id(), root.id(), ty)
                    && !locals.has_lexical_name(ty, value, &path)
                {
                    bindings.insert(node.id(), ty);
                }
            }
            "field_expression" => {
                if let Some(member) = node.child_by_field_name("field")
                    && member.utf8_text(source) == Ok(name)
                    && path.last().is_some_and(|p| {
                        p.kind() == "call_expression"
                            && p.child_by_field_name("function") == Some(node)
                    })
                    && let Some(value) = node.child_by_field_name("value")
                    && value.kind() == "identifier"
                    && let Ok(binding) = value.utf8_text(source)
                    && let Some(id) = locals.receiver_binding(binding, value, &path)
                    && let Some(&ty) = bindings.get(&id)
                    && locals.blocks_without_imports(&path)
                    && *methods.entry(ty).or_insert_with(|| {
                        method(root, source, ty, name)
                            .and_then(|decl| self_parameter(decl, source))
                            .is_some()
                    })
                {
                    calls.insert(member.start_position());
                }
            }
            _ => {}
        }
        path.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    calls
}

pub(super) fn sites(
    project: &RustPathOwnerProjectProof,
    file: &Path,
    root: Node<'_>,
    source: &[u8],
    names: &[String],
) -> HashSet<Point> {
    let mut result = HashSet::new();
    if names.is_empty() || project.reexport_old_sources.contains_key(file) {
        return result;
    }
    let Some(scopes) = RustScopeIndex::build(root, source) else {
        return result;
    };
    let mut path = Vec::<Node>::new();
    let mut receivers = HashMap::new();
    let mut signatures = HashMap::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        path.truncate(depth);
        match node.kind() {
            "function_item" => {
                // cfg で同名の引数の型を入れ替えられる。
                if let Some(params) = node.child_by_field_name("parameters")
                    && !any_node(params, Children::Named, |item| {
                        item.kind() == "attribute_item"
                    })
                {
                    for p in params.named_children(&mut params.walk()) {
                        if let Some(pattern) = p.child_by_field_name("pattern")
                            && pattern.kind() == "identifier"
                            && let Ok(binding) = pattern.utf8_text(source)
                            && let Some(ty) = p
                                .child_by_field_name("type")
                                .filter(|ty| ty.kind() == "reference_type")
                        {
                            receivers.insert((node.id(), binding), ty);
                        }
                    }
                }
            }
            "field_expression" => {
                if let Some(member) = node.child_by_field_name("field")
                    && let Ok(name) = member.utf8_text(source)
                    && names.iter().any(|wanted| wanted == name)
                    && path.last().is_some_and(|p| {
                        p.kind() == "call_expression"
                            && p.child_by_field_name("function") == Some(node)
                    })
                    && let Some(value) = node
                        .child_by_field_name("value")
                        .filter(|v| v.kind() == "identifier")
                    && let Ok(binding) = value.utf8_text(source)
                    && let Some(id) = scopes.receiver_binding(binding, value, &path)
                    && let Some(ty) = receivers.get(&(id, binding))
                    && *signatures.entry((ty.id(), name)).or_insert_with(|| {
                        qualified_parameter(project, file, *ty, source, name).is_some()
                    })
                {
                    result.insert(member.start_position());
                }
            }
            _ => {}
        }
        path.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    result
}
