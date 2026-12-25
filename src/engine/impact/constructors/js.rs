//! JavaScript と TypeScript の `constructor`、`new` と `super` の呼び出し。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::ControlFlow;

use lru::LruCache;
use tree_sitter::Node;

use super::contract::{Arguments, Contract, Kind, Parameter, Rules};
use super::{
    Call, CallerFile, Change, Class, Constructor, Index, MAX_INHERITANCE, Otherwise, Scope,
    children, compact, has_token, name_of, name_parts, text,
};
use crate::engine::impact::import_facts::{
    RefFileFacts, path_basename, ref_file_directly_imports_source, specifier_basename,
};
use crate::engine::impact::lang_compat_group;
use crate::engine::impact::ts_barrels::{Exported, TsBarrelIndex};
use crate::engine::impact::ts_const_aliases::module_imports;
use crate::engine::js_string::quoted_contents;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

const JAVASCRIPT: Rules = Rules {
    drops_extra: true,
    fills_missing: true,
    ..Rules::STRICT
};

/// `module.exports = Rates` と `export = Rates` で、モジュールの代わりになる名前。
const WHOLE_MODULE: &str = "=";

pub(super) fn javascript_classes(root: Node<'_>, source: &[u8]) -> Vec<Class> {
    classes(root, source, JAVASCRIPT)
}

pub(super) fn typescript_classes(root: Node<'_>, source: &[u8]) -> Vec<Class> {
    classes(root, source, Rules::STRICT)
}

/// 関数の外で宣言した、名前のあるクラス。
fn classes(root: Node<'_>, source: &[u8], rules: Rules) -> Vec<Class> {
    let mut found = Vec::new();
    // 開いている `namespace` の、深さと名前。
    let mut open: Vec<(usize, Vec<String>)> = Vec::new();
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _ = walk_preorder(root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        while open.last().is_some_and(|(start, _)| *start >= depth) {
            open.pop();
        }
        let parent = ancestors.last().copied();
        ancestors.push(node);
        let outer = open.last().map_or(&[][..], |(_, path)| path);
        match node.kind() {
            "internal_module" | "module" => {
                let name = node.child_by_field_name("name");
                let parts = name.and_then(|name| name_parts(text(name, source)));
                open.push((depth, [outer, &parts.unwrap_or_default()].concat()));
            }
            "class" | "class_declaration" | "abstract_class_declaration" => {
                if let Some(name) = class_name(node, parent, source) {
                    let mut class = Class::new([outer, &[name]].concat(), outer.len(), node);
                    class.constructors = constructors(node, source, rules);
                    class.otherwise = match base_of(node, source) {
                        None => Otherwise::Provided(Contract::empty(rules)),
                        Some(base) => Otherwise::Inherited(vec![base]),
                    };
                    found.push(class);
                }
                return ControlFlow::Continue(Walk::Skip);
            }
            kind if is_function(kind) => return ControlFlow::Continue(Walk::Skip),
            _ => {}
        }
        ControlFlow::<(), _>::Continue(Walk::Descend)
    });
    let exports = exports(root, source);
    for class in found.iter_mut().filter(|class| !class.is_nested()) {
        class.exports = exports.get(&class.name).cloned().unwrap_or_default();
    }
    found
}

fn is_function(kind: &str) -> bool {
    matches!(
        kind,
        "function_declaration"
            | "function_expression"
            | "generator_function"
            | "generator_function_declaration"
            | "arrow_function"
            | "method_definition"
    )
}

fn is_class(kind: &str) -> bool {
    matches!(
        kind,
        "class" | "class_declaration" | "abstract_class_declaration"
    )
}

