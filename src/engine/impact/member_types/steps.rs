//! `order.rate.percent` の `order.rate` のように、宣言をたどらないと型の決まらない受け手。
//!
//! 使う側は、型の分かる所と、そこからたどるフィールドの名前だけを読む ([`Receiver::Path`])。宣言する側は、
//! フィールドに書いた型と、メソッドに書いた戻り値の型を読む ([`step_types`])。

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::super::stale_calls::syntax;
use super::variables::{Extent, child_of, children, spelling, type_name};
use super::{
    Outer, Path, Reader, Receiver, Value, extended_type, has_implicit_receiver, type_key, unwrapped,
};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

/// たどる数の上限。
pub(crate) const MAX_STEPS: usize = 8;

/// 型 `owner` の `name` をたどった先の型。メソッドの戻り値なら、`name` に `()` を付ける。
pub(crate) struct Step {
    pub(crate) owner: String,
    pub(crate) name: String,
    /// 読み取れなければ `None`。
    pub(crate) ty: Option<String>,
}

impl<'t> Reader<'_, 't> {
    /// 型の分かる所からフィールドかメソッドをたどる受け手。
    pub(super) fn path(&mut self, object: Node<'t>, outers: &[Outer<'t>]) -> Option<Receiver> {
        if !has_written_types(self.lang) {
            return None;
        }
        let mut steps: Vec<String> = Vec::new();
        let path = |ty, steps, is_bare| Some(Receiver::Path(Path { ty, steps, is_bare }));
        let mut object = object;
        for _ in 0..=MAX_STEPS {
            object = with_default(unwrapped(object)?);
            // `Rate(1).tax` の `Rate(1)` と、`order.rate` の `order`。
            match self.known_receiver(object, outers) {
                Some(Receiver::Value(value)) => return path(value.ty, steps, false),
                Some(Receiver::Named(ty) | Receiver::Likely(ty)) if !steps.is_empty() => {
                    // `shop.Make()` の `shop` は、パッケージ (Go)。
                    let is_function = self.lang == LangId::Go
                        && steps.last().is_some_and(|step| step.ends_with("()"));
                    let ty = if is_function { String::new() } else { ty };
                    return path(ty, steps, false);
                }
                Some(_) => return None,
                None => {}
            }
            if let Some((inner, name)) = self.step(object) {
                steps.push(name);
                match inner {
                    Some(inner) => object = inner,
                    None => {
                        // `rate().percent` の `rate` は、囲む型のメソッドか、型に属さない関数。
                        let ty = self.own_type(outers);
                        let ty = ty.filter(|_| has_implicit_receiver(self.lang));
                        let ty = ty.map_or_else(String::new, |ty| type_key(self.lang, &ty));
                        return path(ty, steps, false);
                    }
                }
            } else if let Some(value) = self.assigned(object, outers) {
                object = value;
            } else {
                // 継承したフィールド。
                let Some(Receiver::Value(own)) = self.inherited(object, outers)? else {
                    return None;
                };
                let name = spelling(self.lang, object, self.source).to_owned();
                let is_bare = name.starts_with(char::is_uppercase);
                steps.push(name);
                return path(own.ty, steps, is_bare);
            }
        }
        None
    }

    /// `val rate = order.rate` と書いた変数 `name` に入れた値。
    fn assigned(&mut self, name: Node<'t>, outers: &[Outer<'t>]) -> Option<Node<'t>> {
        let kinds = ["identifier", "simple_identifier", "variable_name"];
        let spelling = spelling(self.lang, name, self.source).to_owned();
        if !kinds.contains(&name.kind()) {
            return None;
        }
        for outer in outers {
            if let Some(function) = outer.function {
                let table = self.table(function, Extent::Function);
                if table.get(&spelling, name.start_byte()).is_some() {
                    let value = table.source(&spelling, name.start_byte())?;
                    return self
                        .root
                        .named_descendant_for_byte_range(value.start, value.end);
                }
            }
        }
        None
    }

    /// `order.rate` と `order.rate()` の、受け手とたどる名前。受け手を書いていなければ、内側が `None`。
    fn step(&self, object: Node<'t>) -> Option<(Option<Node<'t>>, String)> {
        let field = |name| object.child_by_field_name(name);
        let name = |name: Node<'_>| spelling(self.lang, name, self.source).to_owned();
        if let Some(callee) = syntax::callee(self.lang, object, &[], self.source) {
            let is_bare = matches!(callee.receiver, syntax::Receiver::None);
            let is_known = callee.object.is_some() || is_bare;
            return is_known.then(|| (callee.object, format!("{}()", name(callee.name))));
        }
        let (inner, last) = match (self.lang, object.kind()) {
            (LangId::Java, "field_access") => (field("object")?, field("field")?),
            (LangId::CSharp, "member_access_expression") => (field("expression")?, field("name")?),
            (LangId::Go, "selector_expression") => (field("operand")?, field("field")?),
            (LangId::Php, "member_access_expression" | "nullsafe_member_access_expression") => {
                (field("object")?, field("name")?)
            }
            (LangId::Php, "scoped_property_access_expression") => (field("scope")?, field("name")?),
            (LangId::Kotlin, "navigation_expression") => {
                let [inner, suffix] = children(object)[..] else {
                    return None;
                };
                (inner, *children(suffix).last()?)
            }
            _ => return None,
        };
        Some((Some(inner), name(last)))
    }
}

