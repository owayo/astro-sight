//! C++ の `private:` と `protected:`。
//!
//! 狭めた後も、同じクラスのメンバー関数 (別のファイルに書いた定義も)・入れ子のクラス・friend からは使える。
//! それ以外の所で、宣言した型の分かる受け手から使う行だけが壊れる。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::{Access, Declared, Found, Member};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

fn text<'s>(node: Node<'_>, source: &'s [u8]) -> &'s str {
    node.utf8_text(source).unwrap_or_default()
}

fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .collect()
}

/// `shop::Rates` の各部分。型引数は除く。
fn path_of(node: Node<'_>, source: &[u8]) -> Option<Vec<String>> {
    let mut path = Vec::new();
    let mut current = node;
    loop {
        match current.kind() {
            "qualified_identifier" => {
                if let Some(scope) = current.child_by_field_name("scope") {
                    let scope = scope.child_by_field_name("name").unwrap_or(scope);
                    path.push(text(scope, source).to_owned());
                }
                current = current.child_by_field_name("name")?;
            }
            "nested_namespace_specifier" => {
                path.extend(
                    children(current)
                        .iter()
                        .map(|name| text(*name, source).to_owned()),
                );
                return Some(path);
            }
            "template_type" => current = current.child_by_field_name("name")?,
            "field_identifier" | "identifier" | "namespace_identifier" | "type_identifier" => {
                path.push(text(current, source).to_owned());
                return Some(path);
            }
            _ => return None,
        }
    }
}

/// 宣言子の、関数の部分。
fn function_declarator(node: Node<'_>) -> Option<Node<'_>> {
    let mut current = node.child_by_field_name("declarator")?;
    while current.kind() != "function_declarator" {
        current = current
            .child_by_field_name("declarator")
            .or_else(|| children(current).first().copied())
            .filter(|_| current.kind().ends_with("_declarator"))?;
    }
    Some(current)
}

/// 開いている名前空間とクラス。
struct Scope {
    depth: usize,
    path: Vec<String>,
    is_class: bool,
    /// 次のメンバーの公開範囲。
    access: Access,
}

/// `node` が名前空間かクラスの宣言なら、`open` に足す。
fn enter(open: &mut Vec<Scope>, node: Node<'_>, depth: usize, source: &[u8]) -> bool {
    let is_class = match node.kind() {
        "namespace_definition" => false,
        "class_specifier" | "struct_specifier" | "union_specifier"
            if node.child_by_field_name("body").is_some() =>
        {
            true
        }
        _ => return false,
    };
    let mut path = open
        .last()
        .map_or_else(Vec::new, |scope| scope.path.clone());
    let name = node.child_by_field_name("name");
    path.extend(
        name.and_then(|name| path_of(name, source))
            .unwrap_or_default(),
    );
    let access = match node.kind() {
        "class_specifier" => Access::Private,
        _ => Access::Public,
    };
    open.push(Scope {
        depth,
        path,
        is_class,
        access,
    });
    true
}

/// 走査しながら、開いているクラスと、公開範囲のラベルを追う。`visit` には、クラスの本体に直に書いた宣言を渡す。
fn walk_members<'t>(root: Node<'t>, source: &[u8], mut visit: impl FnMut(&Scope, Node<'t>)) {
    let mut open: Vec<Scope> = Vec::new();
    // 本体の深さ。
    let mut bodies: Vec<usize> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        while open.last().is_some_and(|scope| scope.depth >= depth) {
            open.pop();
        }
        while bodies.last().is_some_and(|at| *at >= depth) {
            bodies.pop();
        }
        if bodies.last().is_some_and(|at| at + 1 == depth)
            && let Some(class) = open.last_mut()
        {
            if node.kind() == "access_specifier" {
                class.access = match text(node, source) {
                    "private" => Access::Private,
                    "protected" => Access::Protected,
                    _ => Access::Public,
                };
            } else {
                visit(class, node);
            }
        }
        match node.kind() {
            "compound_statement" => return ControlFlow::Continue(Walk::Skip),
            "field_declaration_list" => bodies.push(depth),
            _ => {
                enter(&mut open, node, depth, source);
            }
        }
        ControlFlow::Continue(Walk::Descend)
    });
}

