//! Kotlin の副コンストラクターと、クラスを呼び出す式・`super(...)` の呼び出し。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::contract::{Argument, Arguments, Contract, Kind, Parameter, Rules};
use super::{
    Call, CallerFile, Class, Constructor, Index, Meaning, Otherwise, Scope, children, compact,
    enclosing, has_token, lookup, name_of, name_parts, text,
};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

pub(super) fn child_of<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
    children(node)
        .into_iter()
        .find(|child| child.kind() == kind)
}

/// `package demo.app` の各部分。
fn package_of(root: Node<'_>, source: &[u8]) -> Vec<String> {
    let header = child_of(root, "package_header");
    let name = header.and_then(|header| child_of(header, "identifier"));
    name.and_then(|name| name_parts(text(name, source)))
        .unwrap_or_default()
}

fn is_type_declaration(kind: &str) -> bool {
    matches!(
        kind,
        "class_declaration" | "object_declaration" | "companion_object"
    )
}

fn type_name(declaration: Node<'_>, source: &[u8]) -> Option<String> {
    // 名前を書かない `companion object` は `Companion`。
    let name = child_of(declaration, "type_identifier").map(|name| text(name, source));
    name.or_else(|| (declaration.kind() == "companion_object").then_some("Companion"))
        .map(|name| name.trim_matches('`').to_owned())
}

pub(super) fn classes(root: Node<'_>, source: &[u8]) -> Vec<Class> {
    let package = package_of(root, source);
    let mut found = Vec::new();
    let mut open: Vec<(usize, Vec<String>)> = Vec::new();
    let _ = walk_preorder(root, Children::Named, |node, depth| {
        while open.last().is_some_and(|(start, _)| *start >= depth) {
            open.pop();
        }
        match node.kind() {
            kind if is_type_declaration(kind) => {
                let outer = open.last().map_or(&package, |(_, path)| path);
                let name = type_name(node, source).unwrap_or_default();
                let path = [outer.as_slice(), &[name]].concat();
                if kind == "class_declaration" && !has_token(node, "interface") {
                    let mut class = Class::new(path.clone(), package.len(), node);
                    class.constructors = constructors(node, source);
                    class.otherwise = Otherwise::Provided(Contract::empty(Rules::STRICT));
                    found.push(class);
                }
                open.push((depth, path));
            }
            "function_body" | "lambda_literal" => return ControlFlow::Continue(Walk::Skip),
            _ => {}
        }
        ControlFlow::<(), _>::Continue(Walk::Descend)
    });
    found
}

