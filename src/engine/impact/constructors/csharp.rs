//! C# のコンストラクターと、`new`・`base(...)`・`this(...)` の呼び出し。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::contract::{Arguments, Contract, Kind, Parameter, Rules};
use super::{
    Call, CallerFile, Class, Constructor, Index, Meaning, Otherwise, Product, Scope, children,
    compact, enclosing, has_token, lookup, name_parts, text,
};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

fn is_type_declaration(kind: &str) -> bool {
    matches!(
        kind,
        "class_declaration" | "struct_declaration" | "record_declaration" | "interface_declaration"
    )
}

/// 名前空間と型の入れ子。
#[derive(Default)]
struct Nesting {
    /// `namespace Demo;` は、後ろのすべての宣言を囲む。
    file: Vec<String>,
    /// 開いている宣言の、深さと経路と、経路のうち名前空間の長さ。
    open: Vec<(usize, Vec<String>, usize)>,
}

impl Nesting {
    fn enter(&mut self, node: Node<'_>, depth: usize, source: &[u8]) {
        while self.open.last().is_some_and(|(start, ..)| *start >= depth) {
            self.open.pop();
        }
        let is_type = is_type_declaration(node.kind());
        if !is_type
            && !matches!(
                node.kind(),
                "namespace_declaration" | "file_scoped_namespace_declaration"
            )
        {
            return;
        }
        let name = node.child_by_field_name("name");
        let name = name.and_then(|name| name_parts(text(name, source)));
        let path = [self.path(), &name.unwrap_or_default()].concat();
        if node.kind() == "file_scoped_namespace_declaration" {
            self.file = path;
        } else {
            let package = if is_type { self.package() } else { path.len() };
            self.open.push((depth, path, package));
        }
    }

    fn path(&self) -> &[String] {
        self.open.last().map_or(&self.file, |(_, path, _)| path)
    }

    fn package(&self) -> usize {
        self.open
            .last()
            .map_or(self.file.len(), |(.., package)| *package)
    }
}

pub(super) fn classes(root: Node<'_>, source: &[u8]) -> Vec<Class> {
    let mut nesting = Nesting::default();
    let mut found = Vec::new();
    let _ = walk_preorder(root, Children::Named, |node, depth| {
        nesting.enter(node, depth, source);
        match node.kind() {
            "class_declaration" | "struct_declaration" | "record_declaration" => {
                let mut class = Class::new(nesting.path().to_vec(), nesting.package(), node);
                class.constructors = constructors(node, source);
                class.otherwise = if modifiers(node, source).contains(&"partial") {
                    Otherwise::Unknown
                } else {
                    Otherwise::Provided(Contract::empty(Rules::STRICT))
                };
                found.push(class);
            }
            "block" | "arrow_expression_clause" => return ControlFlow::Continue(Walk::Skip),
            _ => {}
        }
        ControlFlow::<(), _>::Continue(Walk::Descend)
    });
    found
}

fn modifiers<'s>(declaration: Node<'_>, source: &'s [u8]) -> Vec<&'s str> {
    children(declaration)
        .into_iter()
        .filter(|child| child.kind() == "modifier")
        .map(|modifier| text(modifier, source))
        .collect()
}

