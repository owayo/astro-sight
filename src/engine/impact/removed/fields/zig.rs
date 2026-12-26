//! Zig: 引数と変数に書いた型から、`rate.percent` の持ち主を決める。
//!
//! `const Rate = @import("rate.zig").Rate` の別名は、元の型を継承する型と同じに扱う。

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::rc::Rc;

use tree_sitter::Node;

use super::super::{LocalTypes, children};
use super::uses::{File, Found, Held, Holder, Written};
use crate::engine::impact::member_types::{MAX_STEPS, Step};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::engine::type_members;
use crate::language::LangId;

const CONTAINERS: &[&str] = &[
    "enum_declaration",
    "struct_declaration",
    "union_declaration",
];

struct Reader<'a, 't> {
    root: Node<'t>,
    source: &'a [u8],
    ancestors: Vec<Node<'t>>,
    tables: HashMap<usize, Rc<LocalTypes<Written<'t>>>>,
}

pub(super) fn read(root: Node<'_>, source: &[u8], is_wanted: &dyn Fn(&str) -> bool) -> File {
    let mut file = File::default();
    for member in type_members::read(LangId::Zig, root, source).members {
        if is_wanted(&member.name) {
            let owner = member.owner.last().cloned().unwrap_or_default();
            file.holders.push(Held::value(owner, member.name));
        }
    }
    let mut reader = Reader::new(root, source, Vec::new());
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        reader.ancestors.truncate(depth);
        reader.visit(node, is_wanted, &mut file);
        reader.ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    file
}

/// フィールド `is_wanted` の型。
pub(super) fn steps(root: Node<'_>, source: &[u8], is_wanted: &dyn Fn(&str) -> bool) -> Vec<Step> {
    let reader = Reader::new(root, source, Vec::new());
    let members = type_members::read(LangId::Zig, root, source).members;
    let members = members.into_iter().filter(|member| is_wanted(&member.name));
    let steps = members.filter_map(|member| {
        let owner = member.owner.last()?.clone();
        let ty = member.ty_at.and_then(|ty| {
            if CONTAINERS.contains(&ty.kind()) {
                return Some(format!("{owner}.{}", member.name));
            }
            reader.type_name(ty)
        });
        Some(Step {
            owner,
            name: member.name,
            ty,
        })
    });
    steps.collect()
}

/// 別名と、元の型。
pub(super) fn links(root: Node<'_>, source: &[u8]) -> Vec<(String, String)> {
    let text = |node: Node<'_>| node.utf8_text(source).unwrap_or_default().to_owned();
    let mut found = Vec::new();
    for node in children(root) {
        let parts = children(node);
        let [name, .., value] = parts[..] else {
            continue;
        };
        if node.kind() != "variable_declaration" || value.kind() != "field_expression" {
            continue;
        }
        let real = value.child_by_field_name("member").map(text);
        let real = real.filter(|real| is_type_name(real) && is_type_name(&text(name)));
        found.extend(real.map(|real| (text(name), real)));
    }
    found
}

/// `value` の型。`parents` は、`value` を含む場合分けまでの祖先。
pub(super) fn type_of<'t>(
    root: Node<'t>,
    source: &[u8],
    value: Node<'t>,
    parents: &[Node<'t>],
) -> Option<String> {
    let mut reader = Reader::new(root, source, parents.to_vec());
    match reader.holder(value) {
        Holder::Type(ty) => Some(ty),
        _ => None,
    }
}

fn is_type_name(name: &str) -> bool {
    name.starts_with(char::is_uppercase)
}

impl<'a, 't> Reader<'a, 't> {
    fn new(root: Node<'t>, source: &'a [u8], ancestors: Vec<Node<'t>>) -> Self {
        Self {
            root,
            source,
            ancestors,
            tables: HashMap::new(),
        }
    }

    fn text(&self, node: Node<'_>) -> &str {
        node.utf8_text(self.source).unwrap_or_default()
    }

