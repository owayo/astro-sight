//! C# のコンストラクターと、`new`・`base(...)`・`this(...)` の呼び出し。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::super::stale_calls::syntax;
use super::contract::{Arguments, Contract, Kind, Parameter, Rules};
use super::{
    Call, CallerFile, Class, Constructor, Index, Meaning, Operation, Otherwise, Product, Scope,
    children, compact, enclosing, has_token, lookup, name_parts, text,
};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

pub(super) mod extensions;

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
                if node.kind() == "record_declaration" {
                    class.record = Some(Box::new(Record::read(node, source)));
                }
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

/// 主コンストラクターから生成される Deconstruct と、本体に書いたものの出力型。
#[derive(Clone, Debug)]
pub(super) struct Record {
    generated: Vec<String>,
    declared: Vec<Vec<String>>,
    /// 拡張メソッドが参照する位置指定プロパティの名前を、宣言から確かめられる場合だけ残す。
    property_names: Option<Vec<String>>,
}

pub(super) struct Deconstruction {
    pub(super) count: usize,
    /// 拡張メソッドと照合できる場合に限り、変更前の出力型を残す。
    extension_outputs: Option<Vec<String>>,
}

impl Record {
    fn read(node: Node<'_>, source: &[u8]) -> Self {
        let header = header_parameters(node);
        let generated = header
            .into_iter()
            .flat_map(children)
            .filter(|param| param.kind() == "parameter")
            .filter_map(|param| param.child_by_field_name("type"))
            // `params` の型だけは引数の並びの直下にある。
            .chain(header.and_then(|list| list.child_by_field_name("type")))
            .map(|ty| compact(ty, source))
            .collect();
        let declared = node
            .child_by_field_name("body")
            .into_iter()
            .flat_map(children)
            .filter_map(|member| deconstruct_outputs(member, source))
            .collect();
        let property_names = header
            .filter(|_| !node.has_error() && !modifiers(node, source).contains(&"partial"))
            .filter(|_| {
                !children(node)
                    .iter()
                    .any(|n| matches!(n.kind(), "type_parameter_list" | "base_list"))
            })
            .map(|parameters| {
                children(parameters)
                    .into_iter()
                    .filter(|param| param.kind() == "parameter")
                    .filter_map(|param| param.child_by_field_name("name"))
                    .map(|name| plain_name(name, source).to_owned())
                    .collect()
            });
        Self {
            generated,
            declared,
            property_names,
        }
    }

    /// 元の分解と同じ出力型を持つ公開メソッドが一意なら、位置パターンでも使える。
    pub(super) fn preserved_arity(&self, new: &Self) -> Option<usize> {
        let count = self.generated.len();
        let mut methods = new.declared.iter().filter(|types| types.len() == count);
        (count > 0
            && self.property_names.as_ref()?.len() == count
            && new.property_names.is_some()
            && new.generated.len() != count
            && methods.next()? == &self.generated
            && methods.next().is_none())
        .then_some(count)
    }

    pub(super) fn lost_deconstruction(&self, new: &Self) -> Option<Deconstruction> {
        let count = self.generated.len();
        if count == 0 || new.generated.len() == count || new.declared.contains(&self.generated) {
            return None;
        }
        // 既存の位置指定プロパティを保った追加に限る。同じ個数のインスタンスメソッドがあれば優先される。
        let names = self
            .property_names
            .as_ref()
            .zip(new.property_names.as_ref());
        let can_extend = new.generated.starts_with(&self.generated)
            && names.is_some_and(|(old, current)| old.len() == count && current.starts_with(old))
            && !self
                .declared
                .iter()
                .chain(&new.declared)
                .any(|outputs| outputs.len() == count);
        Some(Deconstruction {
            count,
            extension_outputs: can_extend.then(|| self.generated.clone()),
        })
    }
}

fn deconstruct_outputs(method: Node<'_>, source: &[u8]) -> Option<Vec<String>> {
    if method.kind() != "method_declaration" || modifiers(method, source).contains(&"static") {
        return None;
    }
    let outputs = children(method.child_by_field_name("parameters")?);
    deconstruct_signature(method, &outputs, source)
}