/// `rate ?: return` と `rate ?? other` の `rate`。
fn with_default(value: Node<'_>) -> Node<'_> {
    let mut cursor = value.walk();
    let is_default = match value.kind() {
        "elvis_expression" => true,
        "binary_expression" => value.children(&mut cursor).any(|part| part.kind() == "??"),
        _ => false,
    };
    let first = children(value).first().copied();
    first.filter(|_| is_default).unwrap_or(value)
}

/// 変数・フィールド・戻り値に、型を書く言語か。
pub(super) fn has_written_types(lang: LangId) -> bool {
    matches!(
        lang,
        LangId::CSharp | LangId::Go | LangId::Java | LangId::Kotlin | LangId::Php
    )
}

/// ファイルに書いた型のうち `wanted` にあるものの、たどる名前ごとの型。型に属さない関数は、名前を空にした型のもの。
pub(crate) fn step_types(
    root: Node<'_>,
    source: &[u8],
    lang: LangId,
    wanted: &BTreeMap<String, BTreeSet<String>>,
) -> Vec<Step> {
    let is_wanted = |_: &str| false;
    let mut reader = Reader::new(root, source, lang, &is_wanted, true);
    let mut found = Vec::new();
    if lang == LangId::Go {
        for (owner, fields) in reader.read_structs() {
            let names = wanted.get(&owner).into_iter().flatten();
            for name in names.filter(|name| fields.contains_key(*name)) {
                let ty = fields[name].as_ref();
                found.push(Step {
                    owner: owner.clone(),
                    name: name.clone(),
                    ty: ty.and_then(|ty| reader.resolve(&ty.ty)),
                });
            }
        }
    }
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        while reader.frames.last().is_some_and(|(at, _)| *at >= depth) {
            reader.frames.pop();
        }
        let parent = ancestors.last().copied();
        reader.returned(node, parent, wanted, &mut found);
        let is_type = syntax::type_name(lang, node, parent, source).is_some();
        reader.open(node, &ancestors);
        if is_type {
            reader.fields(node, wanted, &mut found);
        }
        ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    found
}

impl<'t> Reader<'_, 't> {
    fn step_type(&self, value: Option<Value>, outers: &[Outer<'t>]) -> Option<String> {
        match self.value(value?, outers)? {
            Receiver::Value(value) => Some(value.ty),
            _ => None,
        }
    }

    /// 開いたばかりの型 `node` に書いたフィールドの型。
    fn fields(
        &mut self,
        node: Node<'t>,
        wanted: &BTreeMap<String, BTreeSet<String>>,
        found: &mut Vec<Step>,
    ) {
        let outers = self.outers();
        let owner = outers.first().and_then(|outer| outer.name.as_ref());
        let owner = owner.map(|owner| type_key(self.lang, owner));
        let Some((owner, names)) = owner.as_ref().and_then(|owner| wanted.get_key_value(owner))
        else {
            return;
        };
        let table = self.table(node, Extent::Members);
        for name in names {
            // `record Order(Rate rate)` の `order.rate()`。
            let field = match name.strip_suffix("()") {
                Some(field) if node.kind() == "record_declaration" && self.lang == LangId::Java => {
                    field
                }
                Some(_) => continue,
                None => name,
            };
            if let Some(value) = table.get(field, 0) {
                found.push(Step {
                    owner: owner.clone(),
                    name: name.clone(),
                    ty: self.step_type(value, &outers),
                });
            }
        }
    }

    /// `node` がメソッドなら、書いた戻り値の型。
    fn returned(
        &mut self,
        node: Node<'t>,
        parent: Option<Node<'t>>,
        wanted: &BTreeMap<String, BTreeSet<String>>,
        found: &mut Vec<Step>,
    ) {
        let Some(function) = syntax::function(self.lang, node, parent, self.source) else {
            return;
        };
        let outers = self.outers();
        // `companion object` のメソッドは、囲む型の名前で指す (Kotlin)。
        let mut around = outers.iter();
        let around = around.find(|outer| outer.node.kind() != "companion_object");
        let owner = match extended_type(self.lang, node, self.source) {
            Some(ty) => ty,
            None if around.is_some_and(|outer| outer.function.is_some()) => return,
            None if around.is_none_or(|outer| outer.node == self.root) => {
                Some(function.owner.unwrap_or_default())
            }
            None => around.and_then(|outer| outer.name.clone()),
        };
        let owner = owner.map(|owner| type_key(self.lang, &owner));
        let Some((owner, names)) = owner.as_ref().and_then(|owner| wanted.get_key_value(owner))
        else {
            return;
        };
        let name = format!("{}()", spelling(self.lang, function.name, self.source));
        if names.contains(&name) {
            let ty = returned_type(self.lang, node);
            let ty = ty.and_then(|ty| type_name(self.lang, ty, self.source));
            let value = ty.and_then(|ty| Value::of(ty, false));
            found.push(Step {
                owner: owner.clone(),
                name,
                ty: self.step_type(value, &outers),
            });
        }
    }
}

fn returned_type(lang: LangId, function: Node<'_>) -> Option<Node<'_>> {
    let field = |name| function.child_by_field_name(name);
    match lang {
        LangId::Java => field("type"),
        LangId::CSharp => field("returns"),
        LangId::Go => {
            // `(*Rate, error)` の、最初の値。
            let result = field("result")?;
            match result.kind() {
                "parameter_list" => children(result).first()?.child_by_field_name("type"),
                _ => Some(result),
            }
        }
        LangId::Php => field("return_type"),
        LangId::Kotlin => {
            let parameters = child_of(function, &["function_value_parameters"])?;
            let mut after = children(function)
                .into_iter()
                .skip_while(|part| *part != parameters);
            after
                .nth(1)
                .filter(|ty| matches!(ty.kind(), "nullable_type" | "user_type"))
        }
        _ => None,
    }
}