/// 型の見出しに書いた、主コンストラクターの引数の並び。
fn header_parameters(declaration: Node<'_>) -> Option<Node<'_>> {
    children(declaration)
        .into_iter()
        .find(|child| child.kind() == "parameter_list")
}

fn constructors(declaration: Node<'_>, source: &[u8]) -> Vec<Constructor> {
    let mut found = Vec::new();
    for member in declared(declaration, source) {
        let Some(parameters) = member.child_by_field_name("parameters") else {
            continue;
        };
        let contract = contract(parameters, source);
        let mut constructor =
            Constructor::new(member, parameters, source).with_contract(parameters, contract);
        let modifiers = modifiers(member, source);
        constructor.scope = if modifiers
            .iter()
            .any(|m| matches!(*m, "public" | "internal"))
        {
            Scope::Outside
        } else if modifiers.contains(&"protected") {
            Scope::Derived
        } else {
            Scope::Inside
        };
        found.push(constructor);
    }
    let header = header_parameters(declaration);
    found.extend(header.map(|parameters| {
        let contract = contract(parameters, source);
        let mut constructor =
            Constructor::new(declaration, parameters, source).with_contract(parameters, contract);
        constructor.in_header = true;
        constructor
    }));
    // 構造体は、いつも引数なしで作れる。
    if declaration.kind() == "struct_declaration" || has_token(declaration, "struct") {
        let mut provided = Constructor::provided(Contract::empty(Rules::STRICT));
        provided.in_header = true;
        found.push(provided);
    }
    found
}

/// 本体に書いた、静的でないコンストラクター。
fn declared<'t>(declaration: Node<'t>, source: &[u8]) -> Vec<Node<'t>> {
    let body = declaration.child_by_field_name("body");
    let members = body.map_or_else(Vec::new, children).into_iter();
    members
        .filter(|member| member.kind() == "constructor_declaration")
        .filter(|member| !modifiers(*member, source).contains(&"static"))
        .collect()
}

pub(super) fn contract(parameters: Node<'_>, source: &[u8]) -> Option<Contract> {
    let mut found = Vec::new();
    // `params int[] rest` は、引数のノードに包まれず、並びの直下に型と名前が出る。
    let mut gathered = None;
    let mut cursor = parameters.walk();
    let mut has_next = cursor.goto_first_child();
    while has_next {
        let node = cursor.node();
        match (node.kind(), cursor.field_name()) {
            ("parameter", _) => {
                let name = node.child_by_field_name("name")?;
                let ty = node.child_by_field_name("type");
                let ty = ty.map_or_else(String::new, |ty| compact(ty, source));
                let passing = modifiers(node, source).concat();
                found.push(
                    Parameter::new(Kind::Either, Some(plain_name(name, source)))
                        .typed(Some(format!("{passing} {ty}")))
                        .optional(has_token(node, "=")),
                );
            }
            (_, Some("type")) => gathered = Some(compact(node, source)),
            (_, Some("name")) => {
                // 可変長の引数にも、名前を付けて配列を渡せる。
                let name = Some(plain_name(node, source));
                let parameter = Parameter::new(Kind::Rest, name).labeled(name);
                found.push(parameter.typed(gathered.take()));
            }
            _ => {}
        }
        has_next = cursor.goto_next_sibling();
    }
    Some(Contract {
        rules: Rules::STRICT,
        parameters: found,
    })
}

fn plain_name<'s>(name: Node<'_>, source: &'s [u8]) -> &'s str {
    text(name, source).trim_start_matches('@')
}

/// ソースに書いた型の名前。
#[derive(Clone)]
struct TypeName {
    parts: Vec<String>,
    /// `global::` から書いたか。
    is_absolute: bool,
}

impl TypeName {
    fn read(mut node: Node<'_>, source: &[u8]) -> Option<Self> {
        if node.kind() == "nullable_type" {
            node = node.child_by_field_name("type")?;
        }
        let spelling = text(node, source);
        let relative = spelling.trim_start_matches("global::");
        Some(Self {
            parts: name_parts(relative)?,
            is_absolute: relative.len() < spelling.len(),
        })
    }

    fn absolute(path: &[String]) -> Self {
        Self {
            parts: path.to_vec(),
            is_absolute: true,
        }
    }
}

/// 呼び出す側のファイルで、型の名前を決めるもの。
#[derive(Default)]
struct Names {
    aliases: HashMap<String, Vec<String>>,
    /// `using` した名前空間と、`using static` した型。
    usings: Vec<Vec<String>>,
    declared: HashSet<Vec<String>>,
}