/// 拡張メソッドでは、先頭のレシーバーを除いた並びを渡す。
fn deconstruct_signature(
    method: Node<'_>,
    outputs: &[Node<'_>],
    source: &[u8],
) -> Option<Vec<String>> {
    if plain_name(method.child_by_field_name("name")?, source) != "Deconstruct"
        || text(method.child_by_field_name("returns")?, source) != "void"
        || method.child_by_field_name("type_parameters").is_some()
        || !modifiers(method, source).contains(&"public")
    {
        return None;
    }
    outputs
        .iter()
        .map(|&param| {
            if !modifiers(param, source).contains(&"out") {
                return None;
            }
            Some(compact(param.child_by_field_name("type")?, source))
        })
        .collect()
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
        Constructor::new(declaration, parameters, source).with_contract(parameters, contract)
    }));
    // 構造体は、いつも引数なしで作れる。
    if declaration.kind() == "struct_declaration" || has_token(declaration, "struct") {
        found.push(Constructor::provided(Contract::empty(Rules::STRICT)));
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

/// 分解する値の型。修飾を残して、生成と同じ名前空間・別名の規則で照合する。
#[derive(Default)]
struct Locals<'t, 's> {
    bindings: HashMap<&'s str, Vec<Binding<'t>>>,
    members: Vec<Members<'t, 's>>,
}

struct Binding<'t> {
    end: usize,
    ty: Option<Node<'t>>,
}

/// メンバーは宣言よりも前で使えるので、型に入るときに直下の宣言を集める。
struct Members<'t, 's> {
    end: usize,
    values: HashMap<&'s str, Node<'t>>,
    methods: HashMap<&'s str, Node<'t>>,
}

impl<'t, 's> Members<'t, 's> {
    fn read(owner: Node<'t>, source: &'s [u8]) -> Self {
        let mut values = HashMap::new();
        let mut methods = HashMap::new();
        let body = owner.child_by_field_name("body");
        for member in body.into_iter().flat_map(children) {
            let name = member.child_by_field_name("name");
            match member.kind() {
                "field_declaration" => {
                    for declaration in children(member) {
                        let Some(ty) = declaration.child_by_field_name("type") else {
                            continue;
                        };
                        for variable in children(declaration) {
                            if variable.kind() == "variable_declarator"
                                && let Some(name) = variable.child_by_field_name("name")
                            {
                                values.insert(plain_name(name, source), ty);
                            }
                        }
                    }
                }
                "property_declaration" => {
                    if let (Some(name), Some(ty)) = (name, member.child_by_field_name("type")) {
                        values.insert(plain_name(name, source), ty);
                    }
                }
                "method_declaration" => {
                    if let (Some(name), Some(ty)) = (name, member.child_by_field_name("returns"))
                        && member.child_by_field_name("type_parameters").is_none()
                        && let Some(params) = member.child_by_field_name("parameters")
                        && children(params).is_empty()
                    {
                        methods.insert(plain_name(name, source), ty);
                    }
                }
                _ => {}
            }
        }
        Self {
            end: owner.end_byte(),
            values,
            methods,
        }
    }
}

