//! 継承や装飾のないクラス同士で、別のクラスの `self.method()` を見分ける。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::Arc;

use tree_sitter::{Node, Point};

use super::{blocked_names, normalized, scan_names};
use crate::engine::impact::declaration::{DeclarationChangeInput, LazyOldSide};
use crate::engine::python_scope::is_comprehension;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

/// 変更元が派生クラスだと、基底クラスの `self` も変更元を指しうる。旧新とも同じクラスが
/// 直接定義し、ほかに同名の束縛がないメソッドだけを使う。
pub(in crate::engine::impact) fn changed_methods<'a>(
    input: &DeclarationChangeInput<'_>,
    old_side: &LazyOldSide,
    names: impl Iterator<Item = &'a str>,
) -> HashMap<String, String> {
    if input.lang_id != LangId::Python
        || input.file_path != input.old_file_path
        || input.file_path.to_ascii_lowercase().ends_with(".pyi")
    {
        return HashMap::new();
    }
    let names: HashSet<_> = names.collect();
    let owners = |root, source: &[u8]| {
        let mut found = HashMap::new();
        for class in classes(root, source, |name| names.contains(name)) {
            for name in class.methods {
                found
                    .entry(name.to_owned())
                    .and_modify(|known| *known = None)
                    .or_insert_with(|| Some(class.name.to_owned()));
            }
        }
        found
    };
    let new = owners(input.root, input.source);
    if new.is_empty() {
        return HashMap::new();
    }
    let Some((root, source, _)) = old_side.declarations(input) else {
        return HashMap::new();
    };
    let old = owners(root, source);
    new.into_iter()
        .filter_map(|(name, owner)| {
            let owner = owner?;
            (old.get(&name)?.as_ref()? == &owner).then_some((name, owner))
        })
        .collect()
}

struct Class<'tree, 's> {
    name: &'s str,
    methods: HashSet<&'s str>,
    bodies: Vec<Node<'tree>>,
}

fn instance_method<'tree, 's>(
    method: Node<'tree>,
    source: &'s [u8],
) -> Option<(Node<'tree>, &'s str)> {
    if method.kind() != "function_definition" {
        return None;
    }
    let first = method.child_by_field_name("parameters")?.named_child(0)?;
    if first.kind() != "identifier" || first.utf8_text(source) != Ok("self") {
        return None;
    }
    let id = method.child_by_field_name("name")?;
    let name = id.utf8_text(source).ok()?;
    // デコレータがなくても先頭の引数がクラスになる。
    if matches!(
        &*normalized(name),
        "__new__" | "__init_subclass__" | "__class_getitem__"
    ) {
        return None;
    }
    Some((id, name))
}

/// モジュール直下のクラスの、先頭の引数が `self` のメソッド。装飾された宣言は直下に現れない。
fn classes<'tree, 's>(
    root: Node<'tree>,
    source: &'s [u8],
    wanted: impl Fn(&str) -> bool,
) -> Vec<Class<'tree, 's>> {
    let mut classes = Vec::new();
    let mut ignored = HashSet::new();
    let mut cursor = root.walk();
    for class in root.named_children(&mut cursor) {
        if class.kind() != "class_definition" || class.child_by_field_name("superclasses").is_some()
        {
            continue;
        }
        let Some(name) = class
            .child_by_field_name("name")
            .and_then(|n| n.utf8_text(source).ok())
        else {
            continue;
        };
        let Some(body) = class.child_by_field_name("body") else {
            continue;
        };
        let mut methods = HashSet::new();
        let mut bodies = Vec::new();
        let mut members = body.walk();
        for method in body.named_children(&mut members) {
            let Some((id, text)) = instance_method(method, source) else {
                continue;
            };
            bodies.extend(method.child_by_field_name("body"));
            if !text.starts_with("__") && wanted(text) && methods.insert(text) {
                ignored.insert(id.id());
            }
        }
        if !methods.is_empty() {
            classes.push(Class {
                name,
                methods,
                bodies,
            });
        }
    }
    if classes.is_empty() {
        return classes;
    }
    // 同じ属性への代入や条件付き定義、動的な属性検索をファイル全体で確かめる。
    let mut dynamic = false;
    let blocked = scan_names(root, source, &ignored, |node, _| {
        if node.kind() == "identifier"
            && let Ok(text) = node.utf8_text(source)
        {
            dynamic |= matches!(&*normalized(text), "__new__" | "__bases__" | "delattr");
        }
    });
    let Some(blocked) = blocked.filter(|_| !dynamic) else {
        return Vec::new();
    };
    for class in &mut classes {
        class
            .methods
            .retain(|name| !blocked.contains(&*normalized(name)));
    }
    classes.retain(|class| !class.methods.is_empty());
    classes
}

fn self_receiver<'tree>(node: Node<'tree>, source: &[u8]) -> Option<Node<'tree>> {
    if node.kind() != "attribute" {
        return None;
    }
    let object = node.child_by_field_name("object")?;
    (object.kind() == "identifier" && object.utf8_text(source) == Ok("self")).then_some(object)
}

pub(in crate::engine::impact) fn sites(
    root: Node<'_>,
    source: &[u8],
    names: &HashMap<String, usize>,
) -> HashMap<Point, Arc<str>> {
    let mut sites = HashMap::new();
    for class in classes(root, source, |name| names.contains_key(name)) {
        let owner: Arc<str> = class.name.into();
        for body in class.bodies {
            let mut calls = Vec::new();
            let mut ignored = HashSet::new();
            let _: ControlFlow<()> = walk_preorder(body, Children::Named, |node, _| {
                if matches!(
                    node.kind(),
                    "function_definition" | "class_definition" | "lambda"
                ) || is_comprehension(node.kind())
                {
                    return ControlFlow::Continue(Walk::Skip);
                }
                // `self.x = ...` は self 自体を束縛し直さない。
                if matches!(node.kind(), "assignment" | "augmented_assignment")
                    && let Some(left) = node.child_by_field_name("left")
                    && let Some(object) = self_receiver(left, source)
                {
                    ignored.insert(object.id());
                }
                if node.kind() == "call"
                    && let Some(function) = node.child_by_field_name("function")
                    && self_receiver(function, source).is_some()
                    && let Some(id) = function.child_by_field_name("attribute")
                    && id
                        .utf8_text(source)
                        .is_ok_and(|name| class.methods.contains(name))
                {
                    calls.push(id.start_position());
                }
                ControlFlow::Continue(Walk::Descend)
            });
            if !calls.is_empty()
                && blocked_names(body, source, &ignored)
                    .is_some_and(|names| !names.contains("self"))
            {
                sites.extend(calls.into_iter().map(|point| (point, Arc::clone(&owner))));
            }
        }
    }
    sites
}
