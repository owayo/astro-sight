//! Ruby の `initialize` と、`Rates.new`・`super` の呼び出し。

use std::collections::{BTreeSet, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::contract::{Argument, Arguments, Contract, Kind, Order, Parameter, Rules};
use super::{
    Call, CallerFile, Class, Constructor, Index, MAX_INHERITANCE, Meaning, Otherwise, Scope,
    children, compact, lookup, name_parts, text,
};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

const RULES: Rules = Rules {
    order: Order::RequiredFirst,
    ..Rules::STRICT
};

/// 定数の経路 (`Demo::Rates`)。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Constant {
    parts: Vec<String>,
    /// `::Rates` のように、最も外側から書いたか。
    is_absolute: bool,
}

impl Constant {
    fn read(node: Node<'_>, source: &[u8]) -> Option<Self> {
        let spelling = text(node, source);
        matches!(node.kind(), "constant" | "scope_resolution").then_some(())?;
        Some(Self {
            parts: name_parts(spelling)?,
            is_absolute: spelling.starts_with("::"),
        })
    }

    fn within(&self, outer: &[String]) -> Vec<String> {
        let outer = if self.is_absolute { &[] } else { outer };
        [outer, &self.parts].concat()
    }
}

pub(super) fn classes(root: Node<'_>, source: &[u8]) -> Vec<Class> {
    let mut found: Vec<Class> = Vec::new();
    // `new` を自分で定義し、`initialize` にそのまま渡さないことのあるクラス。
    let mut redefined = HashSet::new();
    let mut open: Vec<(usize, Vec<String>, Option<usize>)> = Vec::new();
    let _ = walk_preorder(root, Children::Named, |node, depth| {
        while open.last().is_some_and(|(start, ..)| *start >= depth) {
            open.pop();
        }
        let outer = open.last().map_or(&[][..], |(_, path, _)| path);
        let class = open.last().and_then(|(.., class)| *class);
        let name = node.child_by_field_name("name");
        match node.kind() {
            "class" | "module" => {
                let name = name.and_then(|name| Constant::read(name, source));
                let path = name.map_or_else(|| outer.to_vec(), |name| name.within(outer));
                let is_class = node.kind() == "class";
                if is_class {
                    let mut class = Class::new(path.clone(), 0, node);
                    class.otherwise = match superclass(node, source) {
                        None => Otherwise::Provided(Contract::empty(RULES)),
                        Some(base) => {
                            Otherwise::Inherited(vec![base.map(|constant| constant.parts)])
                        }
                    };
                    found.push(class);
                }
                open.push((depth, path, is_class.then(|| found.len() - 1)));
            }
            // `class << self` の中のメソッドは、クラス自身のメソッド。
            "singleton_class" => {
                let outer = outer.to_vec();
                redefined.extend(class.filter(|_| defines_new(node, source)));
                open.push((depth, outer, None));
            }
            "method" => {
                if let Some(class) = class
                    && name.is_some_and(|name| text(name, source) == "initialize")
                {
                    found[class].constructors.push(constructor(node, source));
                }
                return ControlFlow::Continue(Walk::Skip);
            }
            "singleton_method" => {
                let is_new = name.is_some_and(|name| text(name, source) == "new");
                redefined.extend(class.filter(|_| is_new));
                return ControlFlow::Continue(Walk::Skip);
            }
            "lambda" => return ControlFlow::Continue(Walk::Skip),
            _ => {}
        }
        ControlFlow::<(), _>::Continue(Walk::Descend)
    });
    for index in redefined {
        found[index].constructors.clear();
        found[index].otherwise = Otherwise::Unknown;
    }
    found
}

/// 継承するクラス。`Struct.new(:amount)` のように、定数で書いていなければ `Some(None)`。
fn superclass(class: Node<'_>, source: &[u8]) -> Option<Option<Constant>> {
    let clause = class.child_by_field_name("superclass")?;
    let base = children(clause).first().copied()?;
    Some(Constant::read(base, source))
}