impl<'t, 's> Locals<'t, 's> {
    fn value_type(&mut self, mut value: Node<'t>, source: &[u8]) -> Option<Node<'t>> {
        let mut indices = 0;
        let mut ty = loop {
            match value.kind() {
                "parenthesized_expression" | "with_expression" => {
                    value = *children(value).first()?
                }
                "element_access_expression" => {
                    indices += 1;
                    value = value.child_by_field_name("expression")?;
                }
                "object_creation_expression" | "array_creation_expression" | "cast_expression" => {
                    break value.child_by_field_name("type")?;
                }
                _ => break self.named_type(value, source)?,
            }
        };
        for _ in 0..indices {
            if ty.kind() != "array_type" {
                return None;
            }
            ty = ty.child_by_field_name("type")?;
        }
        Some(ty)
    }

    fn named_type(&mut self, mut value: Node<'t>, source: &[u8]) -> Option<Node<'t>> {
        let method = value.kind() == "invocation_expression";
        if method {
            if !children(value.child_by_field_name("arguments")?).is_empty() {
                return None;
            }
            value = value.child_by_field_name("function")?;
        }
        let (name, scopes) = match value.kind() {
            "identifier" => {
                let name = plain_name(value, source);
                if let Some(bindings) = self.bindings.get_mut(name) {
                    while bindings.last().is_some_and(|b| b.end <= value.start_byte()) {
                        bindings.pop();
                    }
                    if let Some(binding) = bindings.last() {
                        // 型が分からないローカル変数も同名のメンバーを隠す。
                        return binding.ty.filter(|_| !method);
                    }
                }
                (name, self.members.as_slice())
            }
            "member_access_expression" if has_token(value, "this") => {
                let name = plain_name(value.child_by_field_name("name")?, source);
                (name, std::slice::from_ref(self.members.last()?))
            }
            _ => return None,
        };
        scopes.iter().rev().find_map(|members| {
            let types = if method {
                &members.methods
            } else {
                &members.values
            };
            types.get(name).copied()
        })
    }

    /// 宣言を記録しながら、分解なら右辺の型と受け取る個数を返す。
    fn deconstruction(
        &mut self,
        node: Node<'t>,
        ancestors: &[Node<'t>],
        source: &'s [u8],
    ) -> Option<(TypeName, usize)> {
        while self
            .members
            .last()
            .is_some_and(|m| m.end <= node.start_byte())
        {
            self.members.pop();
        }
        if is_type_declaration(node.kind()) {
            self.members.push(Members::read(node, source));
            return None;
        }
        let field = |name| node.child_by_field_name(name);
        let (value, count) = match node.kind() {
            "parameter" => {
                let [.., owner, _list] = ancestors else {
                    return None;
                };
                let name = plain_name(field("name")?, source);
                self.bindings.entry(name).or_default().push(Binding {
                    end: owner.end_byte(),
                    ty: field("type"),
                });
                return None;
            }
            "variable_declarator" => {
                let [.., outer, statement, declaration] = ancestors else {
                    return None;
                };
                if statement.kind() == "field_declaration" {
                    return None;
                }
                let name = plain_name(field("name")?, source);
                let ty = declaration.child_by_field_name("type")?;
                let ty = if ty.kind() == "implicit_type" {
                    self.value_type(*children(node).get(1)?, source)
                } else {
                    Some(ty)
                };
                let end = match statement.kind() {
                    "local_declaration_statement" if outer.kind() == "global_statement" => {
                        ancestors.first()?.end_byte()
                    }
                    "local_declaration_statement" => outer.end_byte(),
                    _ => statement.end_byte(),
                };
                self.bindings
                    .entry(name)
                    .or_default()
                    .push(Binding { end, ty });
                return None;
            }
            "assignment_expression" => (field("right")?, deconstruction_arity(field("left")?)?),
            "declaration_expression" | "tuple_expression" => {
                // foreach の本体を呼び出しの範囲に含めない。
                let statement = ancestors.last()?;
                if statement.kind() != "foreach_statement"
                    || statement.child_by_field_name("left") != Some(node)
                {
                    return None;
                }
                let count = deconstruction_arity(node)?;
                let collection = statement.child_by_field_name("right")?;
                let mut array = self.value_type(collection, source)?;
                if array.kind() == "nullable_type" {
                    array = array.child_by_field_name("type")?;
                }
                if array.kind() != "array_type" {
                    return None;
                }
                let element = array.child_by_field_name("type")?;
                return Some((TypeName::read(element, source)?, count));
            }
            "recursive_pattern" | "declaration_pattern" => {
                let positions = children(node).into_iter().find(|part| {
                    matches!(
                        part.kind(),
                        "positional_pattern_clause" | "parenthesized_variable_designation"
                    )
                })?;
                let count = children(positions).len();
                if let Some(ty) = field("type").filter(|ty| ty.kind() != "implicit_type") {
                    return Some((TypeName::read(ty, source)?, count));
                }
                (pattern_value(ancestors)?, count)
            }
            "invocation_expression" => {
                let method = field("function")?;
                let arguments = field("arguments")?;
                if let Some(ty) = invocation_pattern(node, method, ancestors) {
                    let ty = if ty.kind() == "implicit_type" {
                        self.value_type(method.child_by_field_name("left")?, source)?
                    } else {
                        ty
                    };
                    return Some((TypeName::read(ty, source)?, children(arguments).len()));
                }
                if plain_name(method.child_by_field_name("name")?, source) != "Deconstruct" {
                    return None;
                }
                let receiver = syntax::csharp_receiver(method, ancestors)?;
                let args = children(arguments);
                if !args.iter().all(|arg| has_token(*arg, "out")) {
                    return None;
                }
                (receiver, args.len())
            }
            _ => return None,
        };
        let ty = self.value_type(value, source)?;
        Some((TypeName::read(ty, source)?, count))
    }
}

/// 代入と foreach の左辺に書く `(x, y)` と `var (x, y)` の要素数。
fn deconstruction_arity(left: Node<'_>) -> Option<usize> {
    let tuple = match left.kind() {
        "tuple_expression" => left,
        "declaration_expression" => children(left)
            .into_iter()
            .find(|part| part.kind() == "parenthesized_variable_designation")?,
        _ => return None,
    };
    Some(children(tuple).len())
}

/// 型を書かなかった位置パターンが直接照合する値。
fn pattern_value<'t>(ancestors: &[Node<'t>]) -> Option<Node<'t>> {
    let (parent, outer) = ancestors.split_last()?;
    match parent.kind() {
        "is_pattern_expression" => parent.child_by_field_name("expression"),
        "switch_expression_arm" => {
            let switch = outer.last()?;
            let mut cursor = switch.walk();
            switch
                .named_children(&mut cursor)
                .find(|child| !child.is_extra())
        }
        "switch_section" => {
            let [.., switch, _body] = outer else {
                return None;
            };
            switch.child_by_field_name("value")
        }
        _ => None,
    }
}

