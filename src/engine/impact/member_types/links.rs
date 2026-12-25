//! 型の宣言の、継承・実装・取り込みと、型の別名。

use std::collections::HashMap;
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::type_key;
use super::variables::{child_of, children, spelling, type_name};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

/// 宣言の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    /// クラスや構造体。
    Class,
    /// interface・protocol・trait・module。
    Interface,
    /// 型の別名。
    Alias,
    /// 型とは限らないもの (関数・変数・型引数)。
    Unknown,
}

/// 型の宣言 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TypeLink {
    /// 型の名前。名前の無い型では空。
    pub(crate) name: String,
    pub(crate) form: Form,
    /// 継承・実装・取り込みの相手か、別名の先。修飾と型引数は除く。
    pub(crate) supers: Vec<String>,
    /// 相手のどれかの名前を読み取れないか。
    pub(crate) is_opaque: bool,
}

/// 取り込みで付けた名前 → 元の名前。元の名前が分からなければ `None`。
#[derive(Default)]
pub(super) struct Aliases(HashMap<String, Option<String>>);

impl Aliases {
    pub(super) fn read(root: Node<'_>, source: &[u8], lang: LangId) -> Self {
        let mut found = HashMap::new();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
            add_aliases(lang, node, source, &mut found);
            // 取り込みは、関数や型の外に書く。
            let is_body = matches!(
                node.kind(),
                "block" | "class_body" | "function_body" | "statement_block"
            );
            ControlFlow::Continue(if is_body { Walk::Skip } else { Walk::Descend })
        });
        Self(found)
    }

    /// `name` の元の名前。分からなければ `None`。
    pub(super) fn resolve(&self, name: &str) -> Option<String> {
        match self.0.get(name) {
            Some(real) => real.clone(),
            None => Some(name.to_owned()),
        }
    }

    pub(super) fn contains(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }
}

fn text<'s>(node: Node<'_>, source: &'s [u8]) -> &'s str {
    node.utf8_text(source).unwrap_or_default()
}

fn is_js(lang: LangId) -> bool {
    matches!(lang, LangId::Javascript | LangId::Typescript | LangId::Tsx)
}

