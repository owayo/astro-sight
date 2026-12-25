//! Ruby の `private`・`protected`・`private_class_method`。
//!
//! 非公開のメソッドも、受け手を書かないか `self` を書けば呼べる。`Rates.new.round` のように、型の分かる
//! 受け手を書いた呼び出しだけが壊れる。`send` と `method` は、範囲に関わらず呼べる。

use std::collections::HashMap;
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::{Access, Declared, Found, Member};
use crate::engine::symbols::ruby_visibility::{
    RubyMethods, RubyVisibility, named_methods, of_method,
};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

fn text<'s>(node: Node<'_>, source: &'s [u8]) -> &'s str {
    node.utf8_text(source).unwrap_or_default()
}

fn access(visibility: RubyVisibility) -> Access {
    match visibility {
        RubyVisibility::Private => Access::Private,
        RubyVisibility::Protected => Access::Protected,
        RubyVisibility::Public => Access::Public,
    }
}

/// `Shop::Rates` の各部分。
fn constant_path(node: Node<'_>, source: &[u8]) -> Option<Vec<String>> {
    let mut path = Vec::new();
    let mut current = Some(node);
    while let Some(node) = current {
        let name = match node.kind() {
            "constant" => {
                current = None;
                node
            }
            "scope_resolution" => {
                current = node.child_by_field_name("scope");
                node.child_by_field_name("name")?
            }
            _ => return None,
        };
        path.push(text(name, source).to_owned());
    }
    path.reverse();
    Some(path)
}

/// 開いているクラス。
struct Class {
    depth: usize,
    path: Vec<String>,
    /// `class << self` の中か。
    is_singleton: bool,
}

/// `node` がクラスかモジュールの宣言なら、`open` に足す。
fn enter(open: &mut Vec<Class>, node: Node<'_>, depth: usize, source: &[u8]) -> bool {
    let mut path = open
        .last()
        .map_or_else(Vec::new, |class| class.path.clone());
    let is_singleton = node.kind() == "singleton_class";
    if !is_singleton {
        if !matches!(node.kind(), "class" | "module") {
            return false;
        }
        let name = node.child_by_field_name("name");
        path.extend(
            name.and_then(|name| constant_path(name, source))
                .unwrap_or_default(),
        );
    }
    open.push(Class {
        depth,
        path,
        is_singleton,
    });
    true
}

pub(super) fn members(root: Node<'_>, source: &[u8]) -> Vec<Declared> {
    let mut found = Vec::new();
    let mut open: Vec<Class> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        while open.last().is_some_and(|class| class.depth >= depth) {
            open.pop();
        }
        if enter(&mut open, node, depth, source) {
            return ControlFlow::Continue(Walk::Descend);
        }
        // ファイル直下の `private` は、`Object` のメソッドに効く。
        let Some(class) = open.last() else {
            return ControlFlow::Continue(Walk::Descend);
        };
        match node.kind() {
            "method" | "singleton_method" => {
                if let Some(name) = node.child_by_field_name("name") {
                    let end = node
                        .child_by_field_name("parameters")
                        .map_or(name.end_byte(), |parameters| parameters.end_byte());
                    found.push(Declared {
                        owner: class.path.clone(),
                        name: text(name, source).to_owned(),
                        is_static: class.is_singleton || node.kind() == "singleton_method",
                        access: access(of_method(node, source)),
                        signature: super::spelling(node.start_byte()..end, source),
                        is_named: false,
                    });
                }
                return ControlFlow::Continue(Walk::Skip);
            }
            "call" => {
                if let Some(((methods, visibility), names)) = named_methods(node, source) {
                    found.extend(names.into_iter().map(|name| Declared {
                        owner: class.path.clone(),
                        name: name.to_owned(),
                        is_static: class.is_singleton || methods == RubyMethods::Class,
                        access: access(visibility),
                        signature: format!(":{name}"),
                        is_named: true,
                    }));
                }
            }
            _ => {}
        }
        ControlFlow::Continue(Walk::Descend)
    });
    found
}

/// 呼び出しの受け手。
enum Receiver<'s> {
    /// 型の分かるもの。
    Type(Vec<String>),
    /// 変数。範囲の番号と名前。
    Variable(usize, &'s str),
}

/// 走査しながら覚えるもの。
#[derive(Default)]
struct Variables<'s> {
    /// 変数に入る型。別の値も入るか、型の分からない値なら `None`。
    types: HashMap<(usize, &'s str), Option<Vec<String>>>,
}