/// 文法上、`x is Rect(a, b)` は `(x is Rect)(a, b)` または `x is (Rect(a, b))` の形にもなる。
fn invocation_pattern<'t>(
    node: Node<'t>,
    method: Node<'t>,
    ancestors: &[Node<'t>],
) -> Option<Node<'t>> {
    if method.kind() == "is_expression" {
        return method.child_by_field_name("right");
    }
    if method.kind() == "is_pattern_expression" {
        let mut pattern = method.child_by_field_name("pattern")?;
        while pattern.kind() == "negated_pattern" {
            pattern = *children(pattern).first()?;
        }
        return (pattern.kind() == "constant_pattern").then_some(pattern);
    }
    let (parent, outer) = ancestors.split_last()?;
    match parent.kind() {
        "constant_pattern" | "switch_section" => Some(method),
        "binary_expression"
            if parent.child_by_field_name("left") == Some(node)
                && outer.last()?.kind() == "constant_pattern" =>
        {
            Some(method)
        }
        _ => None,
    }
}

struct Request<'t> {
    name: TypeName,
    /// 書いた場所の名前空間と型。
    scope: Vec<String>,
    operation: Operation,
    at: Node<'t>,
    /// 引数の終わりまでの節。
    call: Node<'t>,
}

pub(super) fn calls(index: &Index, file: &CallerFile<'_>) -> Vec<Call> {
    let source = file.source;
    let mut nesting = Nesting::default();
    let mut names = Names::default();
    let mut requests: Vec<Request<'_>> = Vec::new();
    let mut locals = index
        .changes
        .iter()
        .any(|change| change.lost_deconstruction.is_some())
        .then(Locals::default);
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
        if let Some(locals) = &mut locals
            && let Some((name, count)) = locals.deconstruction(node, &ancestors, source)
        {
            requests.push(Request {
                name,
                scope: scope(),
                operation: Operation::Deconstruct {
                    count,
                    package: nesting.package(),
                },
                at: node,
                call: node,
            });
        }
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
                        operation: Operation::Construct(arguments, Scope::Derived),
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
                    operation: Operation::Construct(arguments(node, source), Scope::Derived),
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
                        operation: Operation::Construct(arguments(node, source), Scope::Outside),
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
        let targets = names.targets(index, file, &request.name, &request.scope);
        if let [change] = targets.as_slice()
            && index.csharp_extensions.contains(change)
            && extensions::applies(&request, &index.changes[*change].product, file)
        {
            continue;
        }
        for change in targets {
            let call = Call::at(change, request.operation.clone(), request.at);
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