/// 本体に書いた副コンストラクター。
fn secondary(declaration: Node<'_>) -> Vec<Node<'_>> {
    let body = children(declaration)
        .into_iter()
        .find(|child| matches!(child.kind(), "class_body" | "enum_class_body"));
    let members = body.map_or_else(Vec::new, children).into_iter();
    members
        .filter(|member| member.kind() == "secondary_constructor")
        .collect()
}

fn constructors(declaration: Node<'_>, source: &[u8]) -> Vec<Constructor> {
    let written = secondary(declaration).into_iter().filter_map(|member| {
        let parameters = child_of(member, "function_value_parameters")?;
        Some((member, parameters))
    });
    let header = child_of(declaration, "primary_constructor").map(|header| (header, header));
    written
        .map(|found| (found, false))
        .chain(header.map(|found| (found, true)))
        .map(|((member, parameters), in_header)| {
            let contract = contract(parameters, source);
            let mut constructor = Constructor::new(member, parameters, source)
                .with_contract(parameters, Some(contract));
            let modifiers = child_of(member, "modifiers").map_or("", |m| text(m, source));
            constructor.scope = if modifiers.contains("private") {
                Scope::Inside
            } else if modifiers.contains("protected") {
                Scope::Derived
            } else {
                Scope::Outside
            };
            constructor.in_header = in_header;
            constructor
        })
        .collect()
}

pub(super) fn contract(parameters: Node<'_>, source: &[u8]) -> Contract {
    let mut found: Vec<Parameter> = Vec::new();
    let mut gathers = false;
    let mut free = Kind::Either;
    let mut cursor = parameters.walk();
    for node in parameters.children(&mut cursor) {
        match node.kind() {
            "parameter_modifiers" => gathers = text(node, source).contains("vararg"),
            "parameter" | "class_parameter" => {
                let name = child_of(node, "simple_identifier").map(|name| text(name, source));
                let modifiers = child_of(node, "modifiers").map_or("", |m| text(m, source));
                gathers |= modifiers.contains("vararg");
                let kind = if gathers { Kind::Rest } else { free };
                // 可変長の引数にも、名前を付けて配列を渡せる。
                if gathers {
                    // 可変長の引数の後ろは、名前でだけ渡せる。
                    free = Kind::Named;
                }
                let parts = children(node).into_iter();
                let ty = parts
                    .skip_while(|part| part.kind() != "simple_identifier")
                    .nth(1);
                found.push(
                    Parameter::new(kind, name)
                        .labeled(name)
                        .typed(Some(ty.map_or_else(String::new, |ty| compact(ty, source))))
                        .optional(has_token(node, "=")),
                );
                gathers = false;
            }
            // 副コンストラクターの既定値は、引数の次の兄弟になる。
            "=" => {
                if let Some(parameter) = found.last_mut() {
                    parameter.optional = true;
                }
            }
            _ => {}
        }
    }
    Contract {
        rules: Rules::STRICT,
        parameters: found,
    }
}

/// 呼び出す側のファイルで、クラスの名前を決めるもの。
struct Names {
    package: Vec<String>,
    /// 名前を書いた import。別名があれば、その名前。
    imports: HashMap<String, Vec<String>>,
    /// `import demo.*` のパッケージ。
    stars: Vec<Vec<String>>,
    declared: HashSet<Vec<String>>,
}

impl Names {
    fn read(root: Node<'_>, source: &[u8]) -> Self {
        let mut names = Self {
            package: package_of(root, source),
            imports: HashMap::new(),
            stars: Vec::new(),
            declared: HashSet::new(),
        };
        let lists = children(root).into_iter();
        for import in lists
            .filter(|child| child.kind() == "import_list")
            .flat_map(children)
        {
            let path = child_of(import, "identifier");
            let Some(path) = path.and_then(|path| name_parts(text(path, source))) else {
                continue;
            };
            let alias = child_of(import, "import_alias")
                .and_then(|alias| child_of(alias, "type_identifier"))
                .map(|alias| text(alias, source).to_owned());
            if text(import, source).trim_end().ends_with('*') {
                names.stars.push(path);
            } else if let Some(local) = alias.or_else(|| path.last().cloned()) {
                names.imports.insert(local, path);
            }
        }
        names
    }

    /// 変更したクラスか、別名で取り込んだものと同じ名前か。
    fn may_construct(&self, index: &Index, parts: &[String]) -> bool {
        let last = parts.last();
        last.is_some_and(|last| index.names.contains_key(last))
            || self.imports.contains_key(&parts[0])
    }

    /// `scope` に書いた `parts` が、変更したクラスを指すか。
    fn refers_to(&self, parts: &[String], scope: &[String], target: &[String]) -> bool {
        let is_other = |path: &[String]| self.declared.contains(path);
        // 囲む型の中、import した名前、同じパッケージ、`import demo.*` の順に探す。
        let nested = enclosing(scope).take_while(|scope| scope.len() > self.package.len());
        if let Some(meaning) = lookup(nested, parts, target, is_other) {
            return meaning == Meaning::Target;
        }
        if let Some(imported) = self.imports.get(&parts[0]) {
            return [imported, &parts[1..]].concat() == target;
        }
        let packages = std::iter::once(&self.package).chain(&self.stars);
        if let Some(meaning) = lookup(packages.map(Vec::as_slice), parts, target, is_other) {
            return meaning == Meaning::Target;
        }
        // 完全修飾名。
        target == parts
    }
}

struct Request<'t> {
    parts: Vec<String>,
    scope: Vec<String>,
    arguments: Arguments,
    reach: Scope,
    at: Node<'t>,
}