/// クラスを呼ぶときの名前。`const Rates = class { ... }` は、代入先の名前で呼ぶ。
fn class_name(class: Node<'_>, parent: Option<Node<'_>>, source: &[u8]) -> Option<String> {
    let assigned = parent.and_then(|parent| match parent.kind() {
        "variable_declarator" => parent.child_by_field_name("name"),
        "assignment_expression" => parent.child_by_field_name("left"),
        _ => None,
    });
    let assigned = assigned.filter(|_| class.kind() == "class");
    let assigned = assigned.and_then(|target| match target.kind() {
        "identifier" => Some(target),
        "member_expression" => target.child_by_field_name("property"),
        _ => None,
    });
    let name = assigned.or_else(|| class.child_by_field_name("name"))?;
    Some(text(name, source).to_owned())
}

/// `extends` に書いた基底。名前で書いていなければ `Some(None)`。
fn base_of(class: Node<'_>, source: &[u8]) -> Option<Option<Vec<String>>> {
    let heritage = children(class)
        .into_iter()
        .find(|child| child.kind() == "class_heritage")?;
    let base = match children(heritage).first()? {
        clause if clause.kind() == "extends_clause" => clause.child_by_field_name("value")?,
        clause if clause.kind() == "implements_clause" => return None,
        base => *base,
    };
    Some(dotted(base, source))
}

/// `Rates` か `ns.Rates` の各部分。
fn dotted(node: Node<'_>, source: &[u8]) -> Option<Vec<String>> {
    let mut current = node;
    while current.kind() == "parenthesized_expression" {
        current = *children(current).first()?;
    }
    matches!(current.kind(), "identifier" | "member_expression")
        .then(|| name_of(current, source))?
}

fn constructors(class: Node<'_>, source: &[u8], rules: Rules) -> Vec<Constructor> {
    let members = class
        .child_by_field_name("body")
        .map_or_else(Vec::new, children);
    let read = |kind: &str| -> Vec<Constructor> {
        members
            .iter()
            .filter(|member| member.kind() == kind && is_constructor(**member, source))
            .filter_map(|member| {
                let parameters = member.child_by_field_name("parameters")?;
                let contract = contract(parameters, source, rules);
                let mut constructor = Constructor::new(*member, parameters, source)
                    .with_contract(parameters, contract);
                constructor.scope = access(*member, source);
                Some(constructor)
            })
            .collect()
    };
    // オーバーロードを書いたら、実装の引数の並びは呼び出す側に見えない。
    let overloads = read("method_signature");
    if overloads.is_empty() {
        read("method_definition")
    } else {
        overloads
    }
}

fn is_constructor(member: Node<'_>, source: &[u8]) -> bool {
    let name = member.child_by_field_name("name");
    let name = name.map(|name| text(name, source).trim_matches(['"', '\'']));
    name == Some("constructor") && !has_token(member, "static")
}

fn access(member: Node<'_>, source: &[u8]) -> Scope {
    let modifier = children(member)
        .into_iter()
        .find(|child| child.kind() == "accessibility_modifier");
    match modifier.map(|modifier| text(modifier, source)) {
        Some("private") => Scope::Inside,
        Some("protected") => Scope::Derived,
        _ => Scope::Outside,
    }
}

fn contract(parameters: Node<'_>, source: &[u8], rules: Rules) -> Option<Contract> {
    let parameters = children(parameters)
        .into_iter()
        .map(|parameter| {
            let field = |name| parameter.child_by_field_name(name);
            let (pattern, is_optional) = match parameter.kind() {
                "assignment_pattern" => (field("left")?, true),
                "required_parameter" => (field("pattern")?, field("value").is_some()),
                "optional_parameter" => (field("pattern")?, true),
                _ => (parameter, false),
            };
            // 分割代入には名前が無いので、綴りで見分ける。
            let (kind, name) = match pattern.kind() {
                "identifier" | "object_pattern" | "array_pattern" => {
                    (Kind::Positional, Some(compact(pattern, source)))
                }
                "rest_pattern" => (Kind::Rest, None),
                _ => return None,
            };
            let ty = field("type").map_or_else(String::new, |ty| compact(ty, source));
            let is_typed = matches!(
                parameter.kind(),
                "required_parameter" | "optional_parameter"
            );
            Some(
                Parameter::new(kind, name.as_deref())
                    .optional(is_optional)
                    .typed(is_typed.then_some(ty)),
            )
        })
        .collect::<Option<_>>()?;
    Some(Contract { rules, parameters })
}