impl Names {
    fn using(&mut self, directive: Node<'_>, source: &[u8]) {
        let alias = directive.child_by_field_name("name");
        let target = children(directive)
            .into_iter()
            .rfind(|child| Some(*child) != alias)
            .and_then(|target| TypeName::read(target, source));
        let Some(target) = target else {
            return;
        };
        match alias {
            Some(alias) => {
                let alias = text(alias, source).to_owned();
                self.aliases.insert(alias, target.parts);
            }
            None => self.usings.push(target.parts),
        }
    }

    /// `scope` に書いた `name` が指しうる、変更したクラス。
    fn targets(
        &self,
        index: &Index,
        file: &CallerFile<'_>,
        name: &TypeName,
        scope: &[String],
    ) -> Vec<usize> {
        let mut name = name.clone();
        let alias = name.parts.first().and_then(|first| self.aliases.get(first));
        if let Some(alias) = alias.filter(|_| !name.is_absolute) {
            name = TypeName::absolute(&[alias, &name.parts[1..]].concat());
        }
        let is_other = |path: &[String]| {
            self.declared.contains(path) || !index.namesakes(file.lang, path).is_empty()
        };
        let Some(last) = name.parts.last() else {
            return Vec::new();
        };
        let refers_to = |product: &Product| {
            if name.is_absolute {
                return product.path == name.parts;
            }
            let usings = self.usings.iter().map(Vec::as_slice);
            let scopes = enclosing(scope).chain(usings);
            match lookup(scopes, &name.parts, &product.path, is_other) {
                Some(meaning) => meaning == Meaning::Target,
                // ほかのファイルの `global using` や、プロジェクトの設定で見えることがある。
                None => {
                    product.path.ends_with(&name.parts)
                        && (!product.is_nested || name.parts.len() > 1)
                }
            }
        };
        index
            .named(file, last)
            .filter(|(_, change)| refers_to(&change.product))
            .map(|(change, _)| change)
            .collect()
    }
}

struct Request<'t> {
    name: TypeName,
    /// 書いた場所の名前空間と型。
    scope: Vec<String>,
    arguments: Arguments,
    /// 使う側の近さ。
    reach: Scope,
    at: Node<'t>,
    /// 引数の終わりまでの節。
    call: Node<'t>,
}

pub(super) fn calls(index: &Index, file: &CallerFile<'_>) -> Vec<Call> {
    let source = file.source;
    let mut nesting = Nesting::default();
    let mut names = Names::default();
    let mut requests: Vec<Request<'_>> = Vec::new();
    // 開いている型の、深さと基底。
    let mut open: Vec<(usize, Option<TypeName>)> = Vec::new();
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _ = walk_preorder(file.root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        while open.last().is_some_and(|(start, _)| *start >= depth) {
            open.pop();
        }
        nesting.enter(node, depth, source);
        let scope = || nesting.path().to_vec();
        match node.kind() {
            "using_directive" => {
                names.using(node, source);
                return ControlFlow::Continue(Walk::Skip);
            }
            "class_declaration" | "struct_declaration" | "record_declaration" => {
                names.declared.insert(scope());
                let base = base_type(node).and_then(|base| TypeName::read(base, source));
                if let Some(name) = &base {
                    let inherited = inherited_calls(node, source);
                    requests.extend(inherited.into_iter().map(|(arguments, at)| Request {
                        name: name.clone(),
                        scope: scope(),
                        arguments,
                        reach: Scope::Derived,
                        at,
                        call: at,
                    }));
                }
                open.push((depth, base));
            }
            "constructor_initializer" => {
                let name = if has_token(node, "this") {
                    Some(TypeName::absolute(nesting.path()))
                } else {
                    open.last().and_then(|(_, base)| base.clone())
                };
                requests.extend(name.map(|name| Request {
                    name,
                    scope: scope(),
                    arguments: arguments(node, source),
                    reach: Scope::Derived,
                    at: node,
                    call: node,
                }));
            }
            "object_creation_expression" | "implicit_object_creation_expression" => {
                let ty = node.child_by_field_name("type");
                let name = ty.or_else(|| expected_type(&ancestors));
                if let Some(name) = name.and_then(|name| TypeName::read(name, source)) {
                    requests.push(Request {
                        name,
                        scope: scope(),
                        arguments: arguments(node, source),
                        reach: Scope::Outside,
                        at: ty.unwrap_or(node),
                        call: node,
                    });
                }
            }
            _ => {}
        }
        ancestors.push(node);
        ControlFlow::<(), _>::Continue(Walk::Descend)
    });
    let mut found = Vec::new();
    for request in requests {
        for change in names.targets(index, file, &request.name, &request.scope) {
            let arguments = request.arguments.clone();
            let call = Call::new(change, arguments, request.reach, request.at);
            found.push(call.up_to(request.call));
        }
    }
    found
}