fn add_aliases(
    lang: LangId,
    node: Node<'_>,
    source: &[u8],
    found: &mut HashMap<String, Option<String>>,
) {
    let field = |name| node.child_by_field_name(name);
    let own = |node: Node<'_>| text(node, source).to_owned();
    match (lang, node.kind()) {
        (_, "import_clause") if is_js(lang) => {
            // `import Log from './log'` の元の名前は、取り込み先を読まないと分からない。
            for child in children(node) {
                if child.kind() == "identifier" {
                    found.insert(own(child), None);
                }
            }
        }
        (_, "import_specifier") if is_js(lang) => {
            if let Some(name) = field("name") {
                let local = field("alias").unwrap_or(name);
                let real = own(name);
                found.insert(own(local), (real != "default").then_some(real));
            }
        }
        // `const { Log, Cache: Store } = require('./shop')`
        (_, "variable_declarator") if is_js(lang) => {
            let is_require = field("value").is_some_and(|value| {
                let function = value.child_by_field_name("function");
                function.is_some_and(|function| text(function, source) == "require")
            });
            let Some(target) = field("name").filter(|_| is_require) else {
                return;
            };
            match target.kind() {
                "identifier" => {
                    found.insert(own(target), None);
                }
                "object_pattern" => {
                    for part in children(target) {
                        let of = |name| part.child_by_field_name(name).map(own);
                        match part.kind() {
                            "shorthand_property_identifier_pattern" => {
                                found.insert(own(part), Some(own(part)));
                            }
                            "pair_pattern" => {
                                if let (Some(real), Some(local)) = (of("key"), of("value")) {
                                    found.insert(local, Some(real));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        (LangId::Kotlin, "import_header") => {
            let alias = child_of(node, &["import_alias"]).and_then(|alias| {
                let name = children(alias).first().copied()?;
                Some(spelling(lang, name, source).to_owned())
            });
            let path = child_of(node, &["identifier"]).map(children);
            let real = path.and_then(|path| path.last().copied());
            if let (Some(alias), Some(real)) = (alias, real) {
                found.insert(alias, Some(spelling(lang, real, source).to_owned()));
            }
        }
        (LangId::CSharp, "using_directive") => {
            if let Some(alias) = field("name") {
                let target = children(node).into_iter().find(|child| *child != alias);
                let real = target.and_then(|target| type_name(lang, target, source));
                found.insert(own(alias), real);
            }
        }
        (LangId::Php, "namespace_use_clause") => {
            if let Some(alias) = field("alias") {
                let real = children(node).first().and_then(|target| {
                    let real = type_name(lang, *target, source)?;
                    Some(type_key(lang, &real))
                });
                found.insert(type_key(lang, text(alias, source)), real);
            }
        }
        _ => {}
    }
}

/// ファイルの型の宣言と、型の名前に見える名前のほかの宣言。
///
/// 構文エラーのあるファイルでは、宣言を読み落としうるので `None`。
pub(crate) fn links(root: Node<'_>, source: &[u8], lang: LangId) -> Option<Vec<TypeLink>> {
    if root.has_error() {
        return None;
    }
    let reader = Reader {
        source,
        lang,
        aliases: Aliases::read(root, source, lang),
    };
    let mut found = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
        found.extend(reader.link(node));
        ControlFlow::Continue(Walk::Descend)
    });
    Some(found)
}

struct Reader<'s> {
    source: &'s [u8],
    lang: LangId,
    aliases: Aliases,
}

/// 相手の名前を集めた途中の結果。
#[derive(Default)]
struct Supers {
    names: Vec<String>,
    is_opaque: bool,
}

impl<'s> Reader<'s> {
    fn text(&self, node: Node<'_>) -> &'s str {
        text(node, self.source)
    }

    fn name(&self, node: Node<'_>) -> String {
        type_key(self.lang, spelling(self.lang, node, self.source))
    }

    fn found(&self, name: Option<Node<'_>>, form: Form, supers: Supers) -> Option<TypeLink> {
        Some(TypeLink {
            name: name.map(|name| self.name(name)).unwrap_or_default(),
            form,
            supers: supers.names,
            is_opaque: supers.is_opaque,
        })
    }

    /// 型とは限らない宣言。型の名前に見えなければ、型と取り違えない。
    fn unknown(&self, name: Node<'_>, supers: Supers) -> Option<TypeLink> {
        let is_like_type = self.text(name).starts_with(char::is_uppercase);
        is_like_type.then(|| self.found(Some(name), Form::Unknown, supers))?
    }

    fn add(&self, supers: &mut Supers, name: String) {
        match self.aliases.resolve(&name) {
            Some(real) => supers.names.push(real),
            None => {
                supers.names.push(name);
                supers.is_opaque = true;
            }
        }
    }

    fn add_type(&self, supers: &mut Supers, ty: Node<'_>) {
        match type_name(self.lang, ty, self.source) {
            Some(name) => {
                self.add(supers, type_key(self.lang, &name));
            }
            None => supers.is_opaque = true,
        }
    }

    fn types<'t>(&self, types: impl IntoIterator<Item = Node<'t>>) -> Supers {
        let mut supers = Supers::default();
        for ty in types {
            self.add_type(&mut supers, ty);
        }
        supers
    }

    /// 式の中の名前の全部。`mixin(Cache)` のような式は、何を継承するかを読み取れない。
    fn names_in(&self, value: Node<'_>) -> Supers {
        let mut supers = Supers::default();
        let _: ControlFlow<()> = walk_preorder(value, Children::Named, |node, _| {
            match node.kind() {
                "type_arguments" => return ControlFlow::Continue(Walk::Skip),
                "constant" | "identifier" | "property_identifier" | "type_identifier" => {
                    self.add(&mut supers, self.name(node));
                }
                "call" | "call_expression" | "class" | "ternary_expression" => {
                    supers.is_opaque = true;
                }
                _ => {}
            }
            ControlFlow::Continue(Walk::Descend)
        });
        supers
    }

    fn link(&self, node: Node<'_>) -> Vec<TypeLink> {
        let found = match self.lang {
            LangId::Javascript | LangId::Typescript | LangId::Tsx => self.js(node),
            LangId::Kotlin => self.kotlin(node),
            LangId::CSharp => self.csharp(node),
            LangId::Swift => self.swift(node),
            LangId::Go => self.go(node),
            LangId::Php => self.php(node),
            LangId::Java => self.java(node),
            LangId::Ruby => self.ruby(node),
            LangId::Python
            | LangId::Rust
            | LangId::C
            | LangId::Cpp
            | LangId::Zig
            | LangId::Bash
            | LangId::Xojo => None,
        };
        found.into_iter().collect()
    }

    fn js(&self, node: Node<'_>) -> Option<TypeLink> {
        let field = |name| node.child_by_field_name(name);
        let heritage = |class: Node<'_>| {
            let clause = child_of(class, &["class_heritage"]);
            clause.map_or_else(Supers::default, |clause| self.names_in(clause))
        };
        match node.kind() {
            "abstract_class_declaration" | "class_declaration" => {
                self.found(field("name"), Form::Class, heritage(node))
            }
            "class" => self.found(field("name"), Form::Class, heritage(node)),
            "interface_declaration" => {
                let clause = child_of(node, &["extends_type_clause"]);
                let supers = clause.map_or_else(Supers::default, |clause| self.names_in(clause));
                self.found(field("name"), Form::Interface, supers)
            }
            "type_alias_declaration" => {
                let mut supers = Supers::default();
                let mut open = vec![field("value")?];
                while let Some(ty) = open.pop() {
                    match ty.kind() {
                        "intersection_type" | "parenthesized_type" | "union_type" => {
                            open.extend(children(ty));
                        }
                        "generic_type" | "type_identifier" => self.add_type(&mut supers, ty),
                        "nested_type_identifier" => {
                            let name = ty.child_by_field_name("name")?;
                            self.add(&mut supers, self.name(name));
                        }
                        _ => {}
                    }
                }
                self.found(field("name"), Form::Alias, supers)
            }
            // `export { Cache as Log }` と、別の名前で取り込んだものの再公開。
            "export_specifier" => {
                let name = field("name")?;
                let public = field("alias").unwrap_or(name);
                let mut supers = Supers::default();
                self.add(&mut supers, self.name(name));
                let is_renamed = supers.is_opaque || supers.names[0] != self.name(public);
                is_renamed.then(|| self.found(Some(public), Form::Alias, supers))?
            }
            // `const Log = class {}`・`exports.Log = Cache`・`{ Log: class {} }`
            "assignment_expression" | "pair" | "variable_declarator" => {
                let mut name = field("name")
                    .or_else(|| field("left"))
                    .or_else(|| field("key"))?;
                if name.kind() == "member_expression" {
                    name = name.child_by_field_name("property")?;
                }
                if self.aliases.contains(self.text(name)) {
                    return None;
                }
                let Some(value) = field("value").or_else(|| field("right")) else {
                    return self.unknown(name, Supers::default());
                };
                match value.kind() {
                    "class" => self.found(Some(name), Form::Class, heritage(value)),
                    "identifier" => {
                        let supers = self.names_in(value);
                        let is_same = supers.names.first() == Some(&self.name(name));
                        let is_like_type = self.text(name).starts_with(char::is_uppercase);
                        // `exports.Log = Log`
                        (is_like_type && !is_same)
                            .then(|| self.found(Some(name), Form::Alias, supers))?
                    }
                    "call_expression" | "member_expression" => {
                        self.unknown(name, self.names_in(value))
                    }
                    _ => self.unknown(name, Supers::default()),
                }
            }
            "enum_declaration"
            | "function_declaration"
            | "function_signature"
            | "generator_function_declaration"
            | "internal_module"
            | "module" => self.unknown(
                field("name").filter(|name| name.kind() == "identifier")?,
                Supers::default(),
            ),
            _ => None,
        }
    }

    fn kotlin(&self, node: Node<'_>) -> Option<TypeLink> {
        let name = || child_of(node, &["simple_identifier", "type_identifier"]);
        let supers = || {
            let specifiers = children(node).into_iter();
            let types = specifiers
                .filter(|child| child.kind() == "delegation_specifier")
                .filter_map(|specifier| {
                    let ty = children(specifier).first().copied()?;
                    match ty.kind() {
                        "constructor_invocation" | "explicit_delegation" => {
                            children(ty).first().copied()
                        }
                        _ => Some(ty),
                    }
                });
            self.types(types)
        };
        match node.kind() {
            "class_declaration" => {
                let mut cursor = node.walk();
                let is_interface = node
                    .children(&mut cursor)
                    .any(|child| child.kind() == "interface");
                let form = match is_interface {
                    true => Form::Interface,
                    false => Form::Class,
                };
                self.found(name(), form, supers())
            }
            "object_declaration" => self.found(name(), Form::Class, supers()),
            "object_literal" => self.found(None, Form::Class, supers()),
            "type_alias" => {
                let parts = children(node);
                let ty = parts.last().filter(|_| parts.len() > 1)?;
                self.found(name(), Form::Alias, self.types([*ty]))
            }
            "function_declaration" => {
                self.unknown(child_of(node, &["simple_identifier"])?, Supers::default())
            }
            _ => None,
        }
    }

    fn csharp(&self, node: Node<'_>) -> Option<TypeLink> {
        let name = node.child_by_field_name("name");
        let form = match node.kind() {
            "class_declaration" | "enum_declaration" | "record_declaration"
            | "struct_declaration" => Form::Class,
            "interface_declaration" => Form::Interface,
            // `global using Log = Shop.Cache;` は、どのファイルにも効く。
            "using_directive" => {
                let is_global = self.text(node).starts_with("global");
                let alias = name.filter(|_| is_global)?;
                let target = children(node).into_iter().find(|child| *child != alias)?;
                return self.found(Some(alias), Form::Alias, self.types([target]));
            }
            "delegate_declaration" => return self.unknown(name?, Supers::default()),
            _ => return None,
        };
        let bases = child_of(node, &["base_list"]).map_or_else(Vec::new, children);
        let bases = bases
            .into_iter()
            .filter(|base| base.kind() != "argument_list");
        self.found(name, form, self.types(bases))
    }

    fn swift(&self, node: Node<'_>) -> Option<TypeLink> {
        let field = |name| node.child_by_field_name(name);
        match node.kind() {
            "class_declaration" | "protocol_declaration" => {
                let name = field("name")?;
                // `extension Shop.Rates<Int>`
                let name = match name.kind() {
                    "user_type" => {
                        let mut parts = children(name).into_iter();
                        parts.rfind(|part| part.kind() == "type_identifier")?
                    }
                    _ => name,
                };
                let specifiers = children(node).into_iter();
                let bases = specifiers
                    .filter(|child| child.kind() == "inheritance_specifier")
                    .filter_map(|specifier| specifier.child_by_field_name("inherits_from"));
                let form = match node.kind() {
                    "protocol_declaration" => Form::Interface,
                    _ => Form::Class,
                };
                self.found(Some(name), form, self.types(bases))
            }
            "typealias_declaration" => {
                let ty = children(node).last().copied()?;
                self.found(field("name"), Form::Alias, self.types([ty]))
            }
            "associatedtype_declaration" | "function_declaration" => {
                let name = field("name")?;
                let is_name = matches!(name.kind(), "simple_identifier" | "type_identifier");
                self.unknown(is_name.then_some(name)?, Supers::default())
            }
            _ => None,
        }
    }

    fn go(&self, node: Node<'_>) -> Option<TypeLink> {
        let field = |name| node.child_by_field_name(name);
        match node.kind() {
            "type_alias" => self.found(field("name"), Form::Alias, self.types([field("type")?])),
            "type_spec" => {
                let ty = field("type")?;
                let (form, supers) = match ty.kind() {
                    "struct_type" => {
                        let list = child_of(ty, &["field_declaration_list"]);
                        let fields = list.map_or_else(Vec::new, children).into_iter();
                        // 名前の無いフィールドのメソッドは、囲む型のメソッドにもなる。
                        let embedded = fields
                            .filter(|field| field.child_by_field_name("name").is_none())
                            .filter_map(|field| field.child_by_field_name("type"));
                        (Form::Class, self.types(embedded))
                    }
                    "interface_type" => {
                        let elements = children(ty).into_iter();
                        let embedded = elements
                            .filter(|element| element.kind() == "type_elem")
                            .flat_map(children);
                        (Form::Interface, self.types(embedded))
                    }
                    "function_type" | "map_type" | "slice_type" | "array_type" | "channel_type" => {
                        (Form::Class, Supers::default())
                    }
                    _ => (Form::Class, self.types([ty])),
                };
                self.found(field("name"), form, supers)
            }
            _ => None,
        }
    }

    fn php(&self, node: Node<'_>) -> Option<TypeLink> {
        let form = match node.kind() {
            "anonymous_class" | "class_declaration" | "enum_declaration" => Form::Class,
            "interface_declaration" | "trait_declaration" => Form::Interface,
            "function_call_expression" => return self.php_class_alias(node),
            _ => return None,
        };
        let body = node.child_by_field_name("body").or_else(|| {
            let kinds = ["declaration_list", "enum_declaration_list"];
            child_of(node, &kinds)
        });
        let traits = body.map_or_else(Vec::new, children);
        let traits = traits
            .into_iter()
            .filter(|member| member.kind() == "use_declaration");
        let clauses = children(node).into_iter();
        let clauses = clauses
            .filter(|child| matches!(child.kind(), "base_clause" | "class_interface_clause"));
        let supers = clauses.chain(traits).flat_map(children);
        let supers = supers.filter(|one| matches!(one.kind(), "name" | "qualified_name"));
        self.found(node.child_by_field_name("name"), form, self.types(supers))
    }

    /// `class_alias(Cache::class, 'Log')`
    fn php_class_alias(&self, call: Node<'_>) -> Option<TypeLink> {
        let function = self.text(call.child_by_field_name("function")?);
        let function = function.trim_start_matches('\\');
        if !function.eq_ignore_ascii_case("class_alias") {
            return None;
        }
        let class = |argument: Node<'_>| {
            let value = children(argument).last().copied()?;
            let name = match value.kind() {
                "class_constant_access_expression" => self.text(*children(value).first()?),
                "encapsed_string" | "string" => self.text(value).trim_matches(['\'', '"']),
                _ => return None,
            };
            let name = name.rsplit('\\').next().unwrap_or(name);
            Some(type_key(self.lang, name))
        };
        let arguments = children(call.child_by_field_name("arguments")?);
        let [real, alias, ..] = arguments[..] else {
            return None;
        };
        let mut supers = Supers::default();
        match class(real) {
            Some(real) => self.add(&mut supers, real),
            None => supers.is_opaque = true,
        }
        Some(TypeLink {
            name: class(alias)?,
            form: Form::Alias,
            supers: supers.names,
            is_opaque: supers.is_opaque,
        })
    }

    fn java(&self, node: Node<'_>) -> Option<TypeLink> {
        let field = |name| node.child_by_field_name(name);
        let form = match node.kind() {
            "class_declaration" | "enum_declaration" | "record_declaration" => Form::Class,
            "annotation_type_declaration" | "interface_declaration" => Form::Interface,
            // `new Cache() { ... }`
            "object_creation_expression" => {
                child_of(node, &["class_body"])?;
                return self.found(None, Form::Class, self.types([field("type")?]));
            }
            _ => return None,
        };
        let clauses = [field("superclass"), field("interfaces")].into_iter();
        let clauses = clauses
            .flatten()
            .chain(child_of(node, &["extends_interfaces"]));
        let supers = clauses.flat_map(children).flat_map(|ty| match ty.kind() {
            "type_list" => children(ty),
            _ => vec![ty],
        });
        self.found(field("name"), form, self.types(supers))
    }

    fn ruby(&self, node: Node<'_>) -> Option<TypeLink> {
        let field = |name| node.child_by_field_name(name);
        // `Shop::Log` は、最後の名前だけを見る。
        let last = |path: Node<'_>| self.text(path).rsplit("::").next().unwrap_or("").to_owned();
        let found = |name: String, form, supers: Supers| {
            Some(TypeLink {
                name,
                form,
                supers: supers.names,
                is_opaque: supers.is_opaque,
            })
        };
        match node.kind() {
            "class" | "module" => {
                let mut supers = field("superclass")
                    .map_or_else(Supers::default, |superclass| self.names_in(superclass));
                let mut open = vec![field("body")];
                while let Some(body) = open.pop() {
                    for statement in body.map_or_else(Vec::new, children) {
                        match statement.kind() {
                            "singleton_class" => open.push(statement.child_by_field_name("body")),
                            _ => self.add_mixins(&mut supers, statement, None),
                        }
                    }
                }
                let form = match node.kind() {
                    "module" => Form::Interface,
                    _ => Form::Class,
                };
                found(last(field("name")?), form, supers)
            }
            // `Cache.include(Store)` と `Cache.send(:include, Store)`
            "call" => {
                let receiver = field("receiver")?;
                if !matches!(receiver.kind(), "constant" | "scope_resolution") {
                    return None;
                }
                let mut supers = Supers::default();
                self.add_mixins(&mut supers, node, Some(receiver));
                (!supers.names.is_empty()).then(|| found(last(receiver), Form::Class, supers))?
            }
            "assignment" => {
                let left = field("left").filter(|left| left.kind() == "constant")?;
                let right = field("right")?;
                match right.kind() {
                    "constant" | "scope_resolution" => {
                        let mut supers = Supers::default();
                        self.add(&mut supers, last(right));
                        found(last(left), Form::Alias, supers)
                    }
                    "call" => {
                        let receiver = right.child_by_field_name("receiver");
                        let is_new = receiver.is_some_and(|receiver| {
                            matches!(self.text(receiver), "Class" | "Data" | "Module" | "Struct")
                        });
                        if !is_new {
                            return found(last(left), Form::Unknown, Supers::default());
                        }
                        let arguments = right.child_by_field_name("arguments");
                        let supers = arguments
                            .map_or_else(Supers::default, |arguments| self.names_in(arguments));
                        found(last(left), Form::Class, supers)
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// `include Store` の `Store`。`receiver` は、文に書いてあるはずの受け手。
    fn add_mixins(&self, supers: &mut Supers, statement: Node<'_>, receiver: Option<Node<'_>>) {
        if statement.kind() != "call" || statement.child_by_field_name("receiver") != receiver {
            return;
        }
        let method = statement.child_by_field_name("method");
        let method = method.map_or("", |method| self.text(method));
        let arguments = statement.child_by_field_name("arguments");
        let arguments = arguments.map_or_else(Vec::new, children);
        let is_mixin = |name: &str| matches!(name, "extend" | "include" | "prepend");
        let is_sent = || {
            matches!(method, "public_send" | "send")
                && arguments
                    .first()
                    .is_some_and(|name| is_mixin(self.text(*name).trim_start_matches(':')))
        };
        if !is_mixin(method) && !is_sent() {
            return;
        }
        for argument in arguments {
            if argument.kind() == "simple_symbol" {
                continue;
            }
            let found = self.names_in(argument);
            supers.names.extend(found.names);
            supers.is_opaque |= found.is_opaque;
        }
    }
}