/// クラスの名前ごとの、モジュールの外から取り込むときの名前。
fn exports(root: Node<'_>, source: &[u8]) -> BTreeMap<String, BTreeSet<String>> {
    let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut add = |local: &str, exported: &str| {
        let names = found.entry(local.to_owned()).or_default();
        names.insert(exported.to_owned());
    };
    for statement in children(root) {
        let field = |name| statement.child_by_field_name(name);
        match statement.kind() {
            "export_statement" => {
                let is_default = has_token(statement, "default");
                let mut names = Vec::new();
                match (field("declaration"), field("value")) {
                    (Some(declaration), _) if is_class(declaration.kind()) => {
                        names.extend(declaration.child_by_field_name("name"));
                    }
                    (Some(declaration), _) => names.extend(
                        children(declaration)
                            .iter()
                            .filter_map(|child| child.child_by_field_name("name")),
                    ),
                    (None, Some(value)) => {
                        names.extend(value.child_by_field_name("name").or(Some(value)));
                    }
                    (None, None) => {}
                }
                for name in names {
                    let name = text(name, source);
                    add(name, if is_default { "default" } else { name });
                }
                if has_token(statement, "=") {
                    for value in children(statement) {
                        add(text(value, source), WHOLE_MODULE);
                    }
                }
                let clause = children(statement)
                    .into_iter()
                    .find(|child| child.kind() == "export_clause")
                    .filter(|_| field("source").is_none());
                for specifier in clause.into_iter().flat_map(children) {
                    if let Some(name) = specifier.child_by_field_name("name") {
                        let alias = specifier.child_by_field_name("alias").unwrap_or(name);
                        add(text(name, source), text(alias, source));
                    }
                }
            }
            "expression_statement" => {
                let assignment = children(statement)
                    .into_iter()
                    .find(|child| child.kind() == "assignment_expression");
                let part = |name| assignment.and_then(|a| a.child_by_field_name(name));
                let (Some(left), Some(right)) = (part("left"), part("right")) else {
                    continue;
                };
                let target = text(left, source);
                if target == "module.exports" {
                    if right.kind() != "object" {
                        add(text(right, source), WHOLE_MODULE);
                        continue;
                    }
                    for member in children(right) {
                        let key = member.child_by_field_name("key").unwrap_or(member);
                        let value = member.child_by_field_name("value").unwrap_or(member);
                        add(text(value, source), text(key, source));
                    }
                } else if let Some(name) = target
                    .strip_prefix("module.exports.")
                    .or_else(|| target.strip_prefix("exports."))
                {
                    // `exports.Rates = class { ... }` のクラスは、代入先の名前で持つ。
                    let is_class = right.kind() == "class";
                    add(if is_class { name } else { text(right, source) }, name);
                }
            }
            _ => {}
        }
    }
    found
}

/// モジュールから取り込むもの。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Export {
    Name(String),
    Default,
    /// モジュール全体 (`import * as rates` と `require("./rates")`)。
    Module,
}

/// 呼び出す側のファイルの名前の取り込み元。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Link {
    specifier: String,
    export: Export,
}

/// 名前が指すもの。
enum Origin {
    /// import したもの。名前は、書いた式の最後の部分。
    Import(Link, String),
    /// import した名前の後に、名前空間のメンバーを続けて書いたもの。
    Member(Link, Vec<String>),
    /// 変更したファイル自身のクラス。
    Own(Vec<String>),
    /// 束縛する文が見えない名前。値はクラスの名前とみなす部分。
    Unknown(String),
}