    /// 型の式の、名前。
    fn type_name(&self, ty: Node<'_>) -> Option<String> {
        let mut ty = ty;
        loop {
            ty = match ty.kind() {
                "builtin_type" | "identifier" => return Some(self.text(ty).to_owned()),
                "field_expression" => ty.child_by_field_name("member")?,
                "error_union_type" => ty
                    .child_by_field_name("ok")
                    .or_else(|| children(ty).last().copied())?,
                "nullable_type" | "pointer_type" => *children(ty).last()?,
                _ => return None,
            };
        }
    }

    /// 変数の宣言の、名前と型。
    fn declared(&self, node: Node<'t>) -> Option<(Node<'t>, Option<Written<'t>>)> {
        let ty = node.child_by_field_name("type");
        let written = ty.and_then(|ty| self.type_name(ty)).map(Written::Type);
        if node.kind() == "parameter" {
            return Some((node.child_by_field_name("name")?, written));
        }
        let parts = children(node);
        let name = *parts.first().filter(|name| name.kind() == "identifier")?;
        if node.kind() != "variable_declaration" {
            return None;
        }
        let value = parts.last().filter(|value| **value != name && ty.is_none());
        Some((name, written.or(value.copied().map(Written::Value))))
    }

    fn table(&mut self, scope: Node<'t>) -> Rc<LocalTypes<Written<'t>>> {
        if let Some(known) = self.tables.get(&scope.id()) {
            return known.clone();
        }
        let is_file = scope == self.root;
        let mut found = LocalTypes::default();
        let _: ControlFlow<()> = walk_preorder(scope, Children::Named, |node, depth| {
            if is_file && depth > 0 && node.kind() != "variable_declaration" {
                return ControlFlow::Continue(Walk::Skip);
            }
            if let Some((name, ty)) = self.declared(node) {
                let name = self.text(name);
                // 型の別名は、型の名前として読む。
                if !is_type_name(name) {
                    found.add(name, ty);
                }
            }
            ControlFlow::Continue(if is_file && depth > 0 {
                Walk::Skip
            } else {
                Walk::Descend
            })
        });
        let found = Rc::new(found);
        self.tables.insert(scope.id(), found.clone());
        found
    }

    fn holder(&mut self, object: Node<'t>) -> Holder {
        let mut object = object;
        let mut steps = Vec::new();
        let mut variables = 0;
        let ty = loop {
            object = match object.kind() {
                "null_coercion_expression"
                | "parenthesized_expression"
                | "dereference_expression" => match children(object)[..] {
                    [inner] => inner,
                    _ => return Holder::Unknown,
                },
                "identifier" => match self.named(object) {
                    // `const rate = order.rate;` の `rate`。
                    Some(Written::Value(value)) if variables < MAX_STEPS => {
                        variables += 1;
                        value
                    }
                    Some(Written::Type(ty)) => break Some(ty),
                    _ => break None,
                },
                "field_expression" => {
                    let field = |name| object.child_by_field_name(name);
                    let Some((inner, member)) = field("object").zip(field("member")) else {
                        return Holder::Unknown;
                    };
                    let member = self.text(member).to_owned();
                    // `mod.Rate.max`
                    if is_type_name(&member) {
                        break Some(member);
                    }
                    steps.push(member);
                    inner
                }
                "struct_initializer" => {
                    let ty = children(object).first().copied();
                    break ty.and_then(|ty| self.type_name(ty));
                }
                _ => return Holder::Unknown,
            };
        };
        Holder::followed(ty, steps)
    }

    /// 変数 `object` の型か、入れた値か、型の名前。
    fn named(&mut self, object: Node<'t>) -> Option<Written<'t>> {
        let name = self.text(object).to_owned();
        let function = self.ancestors.iter().rev();
        let mut function = function.filter(|node| node.kind() == "function_declaration");
        let scopes = [function.next().copied(), Some(self.root)];
        for scope in scopes.into_iter().flatten() {
            if let Some(written) = self.table(scope).get(&name) {
                return written.map(|written| match written {
                    Written::Type(ty) => {
                        Written::Type(self.own_type(ty).unwrap_or_else(|| ty.clone()))
                    }
                    value => value.clone(),
                });
            }
        }
        is_type_name(&name).then_some(Written::Type(name))
    }

    /// `const Self = @This();` の別名 `ty` が指す、囲む型の名前。
    fn own_type(&self, ty: &str) -> Option<String> {
        let is_own = |node: &Node<'t>| {
            let [name, value] = children(*node)[..] else {
                return false;
            };
            node.kind() == "variable_declaration"
                && self.text(name) == ty
                && self.text(value) == "@This()"
        };
        let containers = self.ancestors.windows(2).rev();
        let mut containers = containers.filter(|pair| CONTAINERS.contains(&pair[1].kind()));
        let own = containers.find(|pair| children(pair[1]).iter().any(is_own))?;
        let name = children(own[0]).first().copied();
        name.map(|name| self.text(name).to_owned())
    }

    /// `.{ .percent = 1 }` で作る値の型。
    fn initialized(&self) -> Option<Holder> {
        let mut outers = self.ancestors.iter().rev();
        outers
            .next()
            .filter(|outer| outer.kind() == "assignment_expression")?;
        outers
            .next()
            .filter(|outer| outer.kind() == "initializer_list")?;
        let initializer = outers.next()?;
        let ty = match initializer.kind() {
            "struct_initializer" => children(*initializer).first().copied(),
            _ => outers
                .next()
                .filter(|outer| outer.kind() == "variable_declaration")
                .and_then(|outer| outer.child_by_field_name("type")),
        };
        let ty = ty.and_then(|ty| self.type_name(ty));
        Some(ty.map_or(Holder::Unknown, Holder::Type))
    }

    /// `.blue` と書いた値に、文脈から決まる型。
    fn expected(&mut self, value: Node<'t>) -> Holder {
        let mut outers = self.ancestors.iter().rev().copied();
        let Some(outer) = outers.next() else {
            return Holder::Unknown;
        };
        let other = match outer.kind() {
            "switch_case" if children(outer).last() != Some(&value) => {
                let switch = outers.next().map(children);
                switch.and_then(|parts| parts.first().copied())
            }
            "binary_expression" => children(outer).into_iter().find(|side| *side != value),
            "variable_declaration" => {
                let ty = outer.child_by_field_name("type");
                let ty = ty.and_then(|ty| self.type_name(ty));
                return ty.map_or(Holder::Unknown, Holder::Type);
            }
            _ => None,
        };
        other.map_or(Holder::Unknown, |other| self.holder(other))
    }

    fn visit(&mut self, node: Node<'t>, is_wanted: &dyn Fn(&str) -> bool, file: &mut File) {
        match node.kind() {
            "field_expression" => {
                let member = node.child_by_field_name("member");
                let Some(name) = member.filter(|name| is_wanted(self.text(*name))) else {
                    return;
                };
                let object = node.child_by_field_name("object");
                let holder = match object {
                    Some(object) => self.holder(object),
                    None => match self.initialized() {
                        Some(holder) => holder,
                        None => self.expected(node),
                    },
                };
                file.uses.push(Found::value(name, self.source, holder));
            }
            "function_declaration" | "variable_declaration" => {
                let name = node
                    .child_by_field_name("name")
                    .or_else(|| children(node).first().copied());
                let Some(name) = name.filter(|name| name.kind() == "identifier") else {
                    return;
                };
                let spelling = self.text(name).to_owned();
                let mut outers = self.ancestors.iter().rev();
                let container = outers
                    .next()
                    .filter(|outer| CONTAINERS.contains(&outer.kind()))
                    .and_then(|_| outers.next())
                    .and_then(|outer| children(*outer).first().copied());
                if is_wanted(&spelling) {
                    let owner = container.map_or("", |name| self.text(name)).to_owned();
                    file.holders.push(Held::value(owner, spelling.clone()));
                }
            }
            _ => {}
        }
    }
}
