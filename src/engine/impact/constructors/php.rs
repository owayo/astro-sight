//! PHP の `__construct` と、`new`・`parent::__construct` の呼び出し。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::contract::{Arguments, Contract, Kind, Parameter, Rules};
use super::{
    Call, CallerFile, Class, Constructor, Index, MAX_INHERITANCE, Otherwise, Scope, children,
    compact, has_token, text,
};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

const RULES: Rules = Rules {
    drops_extra: true,
    accepts,
    ..Rules::STRICT
};

/// `?int`・`int|string` のような型 `new` が、`old` のどの型も受けるか。
fn accepts(new: &str, old: &str) -> bool {
    let members = |ty: &str| -> Vec<String> {
        let plain = ty.trim_start_matches('?');
        let null = (plain.len() < ty.len()).then_some("null");
        plain.split('|').chain(null).map(str::to_owned).collect()
    };
    let new = members(new);
    let has = |ty: &str| new.iter().any(|new| new == ty);
    members(old)
        .iter()
        .all(|old| has(old) || old == "int" && has("float"))
}

/// 名前空間と `use` から決まる、クラスの完全修飾名。クラスの名前は大文字と小文字を区別しないので、
/// 小文字にそろえる。
#[derive(Default)]
struct Names {
    namespace: Vec<String>,
    imports: HashMap<String, Vec<String>>,
}

impl Names {
    fn read(&mut self, node: Node<'_>, source: &[u8]) {
        match node.kind() {
            "namespace_definition" => {
                let name = node.child_by_field_name("name");
                self.namespace = name.map_or_else(Vec::new, |name| parts(name, source));
                self.imports.clear();
            }
            "namespace_use_declaration" => self.import(node, source),
            _ => {}
        }
    }

    fn import(&mut self, declaration: Node<'_>, source: &[u8]) {
        let names_value = |node: Node<'_>| has_token(node, "function") || has_token(node, "const");
        if names_value(declaration) {
            return;
        }
        let mut prefix = Vec::new();
        for child in children(declaration) {
            let clauses = match child.kind() {
                "namespace_name" => {
                    prefix = parts(child, source);
                    continue;
                }
                "namespace_use_group" => children(child),
                _ => vec![child],
            };
            for clause in clauses.into_iter().filter(|clause| !names_value(*clause)) {
                let alias = clause.child_by_field_name("alias");
                let Some(name) = clause.named_child(0) else {
                    continue;
                };
                let path = [prefix.as_slice(), &parts(name, source)].concat();
                let local = alias.map_or_else(
                    || path.last().cloned(),
                    |alias| Some(text(alias, source).to_ascii_lowercase()),
                );
                self.imports.extend(local.map(|local| (local, path)));
            }
        }
    }

    fn resolve(&self, name: Node<'_>, source: &[u8]) -> Option<Vec<String>> {
        matches!(name.kind(), "name" | "qualified_name" | "relative_name").then_some(())?;
        let mut path = parts(name, source);
        match name.kind() {
            "qualified_name" if text(name, source).starts_with('\\') => return Some(path),
            "name" | "qualified_name" => {
                if let Some(imported) = self.imports.get(path.first()?) {
                    return Some([imported, &path[1..]].concat());
                }
            }
            // `namespace\Rates`。
            "relative_name" => {
                if path.first().is_some_and(|first| first == "namespace") {
                    path.remove(0);
                }
            }
            _ => return None,
        }
        Some([self.namespace.as_slice(), &path].concat())
    }
}

/// `Demo\App\Rates` の各部分。
fn parts(name: Node<'_>, source: &[u8]) -> Vec<String> {
    text(name, source)
        .split('\\')
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty())
        .collect()
}

pub(super) fn classes(root: Node<'_>, source: &[u8]) -> Vec<Class> {
    let mut names = Names::default();
    let mut found = Vec::new();
    let _ = walk_preorder(root, Children::Named, |node, _| {
        names.read(node, source);
        match node.kind() {
            "class_declaration" => {
                if let Some(name) = node.child_by_field_name("name") {
                    let package = names.namespace.len();
                    let mut path = names.namespace.clone();
                    path.push(text(name, source).to_ascii_lowercase());
                    let mut class = Class::new(path, package, node);
                    class.name = text(name, source).to_owned();
                    class.constructors = members(node, "method_declaration")
                        .into_iter()
                        .filter(|method| is_constructor(*method, source))
                        .filter_map(|method| constructor(method, source))
                        .collect();
                    class.otherwise = otherwise(node, source, &names);
                    found.push(class);
                }
                ControlFlow::Continue(Walk::Skip)
            }
            "trait_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "anonymous_function"
            | "namespace_use_declaration" => ControlFlow::Continue(Walk::Skip),
            _ => ControlFlow::<(), _>::Continue(Walk::Descend),
        }
    });
    found
}