fn defines_new(singleton: Node<'_>, source: &[u8]) -> bool {
    let body = singleton.child_by_field_name("body");
    body.into_iter().flat_map(children).any(|member| {
        let name = member.child_by_field_name("name");
        member.kind() == "method" && name.is_some_and(|name| text(name, source) == "new")
    })
}

pub(super) fn constructor(method: Node<'_>, source: &[u8]) -> Constructor {
    let Some(parameters) = method.child_by_field_name("parameters") else {
        let mut constructor = Constructor::new(method, method, source)
            .with_contract(method, Some(Contract::empty(RULES)));
        constructor.spelling.clear();
        constructor.rows = method.start_position().row..=method.start_position().row;
        return constructor;
    };
    let mut found = Vec::new();
    for parameter in children(parameters) {
        let name = parameter.child_by_field_name("name");
        let name = name.map(|name| text(name, source));
        match parameter.kind() {
            "identifier" => {
                found.push(Parameter::new(
                    Kind::Positional,
                    Some(text(parameter, source)),
                ));
            }
            // 名前が無いので、綴りで見分ける。
            "destructured_parameter" => {
                let pattern = compact(parameter, source);
                found.push(Parameter::new(Kind::Positional, Some(&pattern)));
            }
            "optional_parameter" => {
                found.push(Parameter::new(Kind::Positional, name).optional(true));
            }
            "keyword_parameter" => {
                let has_default = parameter.child_by_field_name("value").is_some();
                found.push(Parameter::new(Kind::Named, name).optional(has_default));
            }
            "splat_parameter" => found.push(Parameter::new(Kind::Rest, name)),
            "hash_splat_parameter" => found.push(Parameter::new(Kind::NamedRest, name)),
            "forward_parameter" => {
                found.push(Parameter::new(Kind::Rest, None));
                found.push(Parameter::new(Kind::NamedRest, None));
            }
            // ブロックは、渡さなくても受け取らなくても誤りにならない。
            _ => {}
        }
    }
    let contract = Contract {
        rules: RULES,
        parameters: found,
    };
    Constructor::new(method, parameters, source).with_contract(parameters, Some(contract))
}

struct LocalClass {
    path: Vec<String>,
    base: Option<Constant>,
    has_constructor: bool,
}

/// 開いている宣言。
struct Frame<'t> {
    depth: usize,
    /// 定数を探すときの、この宣言の経路。モジュールとクラスだけが持つ。
    path: Option<Vec<String>>,
    class: Option<usize>,
    /// クラス自身のメソッドの中か。
    is_singleton: bool,
    /// `initialize` の中なら、その宣言。
    initializer: Option<Node<'t>>,
}

enum Callee {
    Constant(Constant),
    /// 囲むクラス自身 (クラスのメソッドの中の `new`)。
    Own(usize),
    /// `super`。
    Base(usize),
}

/// 生成の呼び出しと、書いた場所の定数の探し方。
struct Request<'t> {
    callee: Callee,
    arguments: Arguments,
    /// 内側から順に、定数を探すモジュールとクラス。
    scopes: Vec<Vec<String>>,
    at: Node<'t>,
}