pub(super) fn calls(index: &Index, file: &CallerFile<'_>) -> Vec<Call> {
    let source = file.source;
    let mut names = Names::read(file.root, source);
    let mut requests: Vec<Request<'_>> = Vec::new();
    // 開いている型の、深さ・経路・継承する型。
    let mut open: Vec<(usize, Vec<String>, Vec<Vec<String>>)> = Vec::new();
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _ = walk_preorder(file.root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        while open.last().is_some_and(|(start, ..)| *start >= depth) {
            open.pop();
        }
        let scope = || {
            let own = open.last().map(|(_, path, _)| path);
            own.unwrap_or(&names.package).clone()
        };
        match node.kind() {
            "import_list" => return ControlFlow::Continue(Walk::Skip),
            kind if is_type_declaration(kind) => {
                let name = type_name(node, source).unwrap_or_default();
                let path = [scope(), vec![name]].concat();
                let bases = supertypes(node, source);
                // 主コンストラクターも委譲も書かない副コンストラクターは、`super()` を呼ぶ。
                if child_of(node, "primary_constructor").is_none() {
                    let implicit = secondary(node).into_iter().filter(|constructor| {
                        child_of(*constructor, "constructor_delegation_call").is_none()
                    });
                    for constructor in implicit {
                        requests.extend(bases.iter().map(|base| Request {
                            parts: base.clone(),
                            scope: path.clone(),
                            arguments: Arguments::default(),
                            reach: Scope::Derived,
                            at: constructor,
                        }));
                    }
                }
                names.declared.insert(path.clone());
                open.push((depth, path, bases));
            }
            "constructor_invocation" => {
                let ty = child_of(node, "user_type");
                if let Some(parts) = ty.and_then(|ty| name_parts(text(ty, source))) {
                    requests.push(Request {
                        parts,
                        scope: scope(),
                        arguments: arguments(node, source),
                        reach: Scope::Derived,
                        at: node,
                    });
                }
            }
            "constructor_delegation_call" => {
                let (own, bases) = open.last().map_or((&[][..], &[][..]), |(_, path, bases)| {
                    (path.as_slice(), bases.as_slice())
                });
                let own = own.last().map(|own| vec![own.clone()]);
                let targets = if has_token(node, "this") {
                    own.into_iter().collect()
                } else {
                    bases.to_vec()
                };
                requests.extend(targets.into_iter().map(|parts| Request {
                    parts,
                    scope: scope(),
                    arguments: arguments(node, source),
                    reach: Scope::Derived,
                    at: node,
                }));
            }
            "call_expression" => {
                let parts = children(node);
                if let [callee, _, ..] = parts.as_slice()
                    && matches!(callee.kind(), "simple_identifier" | "navigation_expression")
                    && let Some(parts) = name_of(*callee, source)
                    && names.may_construct(index, &parts)
                {
                    requests.push(Request {
                        parts,
                        scope: scope(),
                        arguments: call_arguments(node, ancestors.last().copied(), source),
                        reach: Scope::Outside,
                        at: node,
                    });
                }
            }
            // `::Rates`。`Rates::class` は、型だけを子に持つ。
            "callable_reference" => {
                if let [name] = children(node).as_slice()
                    && name.kind() == "simple_identifier"
                {
                    requests.push(Request {
                        parts: vec![text(*name, source).to_owned()],
                        scope: scope(),
                        arguments: Arguments::unknown(),
                        reach: Scope::Outside,
                        at: node,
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
        // import の別名は、元のクラスの名前で探す。
        let imported = names
            .imports
            .get(&request.parts[0])
            .filter(|_| request.parts.len() == 1);
        let path = imported.unwrap_or(&request.parts);
        let last = &path[path.len() - 1];
        for (change, named) in index.named(file, last) {
            if names.refers_to(&request.parts, &request.scope, &named.product.path) {
                let arguments = request.arguments.clone();
                found.push(Call::new(change, arguments, request.reach, request.at));
            }
        }
    }
    found
}

/// 括弧を付けずに書いた、継承する型。
fn supertypes(declaration: Node<'_>, source: &[u8]) -> Vec<Vec<String>> {
    children(declaration)
        .into_iter()
        .filter(|child| child.kind() == "delegation_specifier")
        .filter_map(|specifier| child_of(specifier, "user_type"))
        .filter_map(|ty| name_parts(text(ty, source)))
        .collect()
}

fn closure_of(suffix: Node<'_>) -> Option<Argument> {
    child_of(suffix, "annotated_lambda").map(|_| Argument::Trailing)
}

/// 呼び出し `call` に書いた引数。`outer` は、`call` を囲む節。
pub(super) fn call_arguments(call: Node<'_>, outer: Option<Node<'_>>, source: &[u8]) -> Arguments {
    let parts = children(call);
    let Some(suffix) = parts.get(1) else {
        return Arguments::unknown();
    };
    let mut found = arguments(*suffix, source);
    // `Rates(1) { ... }` は、`Rates(1)` の結果を呼ぶ形に読まれる。
    if let Some(outer) = outer.filter(|outer| outer.kind() == "call_expression")
        && let [inner, closure, ..] = children(outer).as_slice()
        && *inner == call
    {
        found.items.extend(closure_of(*closure));
    }
    found
}

/// `node` の直下の引数の並び。
fn arguments(node: Node<'_>, source: &[u8]) -> Arguments {
    let mut found = Arguments::default();
    let list = child_of(node, "value_arguments");
    for argument in list.into_iter().flat_map(children) {
        let is_spread =
            has_token(argument, "*") || child_of(argument, "spread_expression").is_some();
        if is_spread {
            found.more_positional = true;
            continue;
        }
        let name = child_of(argument, "simple_identifier").filter(|_| has_token(argument, "="));
        found.push(name.map(|name| text(name, source)));
    }
    found.items.extend(closure_of(node));
    found
}