/// 呼び出す側の import が、変更したクラスを取り込むかを調べる。
pub(in crate::engine::impact) struct Modules<'a> {
    pub(in crate::engine::impact) dir: &'a str,
    pub(in crate::engine::impact) barrels: &'a TsBarrelIndex,
    pub(in crate::engine::impact) facts: &'a mut LruCache<String, Option<RefFileFacts>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Evidence {
    Proven,
    /// 変更したファイルを取り込んでいると確かめられない。
    Unproven,
    /// 別のクラスを取り込んでいる。
    Another,
}

impl Modules<'_> {
    /// import したものから `members` をたどって着く、宣言のファイルと名前。
    fn declaration(
        &self,
        caller: &str,
        link: &Link,
        members: &[String],
    ) -> Option<(String, String)> {
        let name = match &link.export {
            Export::Name(name) => Some(name.as_str()),
            Export::Default => Some("default"),
            Export::Module => None,
        };
        let mut found = self.barrels.imported(caller, &link.specifier, name)?;
        for member in members {
            let Exported::Module(file) = found else {
                return None;
            };
            found = self.barrels.exported(&file, member)?;
        }
        match found {
            Exported::Declaration { file, name } => Some((file, name)),
            Exported::Module(_) => None,
        }
    }

    fn evidence(&self, caller: &str, link: &Link, change: &Change) -> Evidence {
        let (class, exports) = (change.name(), &change.product.exports);
        let exported = match &link.export {
            Export::Name(name) => name.as_str(),
            Export::Default => "default",
            Export::Module => WHOLE_MODULE,
        };
        // 公開の仕方を読み取れないファイルでは、既定の公開とモジュール全体もこのクラスとみなす。
        let is_exported = exports.contains(exported)
            || exported == class
            || exports.is_empty() && !matches!(link.export, Export::Name(_));
        if let Some(file) = self.barrels.imported_file(caller, &link.specifier) {
            if file == change.file {
                return if is_exported {
                    Evidence::Proven
                } else {
                    Evidence::Another
                };
            }
            let names = exports.iter().map(String::as_str).chain([class]);
            let origins: Vec<_> = names
                .map(|name| {
                    let changed = (change.file.as_str(), name);
                    self.barrels.exports_declaration(&file, exported, changed)
                })
                .collect();
            if origins.contains(&Some(true)) {
                return Evidence::Proven;
            }
            if !origins.contains(&None) {
                return Evidence::Another;
            }
        }
        // 解決できなければ、クラスの参照と同じく、モジュールの最後の名前で比べる。
        let is_direct = specifier_basename(&link.specifier) == path_basename(&change.file);
        if is_direct && is_exported {
            Evidence::Proven
        } else {
            Evidence::Unproven
        }
    }

    /// 束縛の見えない名前は、変更したファイルを取り込むファイルでだけ、そのクラスとみなす。
    fn imports_file(&mut self, caller: &str, change: &Change) -> Evidence {
        if ref_file_directly_imports_source(self.dir, caller, &change.file, self.facts) {
            Evidence::Proven
        } else {
            Evidence::Unproven
        }
    }
}

struct LocalClass {
    path: Vec<String>,
    base: Option<Vec<String>>,
    has_constructor: bool,
}

/// 生成の呼び出しに書いた型。
enum Callee {
    Path(Vec<String>),
    /// `super(...)`。値は囲むクラスの番号。
    Base(usize),
}

#[derive(Default)]
struct Scan<'t> {
    links: HashMap<String, Vec<Link>>,
    classes: Vec<LocalClass>,
    /// import とクラスのほかで束縛した名前。値は、束縛した値が見えているか。
    bound: HashMap<String, bool>,
    calls: Vec<(Node<'t>, Callee, Node<'t>)>,
}