pub(super) fn members(root: Node<'_>, source: &[u8]) -> Vec<Declared> {
    let mut found = Vec::new();
    walk_members(root, source, |class, node| {
        // `template <typename T> T pick(T value);`
        let declaration = match node.kind() {
            "template_declaration" => children(node).last().copied(),
            "declaration" | "field_declaration" | "function_definition" => Some(node),
            _ => None,
        };
        let function = declaration.and_then(function_declarator);
        let name = function.and_then(|function| function.child_by_field_name("declarator"));
        // コンストラクター・デストラクター・演算子は、名前で呼ばない。
        let Some(name) =
            name.filter(|name| matches!(name.kind(), "field_identifier" | "identifier"))
        else {
            return;
        };
        let name = text(name, source);
        if class.path.last().is_some_and(|class| class == name) {
            return;
        }
        let end = function.map_or(node.end_byte(), |function| function.end_byte());
        let is_static = children(declaration.unwrap_or(node)).iter().any(|child| {
            child.kind() == "storage_class_specifier" && text(*child, source) == "static"
        });
        found.push(Declared {
            owner: class.path.clone(),
            name: name.to_owned(),
            is_static,
            access: class.access,
            signature: super::spelling(node.start_byte()..end, source),
            is_named: false,
        });
    });
    found
}

/// `owner` のクラスの friend に書いた名前。
pub(super) fn friends(root: Node<'_>, source: &[u8], owner: &[String]) -> HashSet<String> {
    let mut found = HashSet::new();
    walk_members(root, source, |class, node| {
        if node.kind() != "friend_declaration" || class.path != owner {
            return;
        }
        let _: ControlFlow<()> = walk_preorder(node, Children::Named, |part, _| {
            if part.named_child_count() == 0 {
                found.insert(text(part, source).to_owned());
            }
            ControlFlow::Continue(Walk::Descend)
        });
    });
    found
}

/// 関数の中の、変数の型。
#[derive(Default)]
struct Function {
    depth: usize,
    number: usize,
    /// `Rates::convert` の `Rates`。
    scope: Vec<String>,
    name: String,
}

/// 利用の受け手。
#[derive(Clone)]
enum Receiver<'s> {
    /// 型の分かるもの。
    Type(Vec<String>),
    /// 変数。関数の番号と名前。
    Variable(usize, &'s str),
}

/// 変数の番号の付いた関数と、名前 → 型。別の型でも宣言したか、分からない型なら `None`。
type Variables<'s> = HashMap<(usize, &'s str), Option<Vec<String>>>;

/// 型の節の経路。`std::unique_ptr<Rates>` は `->` で中の型のメンバーを指すので、中の型にする。
fn type_path(ty: Node<'_>, value: Option<Node<'_>>, source: &[u8]) -> Option<Vec<String>> {
    if ty.kind() == "placeholder_type_specifier" {
        let value = value?;
        return match value.kind() {
            "call_expression" => path_of(value.child_by_field_name("function")?, source),
            "compound_literal_expression" | "new_expression" => {
                path_of(value.child_by_field_name("type")?, source)
            }
            _ => None,
        };
    }
    let mut inner = ty;
    while inner.kind() == "qualified_identifier" {
        inner = inner.child_by_field_name("name")?;
    }
    if inner.kind() == "template_type" {
        let name = text(inner.child_by_field_name("name")?, source);
        if !matches!(name, "shared_ptr" | "unique_ptr") {
            return path_of(ty, source);
        }
        let argument = *children(inner.child_by_field_name("arguments")?).first()?;
        return path_of(argument.child_by_field_name("type")?, source);
    }
    path_of(ty, source)
}

/// 変数の宣言子の名前と、初期値。
fn variable(declarator: Node<'_>) -> Option<(Node<'_>, Option<Node<'_>>)> {
    let mut current = declarator;
    let mut value = None;
    loop {
        current = match current.kind() {
            "identifier" => return Some((current, value)),
            "init_declarator" => {
                value = current.child_by_field_name("value");
                current.child_by_field_name("declarator")?
            }
            "pointer_declarator" => current.child_by_field_name("declarator")?,
            "reference_declarator" => *children(current).first()?,
            _ => return None,
        };
    }
}

fn is_conditional(node: Node<'_>, depth: usize) -> bool {
    let is_guard = node.kind() == "preproc_ifdef"
        && depth == 1
        && node
            .prev_named_sibling()
            .is_none_or(|before| before.is_extra());
    !is_guard
        && matches!(
            node.kind(),
            "preproc_elif" | "preproc_elifdef" | "preproc_else" | "preproc_if" | "preproc_ifdef"
        )
}

/// `path` の中に書いたものが、`owner` の型の中にあるか。
fn is_within(path: &[String], owner: &[String]) -> bool {
    (1..=path.len()).any(|end| owner.ends_with(&path[..end]))
}