pub(super) fn calls(index: &Index, file: &CallerFile<'_>) -> Vec<Call> {
    let source = file.source;
    let mut classes: Vec<LocalClass> = Vec::new();
    let mut included: Vec<Constant> = Vec::new();
    let mut open: Vec<Frame<'_>> = Vec::new();
    let mut requests: Vec<Request<'_>> = Vec::new();
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _ = walk_preorder(file.root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        while open.last().is_some_and(|frame| frame.depth >= depth) {
            open.pop();
        }
        let class = open.last().and_then(|frame| frame.class);
        let is_singleton = open.last().is_some_and(|frame| frame.is_singleton);
        let initializer = open.last().and_then(|frame| frame.initializer);
        let name = node.child_by_field_name("name");
        let scopes = || -> Vec<Vec<String>> {
            open.iter()
                .rev()
                .filter_map(|frame| frame.path.clone())
                .collect()
        };
        match node.kind() {
            "class" | "module" => {
                let outer = open.iter().rev().find_map(|frame| frame.path.as_deref());
                let outer = outer.unwrap_or_default();
                let name = name.and_then(|name| Constant::read(name, source));
                let path = name.map_or_else(|| outer.to_vec(), |name| name.within(outer));
                let is_class = node.kind() == "class";
                if is_class {
                    classes.push(LocalClass {
                        path: path.clone(),
                        base: superclass(node, source).flatten(),
                        has_constructor: false,
                    });
                }
                open.push(Frame {
                    depth,
                    path: Some(path),
                    class: is_class.then(|| classes.len() - 1),
                    is_singleton: false,
                    initializer: None,
                });
            }
            "singleton_class" => open.push(Frame {
                depth,
                path: None,
                class,
                is_singleton: true,
                initializer: None,
            }),
            "method" | "singleton_method" => {
                let name = name.map_or("", |name| text(name, source));
                let is_initializer =
                    node.kind() == "method" && !is_singleton && name == "initialize";
                if let Some(class) = class.filter(|_| is_initializer) {
                    classes[class].has_constructor = true;
                }
                open.push(Frame {
                    depth,
                    path: None,
                    class,
                    is_singleton: is_singleton || node.kind() == "singleton_method",
                    initializer: is_initializer.then_some(node),
                });
            }
            "super" => {
                // 引数を書かない `super` は、受け取った引数をそのまま渡す。
                let is_written = ancestors.last().is_some_and(|parent| {
                    parent.kind() == "call"
                        && parent.child_by_field_name("method") == Some(node)
                        && parent.child_by_field_name("arguments").is_some()
                });
                if let (Some(class), Some(method), false) = (class, initializer, is_written) {
                    requests.push(Request {
                        callee: Callee::Base(class),
                        arguments: forwarded(method, source),
                        scopes: scopes(),
                        at: node,
                    });
                }
            }
            "call" => {
                let method = node.child_by_field_name("method");
                let receiver = node.child_by_field_name("receiver");
                let callee = match (method.map(|method| text(method, source)), receiver) {
                    (Some("new"), Some(receiver)) => match text(receiver, source) {
                        "self" if is_singleton => class.map(Callee::Own),
                        "self.class" => class.map(Callee::Own),
                        _ => Constant::read(receiver, source).map(Callee::Constant),
                    },
                    (Some("new"), None) if is_singleton => class.map(Callee::Own),
                    (Some("super"), None) if node.child_by_field_name("arguments").is_some() => {
                        class.filter(|_| initializer.is_some()).map(Callee::Base)
                    }
                    (Some("include" | "extend" | "prepend"), None) => {
                        let arguments = node.child_by_field_name("arguments");
                        let modules = arguments.into_iter().flat_map(children);
                        included.extend(modules.filter_map(|m| Constant::read(m, source)));
                        None
                    }
                    _ => None,
                };
                requests.extend(callee.map(|callee| Request {
                    callee,
                    arguments: arguments(node, source),
                    scopes: scopes(),
                    at: node,
                }));
            }
            _ => {}
        }
        ancestors.push(node);
        ControlFlow::<(), _>::Continue(Walk::Descend)
    });
    let resolver = Resolver {
        index,
        file,
        classes: &classes,
        included: &included,
    };
    let mut found = Vec::new();
    for request in requests {
        let (constant, reach) = match request.callee {
            Callee::Constant(constant) => (Some(constant), Scope::Outside),
            Callee::Own(class) => {
                let parts = classes[class].path.clone();
                let own = Constant {
                    parts,
                    is_absolute: true,
                };
                (Some(own), Scope::Inside)
            }
            Callee::Base(class) => (classes[class].base.clone(), Scope::Derived),
        };
        let Some(constant) = constant else {
            continue;
        };
        for change in resolver.targets(constant, &request.scopes) {
            let arguments = request.arguments.clone();
            found.push(Call::new(change, arguments, reach, request.at));
        }
    }
    found
}