impl<'t> Scan<'t> {
    fn read(index: &Index, file: &CallerFile<'t>) -> Self {
        let source = file.source;
        let mut scan = Self::default();
        module_imports(file.root, source, |module, local, exported, _, _| {
            let export = match exported.as_deref() {
                None => Export::Module,
                Some("default") => Export::Default,
                Some(name) => Export::Name(name.to_owned()),
            };
            scan.link(&local, module, export);
        });
        let mut open: Vec<(usize, usize)> = Vec::new();
        let mut namespaces: Vec<(usize, Vec<String>)> = Vec::new();
        let mut ancestors: Vec<Node<'_>> = Vec::new();
        let _ = walk_preorder(file.root, Children::Named, |node, depth| {
            ancestors.truncate(depth);
            while open.last().is_some_and(|&(start, _)| start >= depth) {
                open.pop();
            }
            while namespaces.last().is_some_and(|(start, _)| *start >= depth) {
                namespaces.pop();
            }
            let parent = ancestors.last().copied();
            ancestors.push(node);
            let field = |name| node.child_by_field_name(name);
            match node.kind() {
                "import_statement" => {
                    // `import Rates = require("./rates")`。
                    for clause in children(node) {
                        let module = clause.child_by_field_name("source");
                        if let (Some(module), Some(name)) = (module, children(clause).first())
                            && clause.kind() == "import_require_clause"
                            && let Some(module) = quoted_contents(text(module, source))
                        {
                            scan.link(text(*name, source), module, Export::Module);
                        }
                    }
                    return ControlFlow::Continue(Walk::Skip);
                }
                "internal_module" | "module" => {
                    let outer = namespaces.last().map_or(&[][..], |(_, path)| path);
                    let name = field("name").and_then(|name| name_parts(text(name, source)));
                    namespaces.push((depth, [outer, &name.unwrap_or_default()].concat()));
                }
                kind if is_class(kind) => {
                    let outer = namespaces.last().map_or(&[][..], |(_, path)| path);
                    let name = class_name(node, parent, source).unwrap_or_default();
                    open.push((depth, scan.classes.len()));
                    scan.classes.push(LocalClass {
                        path: [outer, &[name]].concat(),
                        base: base_of(node, source).flatten(),
                        has_constructor: field("body").is_some_and(|body| {
                            children(body).iter().any(|m| is_constructor(*m, source))
                        }),
                    });
                }
                "variable_declarator" => scan.declare(index, node, source),
                "function_declaration" | "generator_function_declaration" => {
                    scan.bind(index, field("name"), source, true);
                }
                "required_parameter" | "optional_parameter" => {
                    scan.bind(index, field("pattern"), source, true);
                }
                "identifier" if parent.is_some_and(|p| p.kind() == "formal_parameters") => {
                    scan.bind(index, Some(node), source, true);
                }
                "new_expression" => {
                    if let Some(callee) = field("constructor")
                        && let Some(parts) = dotted(callee, source)
                    {
                        let name = callee.child_by_field_name("property").unwrap_or(callee);
                        scan.calls.push((node, Callee::Path(parts), name));
                    }
                }
                "call_expression" => {
                    let is_super = field("function").is_some_and(|f| f.kind() == "super");
                    if let Some(&(_, class)) = open.last().filter(|_| is_super) {
                        scan.calls.push((node, Callee::Base(class), node));
                    }
                }
                _ => {}
            }
            ControlFlow::<(), _>::Continue(Walk::Descend)
        });
        scan
    }

    fn link(&mut self, local: &str, specifier: &str, export: Export) {
        self.links.entry(local.to_owned()).or_default().push(Link {
            specifier: specifier.to_owned(),
            export,
        });
    }

    fn bind(&mut self, index: &Index, name: Option<Node<'_>>, source: &[u8], is_visible: bool) {
        let name = name.filter(|name| name.kind() == "identifier");
        if let Some(name) = name.map(|name| text(name, source))
            && index.names.contains_key(name)
        {
            *self.bound.entry(name.to_owned()).or_insert(true) &= is_visible;
        }
    }