/// 基底の並びの先頭。クラスは先頭にしか書けない。`record` では、引数の並びとまとめて 1 つのノードになる。
fn first_base(declaration: Node<'_>) -> Option<Node<'_>> {
    let list = children(declaration)
        .into_iter()
        .find(|child| child.kind() == "base_list")?;
    let bundled = children(list)
        .into_iter()
        .find(|child| child.kind() == "primary_constructor_base_type");
    Some(bundled.unwrap_or(list))
}

fn base_type(declaration: Node<'_>) -> Option<Node<'_>> {
    children(first_base(declaration)?).first().copied()
}

/// 型の宣言が、書かずに行うか見出しに書いた、基底のコンストラクターの呼び出し。
fn inherited_calls<'t>(declaration: Node<'t>, source: &[u8]) -> Vec<(Arguments, Node<'t>)> {
    // `class Sub(int id) : Rates(id)`。
    if let Some(base) = first_base(declaration)
        && let Some(written) = children(base).get(1)
        && written.kind() == "argument_list"
    {
        return vec![(arguments(base, source), base)];
    }
    let declared = declared(declaration, source);
    if declared.is_empty() || header_parameters(declaration).is_some() {
        return vec![(Arguments::default(), declaration)];
    }
    declared
        .into_iter()
        .filter(|constructor| {
            let parts = children(*constructor);
            !parts.iter().any(|p| p.kind() == "constructor_initializer")
        })
        .map(|constructor| (Arguments::default(), constructor))
        .collect()
}

/// `new(1)` の型を決める、宣言した型。
fn expected_type<'t>(ancestors: &[Node<'t>]) -> Option<Node<'t>> {
    let mut outer = ancestors.iter().rev().copied();
    let parent = outer.next()?;
    match parent.kind() {
        "variable_declarator" => outer.next()?.child_by_field_name("type"),
        "property_declaration" => parent.child_by_field_name("type"),
        "arrow_expression_clause" | "return_statement" => outer
            .find(|node| {
                matches!(
                    node.kind(),
                    "method_declaration"
                        | "local_function_statement"
                        | "property_declaration"
                        | "lambda_expression"
                        | "anonymous_method_expression"
                )
            })
            .and_then(|function| match function.kind() {
                "method_declaration" => function.child_by_field_name("returns"),
                "local_function_statement" | "property_declaration" => {
                    function.child_by_field_name("type")
                }
                _ => None,
            }),
        _ => None,
    }
}

/// `node` の直下の引数の並び。無ければ (`new Rates { A = 1 }`) 引数なし。
pub(super) fn arguments(node: Node<'_>, source: &[u8]) -> Arguments {
    let mut found = Arguments::default();
    let list = children(node)
        .into_iter()
        .find(|child| child.kind() == "argument_list");
    for argument in list.into_iter().flat_map(children) {
        let name = argument.child_by_field_name("name");
        found.push(name.map(|name| plain_name(name, source)));
    }
    found
}