struct Resolver<'a, 't> {
    index: &'a Index,
    file: &'a CallerFile<'t>,
    classes: &'a [LocalClass],
    included: &'a [Constant],
}

impl Resolver<'_, '_> {
    /// `scopes` の中に書いた `constant` を作るときに使う、変更したクラス。
    fn targets(&self, constant: Constant, scopes: &[Vec<String>]) -> BTreeSet<usize> {
        let mut found = BTreeSet::new();
        let mut seen = HashSet::new();
        let mut constant = constant;
        while seen.len() < MAX_INHERITANCE && seen.insert(constant.clone()) {
            let Some(last) = constant.parts.last() else {
                break;
            };
            let named = self.index.named(self.file, last);
            let matched =
                named.filter(|(_, change)| self.refers_to(&constant, scopes, &change.product.path));
            found.extend(matched.map(|(change, _)| change));
            if !found.is_empty() {
                break;
            }
            // このファイルの、自分では `initialize` を書いていない派生クラス。
            let mut classes = self.classes.iter();
            let class = classes.find(|class| class.path.ends_with(&constant.parts));
            match class.filter(|class| !class.has_constructor) {
                Some(LocalClass {
                    base: Some(base), ..
                }) => constant.clone_from(base),
                _ => break,
            }
        }
        found
    }

    fn refers_to(&self, constant: &Constant, scopes: &[Vec<String>], target: &[String]) -> bool {
        let is_other = |path: &[String]| {
            self.classes.iter().any(|class| class.path == path)
                || !self.index.namesakes(self.file.lang, path).is_empty()
        };
        let scopes = scopes.iter().filter(|_| !constant.is_absolute);
        let scopes = scopes.map(Vec::as_slice).chain([&[][..]]);
        match lookup(scopes, &constant.parts, target, is_other) {
            Some(meaning) => meaning == Meaning::Target,
            // 取り込んだモジュールの中の定数。
            None => self.included.iter().any(|module| {
                let path = [module.parts.as_slice(), &constant.parts].concat();
                !constant.is_absolute && target.ends_with(&path)
            }),
        }
    }
}

/// `initialize` の受け取った引数を、そのまま渡す呼び出し。
fn forwarded(method: Node<'_>, source: &[u8]) -> Arguments {
    let mut found = Arguments::default();
    let contract = constructor(method, source).contract;
    for parameter in contract.map_or_else(Vec::new, |contract| contract.parameters) {
        match parameter.kind {
            Kind::Positional | Kind::Either => found.push(None),
            Kind::Named => found.push(parameter.label.as_deref()),
            Kind::Rest => found.more_positional = true,
            Kind::NamedRest => found.more_named = true,
        }
    }
    found
}

pub(super) fn arguments(call: Node<'_>, source: &[u8]) -> Arguments {
    let mut found = Arguments::default();
    let list = call.child_by_field_name("arguments");
    for argument in list.into_iter().flat_map(children) {
        match argument.kind() {
            "splat_argument" => found.more_positional = true,
            "hash_splat_argument" => found.more_named = true,
            "forward_argument" => {
                found.more_positional = true;
                found.more_named = true;
            }
            "block_argument" => {}
            "pair" => {
                let key = argument.child_by_field_name("key");
                let key = key.map_or("", |key| text(key, source));
                let key = key.trim_matches([':', '"', '\'']);
                found.items.push(Argument::Named(key.to_owned()));
            }
            _ => found.push(None),
        }
    }
    found
}