/// 本体に直に書いた、`kind` のメンバー。
fn members<'t>(class: Node<'t>, kind: &str) -> Vec<Node<'t>> {
    let body = class.child_by_field_name("body");
    let members = body.map_or_else(Vec::new, children).into_iter();
    members.filter(|member| member.kind() == kind).collect()
}

fn is_constructor(method: Node<'_>, source: &[u8]) -> bool {
    let name = method.child_by_field_name("name");
    name.is_some_and(|name| text(name, source).eq_ignore_ascii_case("__construct"))
}

/// 継承するクラスの完全修飾名。
fn base_of(class: Node<'_>, source: &[u8], names: &Names) -> Option<Option<Vec<String>>> {
    let clause = children(class)
        .into_iter()
        .find(|child| child.kind() == "base_clause")?;
    let base = children(clause).first().copied()?;
    Some(names.resolve(base, source))
}

fn otherwise(class: Node<'_>, source: &[u8], names: &Names) -> Otherwise {
    // トレイトが `__construct` を持つことがある。
    if !members(class, "use_declaration").is_empty() {
        return Otherwise::Unknown;
    }
    match base_of(class, source, names) {
        None => Otherwise::Provided(Contract::empty(RULES)),
        Some(base) => Otherwise::Inherited(vec![base]),
    }
}

pub(super) fn constructor(method: Node<'_>, source: &[u8]) -> Option<Constructor> {
    let parameters = method.child_by_field_name("parameters")?;
    let mut found = Vec::new();
    for parameter in children(parameters) {
        let field = |name| parameter.child_by_field_name(name);
        let spelling = field("name").map_or("", |name| text(name, source));
        let name = Some(spelling.trim_start_matches(['&', '$', ' ']));
        // 書いた型は、実行時に確かめられる。
        let is_reference = field("reference_modifier").is_some() || spelling.starts_with('&');
        let ty = field("type").map(|ty| compact(ty, source).to_ascii_lowercase());
        let ty = ty.filter(|ty| ty != "mixed");
        let ty = if is_reference {
            Some(format!("&{}", ty.unwrap_or_default()))
        } else {
            ty
        };
        if parameter.kind() == "variadic_parameter" {
            // 知らない名前の引数も、可変長の引数に入る。
            found.push(Parameter::new(Kind::Rest, name).typed(ty.clone()));
            found.push(Parameter::new(Kind::NamedRest, name).typed(ty));
        } else {
            let has_default = field("default_value").is_some();
            let parameter = Parameter::new(Kind::Either, name).typed(ty);
            found.push(parameter.optional(has_default));
        }
    }
    let contract = Contract {
        rules: RULES,
        parameters: found,
    };
    let mut constructor =
        Constructor::new(method, parameters, source).with_contract(parameters, Some(contract));
    let modifier = children(method)
        .into_iter()
        .find(|child| child.kind() == "visibility_modifier");
    let modifier = modifier.map(|modifier| text(modifier, source).to_ascii_lowercase());
    constructor.scope = match modifier.as_deref() {
        Some("private") => Scope::Inside,
        Some("protected") => Scope::Derived,
        _ => Scope::Outside,
    };
    Some(constructor)
}

/// 呼び出す側のファイルのクラス。
struct LocalClass {
    path: Vec<String>,
    base: Option<Vec<String>>,
    has_constructor: bool,
}

impl LocalClass {
    fn read(class: Node<'_>, path: Vec<String>, source: &[u8], names: &Names) -> Self {
        let methods = members(class, "method_declaration");
        Self {
            path,
            base: base_of(class, source, names).flatten(),
            has_constructor: methods.iter().any(|m| is_constructor(*m, source)),
        }
    }
}

/// 生成の呼び出しに書いた型。
enum Callee {
    Path(Vec<String>),
    /// 囲むクラス自身 (`self`・`static`)。
    Own(usize),
    /// 囲むクラスの基底 (`parent`)。
    Base(usize),
}

struct Request<'t> {
    callee: Callee,
    call: Node<'t>,
    reach: Scope,
    at: Node<'t>,
}