    /// `const { Rates } = require("./rates")` のような取り込みか、ほかの値の束縛を読む。
    fn declare(&mut self, index: &Index, declarator: Node<'_>, source: &[u8]) {
        let part = |name| declarator.child_by_field_name(name);
        let (Some(target), Some(value)) = (part("name"), part("value")) else {
            return self.bind(index, part("name"), source, true);
        };
        if value.kind() == "class" {
            return;
        }
        let Some((specifier, member)) = required_module(value, source) else {
            let is_opaque = matches!(
                value.kind(),
                "identifier" | "member_expression" | "call_expression" | "await_expression"
            );
            self.bind(index, Some(target), source, !is_opaque);
            return;
        };
        if target.kind() == "identifier" {
            let export = member.map_or(Export::Module, Export::Name);
            self.link(text(target, source), &specifier, export);
            return;
        }
        if target.kind() != "object_pattern" || member.is_some() {
            return;
        }
        for entry in children(target) {
            let (key, local) = match entry.kind() {
                "pair_pattern" => (
                    entry.child_by_field_name("key"),
                    entry.child_by_field_name("value"),
                ),
                _ => (Some(entry), Some(entry)),
            };
            if let (Some(key), Some(local)) = (key, local) {
                let export = Export::Name(text(key, source).to_owned());
                self.link(text(local, source), &specifier, export);
            }
        }
    }

    /// `parts` の指すもの。このファイルの、自分では書いていない派生クラスなら、基底をたどる。
    fn origins(&self, file: &CallerFile<'_>, index: &Index, parts: &[String]) -> Vec<Origin> {
        let mut parts = parts.to_vec();
        let mut seen = HashSet::new();
        while seen.len() < MAX_INHERITANCE && seen.insert(parts.clone()) {
            let last = parts[parts.len() - 1].clone();
            if let Some(links) = self.links.get(&parts[0]) {
                let found = links.iter().map(|link| {
                    let member = match (parts.len(), &link.export) {
                        (1, _) => return Origin::Import(link.clone(), last.clone()),
                        // `import rates from "./rates"` は、CommonJS のモジュール全体のことがある。
                        (2, Export::Module | Export::Default) => Export::Name(last.clone()),
                        _ => return Origin::Member(link.clone(), parts[1..].to_vec()),
                    };
                    let specifier = link.specifier.clone();
                    let link = Link {
                        specifier,
                        export: member,
                    };
                    Origin::Import(link, last.clone())
                });
                return found.collect();
            }
            let mut classes = self.classes.iter().rev();
            if let Some(class) = classes.find(|class| class.path.ends_with(&parts)) {
                let is_changed = |(_, change): &(usize, &Change)| {
                    change.file == file.path && change.product.path == class.path
                };
                if index.named(file, &last).any(|found| is_changed(&found)) {
                    return vec![Origin::Own(class.path.clone())];
                }
                match &class.base {
                    Some(base) if !class.has_constructor => parts.clone_from(base),
                    _ => return Vec::new(),
                }
                continue;
            }
            if self.bound.get(&parts[0]) == Some(&true) {
                return Vec::new();
            }
            return vec![Origin::Unknown(last)];
        }
        Vec::new()
    }
}

/// `require("./rates")`・`await import("./rates")` と、その直後の属性。
fn required_module(value: Node<'_>, source: &[u8]) -> Option<(String, Option<String>)> {
    let mut current = value;
    let mut member = None;
    loop {
        current = match current.kind() {
            "parenthesized_expression" | "await_expression" => *children(current).first()?,
            "member_expression" if member.is_none() => {
                member = Some(text(current.child_by_field_name("property")?, source).to_owned());
                current.child_by_field_name("object")?
            }
            "call_expression" => break,
            _ => return None,
        };
    }
    let function = current.child_by_field_name("function")?;
    let arguments = children(current.child_by_field_name("arguments")?);
    let [module] = arguments.as_slice() else {
        return None;
    };
    (matches!(text(function, source), "require" | "import") && module.kind() == "string")
        .then_some(())?;
    Some((quoted_contents(text(*module, source))?.to_owned(), member))
}