impl<'s> Variables<'s> {
    fn bind(&mut self, scope: usize, name: &'s str, ty: Option<Vec<String>>) {
        let known = self
            .types
            .entry((scope, name))
            .or_insert_with(|| ty.clone());
        if *known != ty {
            *known = None;
        }
    }
}

/// `Rates.new(...)` の `Rates`。
fn constructed(node: Node<'_>, source: &[u8]) -> Option<Vec<String>> {
    let method = node.child_by_field_name("method")?;
    let is_new = node.kind() == "call" && text(method, source) == "new";
    constant_path(
        node.child_by_field_name("receiver").filter(|_| is_new)?,
        source,
    )
}

pub(super) fn uses(root: Node<'_>, source: &[u8], members: &[Member]) -> Vec<Found> {
    let mut variables = Variables::default();
    let mut calls: Vec<(usize, Receiver<'_>, Node<'_>)> = Vec::new();
    let mut open: Vec<Class> = Vec::new();
    // 変数の範囲と、その深さ。ブロックは、外側の変数を引き継ぐ。
    let mut scopes: Vec<(usize, usize)> = vec![(0, 0)];
    let mut classes: Vec<(usize, usize)> = vec![(0, 0)];
    let mut methods: Vec<usize> = Vec::new();
    let mut last = 0;
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        while open.last().is_some_and(|class| class.depth >= depth) {
            open.pop();
        }
        for frames in [&mut scopes, &mut classes] {
            while frames.len() > 1 && frames.last().is_some_and(|(at, _)| *at >= depth) {
                frames.pop();
            }
        }
        while methods.last().is_some_and(|at| *at >= depth) {
            methods.pop();
        }
        let scope = scopes.last().map_or(0, |(_, scope)| *scope);
        let class = classes.last().map_or(0, |(_, class)| *class);
        let variable = |node: Node<'_>| match node.kind() {
            "identifier" => Some((scope, text(node, source))),
            "instance_variable" => Some((class, text(node, source))),
            _ => None,
        };
        if enter(&mut open, node, depth, source) {
            last += 1;
            scopes.push((depth, last));
            classes.push((depth, last));
            return ControlFlow::Continue(Walk::Descend);
        }
        match node.kind() {
            "method" | "singleton_method" => {
                last += 1;
                scopes.push((depth, last));
                methods.push(depth);
            }
            "assignment" | "operator_assignment" => {
                let left = node.child_by_field_name("left");
                let right = node.child_by_field_name("right");
                if let Some((scope, name)) = left.and_then(variable) {
                    let ty = right.and_then(|right| constructed(right, source));
                    variables.bind(scope, name, ty);
                }
            }
            // 引数・`rescue => e`・`for`・多重代入の値は、型が分からない。
            "block_parameters"
            | "exception_variable"
            | "for"
            | "lambda_parameters"
            | "left_assignment_list"
            | "method_parameters" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    let name = child.child_by_field_name("name").unwrap_or(child);
                    if let Some((scope, name)) = variable(name) {
                        variables.bind(scope, name, None);
                    }
                }
            }
            "call" => {
                let method = node.child_by_field_name("method");
                let receiver = node.child_by_field_name("receiver");
                let (Some(method), Some(receiver)) = (method, receiver) else {
                    return ControlFlow::Continue(Walk::Descend);
                };
                let name = text(method, source);
                let is_static = constant_path(receiver, source);
                for (index, member) in members.iter().enumerate() {
                    // クラスの系統のメソッドの中では、`protected` のメソッドも呼べる。
                    let is_allowed = member.access == Access::Protected && !methods.is_empty();
                    if !member.is_named(LangId::Ruby, name) || is_allowed {
                        continue;
                    }
                    let receiver = match (member.is_static, &is_static) {
                        (true, Some(path)) => Receiver::Type(path.clone()),
                        (false, None) => match constructed(receiver, source) {
                            Some(path) => Receiver::Type(path),
                            None => match variable(receiver) {
                                Some((scope, name)) => Receiver::Variable(scope, name),
                                None => continue,
                            },
                        },
                        _ => continue,
                    };
                    calls.push((index, receiver, method));
                }
            }
            _ => {}
        }
        ControlFlow::Continue(Walk::Descend)
    });
    let found = calls.into_iter().filter_map(|(member, receiver, method)| {
        let ty = match receiver {
            Receiver::Type(path) => path,
            Receiver::Variable(scope, name) => variables.types.get(&(scope, name))?.clone()?,
        };
        members[member].is_owned_by(&ty).then(|| Found {
            member,
            ty,
            at: method.start_position(),
        })
    });
    found.collect()
}