pub(super) fn calls(index: &Index, file: &CallerFile<'_>) -> Vec<Call> {
    let source = file.source;
    let mut names = Names::default();
    let mut classes: Vec<LocalClass> = Vec::new();
    // 開いているクラスの深さと番号。トレイトの `self` は、使う側のクラスなので `None`。
    let mut open: Vec<(usize, Option<usize>)> = Vec::new();
    let mut requests: Vec<Request<'_>> = Vec::new();
    let _ = walk_preorder(file.root, Children::Named, |node, depth| {
        while open.last().is_some_and(|&(start, _)| start >= depth) {
            open.pop();
        }
        names.read(node, source);
        let own = open.last().and_then(|&(_, class)| class);
        let callee = |name: Node<'_>| {
            if matches!(name.kind(), "name" | "relative_scope") {
                match text(name, source).to_ascii_lowercase().as_str() {
                    "self" | "static" => return own.map(Callee::Own),
                    "parent" => return own.map(Callee::Base),
                    _ => {}
                }
            }
            names.resolve(name, source).map(Callee::Path)
        };
        match node.kind() {
            "class_declaration" => {
                let name = node.child_by_field_name("name");
                let mut path = names.namespace.clone();
                path.extend(name.map(|name| text(name, source).to_ascii_lowercase()));
                open.push((depth, Some(classes.len())));
                classes.push(LocalClass::read(node, path, source, &names));
            }
            "trait_declaration" | "enum_declaration" => open.push((depth, None)),
            "anonymous_class" => {
                let path = vec![format!("class@{}", classes.len())];
                let class = LocalClass::read(node, path, source, &names);
                // `new class(1) extends Rates {}` の引数は、自分のコンストラクターが無ければ基底に渡る。
                if !class.has_constructor && class.base.is_some() {
                    requests.push(Request {
                        callee: Callee::Base(classes.len()),
                        call: node,
                        reach: Scope::Derived,
                        at: node,
                    });
                }
                open.push((depth, Some(classes.len())));
                classes.push(class);
            }
            "object_creation_expression" => {
                if let Some(name) = children(node).first()
                    && let Some(callee) = callee(*name)
                {
                    requests.push(Request {
                        callee,
                        call: node,
                        reach: Scope::Outside,
                        at: *name,
                    });
                }
            }
            // `parent::__construct(1)`。
            "scoped_call_expression" if is_constructor(node, source) => {
                let scope = node.child_by_field_name("scope");
                requests.extend(scope.and_then(callee).map(|callee| Request {
                    callee,
                    call: node,
                    reach: Scope::Derived,
                    at: node,
                }));
            }
            "namespace_use_declaration" => return ControlFlow::Continue(Walk::Skip),
            _ => {}
        }
        ControlFlow::<(), _>::Continue(Walk::Descend)
    });
    let mut found = Vec::new();
    for request in requests {
        let path = match request.callee {
            Callee::Path(path) => Some(path),
            Callee::Own(class) => Some(classes[class].path.clone()),
            Callee::Base(class) => classes[class].base.clone(),
        };
        let targets = path.map_or_else(Vec::new, |path| targets(index, file, &classes, path));
        found.extend(targets.into_iter().map(|change| {
            let arguments = arguments(request.call, source);
            Call::new(change, arguments, request.reach, request.at).up_to(request.call)
        }));
    }
    found
}

/// 完全修飾名 `path` のクラスを作るときに使う、変更したクラス。
fn targets(
    index: &Index,
    file: &CallerFile<'_>,
    classes: &[LocalClass],
    mut path: Vec<String>,
) -> Vec<usize> {
    let mut seen = HashSet::new();
    while seen.len() < MAX_INHERITANCE && seen.insert(path.clone()) {
        let Some(name) = path.last() else {
            break;
        };
        let found: Vec<_> = index
            .named(file, name)
            .filter(|(_, change)| change.product.path == path)
            .map(|(change, _)| change)
            .collect();
        if !found.is_empty() {
            return found;
        }
        // このファイルの、自分では書いていない派生クラス。
        let class = classes.iter().find(|class| class.path == path);
        match class.filter(|class| !class.has_constructor) {
            Some(LocalClass {
                base: Some(base), ..
            }) => path.clone_from(base),
            _ => break,
        }
    }
    Vec::new()
}

pub(super) fn arguments(call: Node<'_>, source: &[u8]) -> Arguments {
    let mut found = Arguments::default();
    let list = children(call)
        .into_iter()
        .find(|child| child.kind() == "arguments");
    for argument in list.into_iter().flat_map(children) {
        let is_unpacked = children(argument)
            .iter()
            .any(|child| child.kind() == "variadic_unpacking");
        if is_unpacked {
            // 文字列のキーは、名前付きの引数になる。
            found.more_positional = true;
            found.more_named = true;
        } else {
            let name = argument.child_by_field_name("name");
            found.push(name.map(|name| text(name, source)));
        }
    }
    found
}