pub(super) fn uses(root: Node<'_>, source: &[u8], members: &[Member]) -> Vec<Found> {
    let mut variables = Variables::new();
    let mut found: Vec<(usize, Receiver<'_>, Node<'_>)> = Vec::new();
    let mut open: Vec<Scope> = Vec::new();
    let mut functions: Vec<Function> = Vec::new();
    let mut conditions: Vec<usize> = Vec::new();
    let mut last = 0;
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        let parent = ancestors.last().copied();
        ancestors.push(node);
        while open.last().is_some_and(|scope| scope.depth >= depth) {
            open.pop();
        }
        while functions
            .last()
            .is_some_and(|function| function.depth >= depth)
        {
            functions.pop();
        }
        while conditions.last().is_some_and(|at| *at >= depth) {
            conditions.pop();
        }
        if enter(&mut open, node, depth, source) {
            return ControlFlow::Continue(Walk::Descend);
        }
        if is_conditional(node, depth) {
            conditions.push(depth);
        }
        let number = functions.last().map_or(0, |function| function.number);
        let field = |name| node.child_by_field_name(name);
        // メンバーを使えない所での利用だけを集める。
        let is_outside = |member: &Member| {
            let class = open.iter().rev().find(|scope| scope.is_class);
            let scopes = functions.iter().map(|function| &function.scope);
            let scopes: Vec<&Vec<String>> = class
                .map(|class| &class.path)
                .into_iter()
                .chain(scopes)
                .collect();
            let names = functions.iter().map(|function| &function.name);
            let is_friend = names
                .chain(scopes.iter().copied().flatten())
                .any(|name| member.friends.contains(name));
            // 派生クラスかもしれないメンバー関数からは、`protected` のメンバーも使える。
            let may_derive =
                member.access == Access::Protected && scopes.iter().any(|scope| !scope.is_empty());
            conditions.is_empty()
                && !is_friend
                && !may_derive
                && !scopes.iter().any(|scope| is_within(scope, &member.owner))
        };
        match node.kind() {
            "function_definition" => {
                last += 1;
                let name = function_declarator(node)
                    .and_then(|function| function.child_by_field_name("declarator"))
                    .and_then(|name| path_of(name, source));
                let mut scope = name.unwrap_or_default();
                let name = scope.pop().unwrap_or_default();
                functions.push(Function {
                    depth,
                    number: last,
                    scope,
                    name,
                });
            }
            "declaration"
            | "for_range_loop"
            | "optional_parameter_declaration"
            | "parameter_declaration" => {
                let mut cursor = node.walk();
                for declarator in node.children_by_field_name("declarator", &mut cursor) {
                    if let Some((name, value)) = variable(declarator) {
                        let ty = field("type").and_then(|ty| type_path(ty, value, source));
                        let known = variables
                            .entry((number, text(name, source)))
                            .or_insert_with(|| ty.clone());
                        if *known != ty {
                            *known = None;
                        }
                    }
                }
            }
            "field_expression" => {
                if let (Some(mut receiver), Some(name)) = (field("argument"), field("field")) {
                    while matches!(
                        receiver.kind(),
                        "parenthesized_expression" | "pointer_expression"
                    ) {
                        let Some(inner) = children(receiver).first().copied() else {
                            break;
                        };
                        receiver = inner;
                    }
                    let receiver = match receiver.kind() {
                        "identifier" => Some(Receiver::Variable(number, text(receiver, source))),
                        "call_expression" => receiver
                            .child_by_field_name("function")
                            .and_then(|function| path_of(function, source))
                            .map(Receiver::Type),
                        "compound_literal_expression" => receiver
                            .child_by_field_name("type")
                            .and_then(|ty| path_of(ty, source))
                            .map(Receiver::Type),
                        _ => None,
                    };
                    if let Some(receiver) = receiver {
                        for (index, member) in members.iter().enumerate() {
                            if member.is_named(LangId::Cpp, text(name, source))
                                && is_outside(member)
                            {
                                found.push((index, receiver.clone(), name));
                            }
                        }
                    }
                }
            }
            "using_declaration" => return ControlFlow::Continue(Walk::Skip),
            // `Rates::make(1)` と `&Rates::convert`。
            "qualified_identifier" => {
                let is_declared = parent.is_some_and(|parent| {
                    parent.kind().ends_with("_declarator")
                        && parent.child_by_field_name("declarator") == Some(node)
                });
                if let Some(mut path) = path_of(node, source).filter(|_| !is_declared)
                    && let Some(name) = path.pop()
                {
                    for (index, member) in members.iter().enumerate() {
                        if member.is_named(LangId::Cpp, &name) && is_outside(member) {
                            found.push((index, Receiver::Type(path.clone()), node));
                        }
                    }
                }
                return ControlFlow::Continue(Walk::Skip);
            }
            _ => {}
        }
        ControlFlow::Continue(Walk::Descend)
    });
    let found = found.into_iter().filter_map(|(member, receiver, name)| {
        let ty = match receiver {
            Receiver::Type(path) => path,
            Receiver::Variable(function, name) => variables.get(&(function, name))?.clone()?,
        };
        members[member].is_owned_by(&ty).then(|| Found {
            member,
            ty,
            at: name.start_position(),
        })
    });
    found.collect()
}