pub(super) fn calls(index: &Index, file: &CallerFile<'_>, modules: &mut Modules<'_>) -> Vec<Call> {
    let mut scan = Scan::read(index, file);
    let calls = std::mem::take(&mut scan.calls);
    // 取り込み元を探すとファイルを調べるので、同じ名前は 1 回だけ解決する。
    let mut known: HashMap<Vec<String>, BTreeMap<usize, Evidence>> = HashMap::new();
    let mut found = Vec::new();
    for (node, callee, at) in calls {
        let (parts, scope) = match callee {
            Callee::Path(parts) => (parts, Scope::Outside),
            Callee::Base(class) => match scan.classes[class].base.clone() {
                Some(base) => (base, Scope::Derived),
                None => continue,
            },
        };
        let targets = known.entry(parts).or_insert_with_key(|parts| {
            let mut targets = BTreeMap::new();
            for origin in scan.origins(file, index, parts) {
                for (change, evidence) in matches_of(index, file, modules, &origin) {
                    let best = targets.entry(change).or_insert(evidence);
                    if evidence == Evidence::Proven {
                        *best = evidence;
                    }
                }
            }
            targets
        });
        for (&change, &evidence) in targets.iter() {
            if evidence != Evidence::Another {
                let mut call = Call::new(change, arguments(node), scope, at);
                call.is_unproven = evidence == Evidence::Unproven;
                found.push(call);
            }
        }
    }
    found
}

/// `origin` が指しうる、変更したクラス。
fn matches_of(
    index: &Index,
    file: &CallerFile<'_>,
    modules: &mut Modules<'_>,
    origin: &Origin,
) -> Vec<(usize, Evidence)> {
    match origin {
        Origin::Own(path) => index
            .named(file, &path[path.len() - 1])
            .filter(|(_, change)| change.file == file.path && change.product.path == *path)
            .map(|(change, _)| (change, Evidence::Proven))
            .collect(),
        Origin::Unknown(name) => index
            .named(file, name)
            .map(|(change, found)| (change, modules.imports_file(file.path, found)))
            .collect(),
        Origin::Member(link, members) => {
            let found = modules.declaration(file.path, link, members);
            found.map_or_else(
                || {
                    let name = members.last().cloned().unwrap_or_default();
                    matches_of(index, file, modules, &Origin::Unknown(name))
                },
                |found| declared(index, file, &found),
            )
        }
        Origin::Import(link, written) => {
            if let Some(found) = modules.declaration(file.path, link, &[]) {
                return declared(index, file, &found);
            }
            let group = lang_compat_group(file.lang);
            let changes = index.changes.iter().enumerate();
            changes
                .filter(|(_, change)| lang_compat_group(change.lang) == group)
                .filter(|(_, change)| match &link.export {
                    _ if change.product.is_nested => false,
                    Export::Name(name) => {
                        change.name() == name || change.product.exports.contains(name)
                    }
                    Export::Default | Export::Module => true,
                })
                .map(|(number, change)| (number, modules.evidence(file.path, link, change)))
                // クラスと違う名前で取り込んだものは、取り込むと分かったときだけ数える。
                .filter(|(number, evidence)| {
                    matches!(link.export, Export::Name(_))
                        || *evidence == Evidence::Proven
                        || index.change(*number).name() == written
                })
                .collect()
        }
    }
}

/// ファイルと名前で決まった宣言のうち、変更したクラス。
fn declared(
    index: &Index,
    file: &CallerFile<'_>,
    (path, name): &(String, String),
) -> Vec<(usize, Evidence)> {
    index
        .named(file, name)
        .filter(|(_, change)| change.file == *path && !change.product.is_nested)
        .map(|(change, _)| (change, Evidence::Proven))
        .collect()
}

fn arguments(call: Node<'_>) -> Arguments {
    let mut found = Arguments::default();
    let arguments = call.child_by_field_name("arguments");
    for argument in arguments.into_iter().flat_map(children) {
        if argument.kind() == "spread_element" {
            found.more_positional = true;
        } else {
            found.push(None);
        }
    }
    found
}
