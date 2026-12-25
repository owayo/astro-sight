//! メンバーの名前が、どの型のものか。
//!
//! 同じ名前のメソッドを持つ別の型の呼び出しを、変えたメソッドの呼び出しから分けるために使う。型の推論はしない。
//! 宣言に書いた型か、その場で作った値 (`new Log()`) だけを読み、決められないものは「分からない」とする。
//! 戻り値の型と、ほかのファイルに書いたフィールドの型は見ない。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::rc::Rc;

use tree_sitter::{Node, Point};

use super::constructors::{Arguments, Contract, arguments, parameters};
use super::stale_calls::syntax;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::{LangId, normalize_identifier};

mod family;
mod links;
mod ruby;
#[cfg(test)]
mod tests;
mod variables;

pub(crate) use family::{Group, TypeIndex, Use};
use links::Aliases;
pub(crate) use links::links;
pub(crate) use variables::Value;
use variables::{Extent, Variables, child_of, children, spelling, type_name, value_of};

/// 宣言の持ち主。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Owner {
    /// 型に属さない関数。
    None,
    /// この名前の型。拡張なら、拡張した型。
    Type(String),
}

/// 呼び出しの受け手。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Receiver {
    /// 受け手の無い、型に属さない関数の呼び出し。
    None,
    /// 型の分かる値。
    Value(Value),
    /// 変数として宣言していない名前。型の名前なら、その型のメンバーを指す。
    Named(String),
}

impl Receiver {
    /// 受け手の型の名前と、その使い方。型に属さない関数の呼び出しでは `None`。
    pub(crate) fn ty(&self) -> Option<(&str, Use)> {
        match self {
            Self::Value(value) if value.is_exact => Some((&value.ty, Use::Creates)),
            Self::Value(value) => Some((&value.ty, Use::Holds)),
            Self::Named(name) => Some((name, Use::Names)),
            Self::None => None,
        }
    }
}

/// 関数かメソッドの宣言。
#[derive(Clone)]
pub(crate) struct Declared {
    pub(crate) owner: Owner,
    contract: Option<Contract>,
    /// 自分のほかを受け手にして呼べないか (Ruby の `private`)。
    pub(crate) is_private: bool,
}

/// 関数かメソッドの呼び出し。
#[derive(Clone)]
pub(crate) struct Called {
    pub(crate) name: String,
    /// 分からなければ `None`。
    pub(crate) receiver: Option<Receiver>,
    /// 自分のほかの受け手を書いた呼び出しか。
    pub(crate) has_other_receiver: bool,
    arguments: Arguments,
}

impl Declared {
    /// 引数の合わない呼び出しか。どちらかの引数を読み取れなければ `false`。
    pub(crate) fn rejects(&self, call: &Called) -> bool {
        call.arguments.is_known()
            && self
                .contract
                .as_ref()
                .is_some_and(|contract| !contract.may_take(&call.arguments))
    }

    /// 引数の並びが同じか。どちらかを読み取れなければ `None`。
    pub(crate) fn has_shape_of(&self, other: &Self) -> Option<bool> {
        let contracts = self.contract.as_ref().zip(other.contract.as_ref());
        contracts.map(|(one, other)| one.has_shape_of(other))
    }
}

/// ファイル 1 つの、探す名前の宣言と呼び出し。名前の位置から引く。
#[derive(Default)]
pub(crate) struct Members {
    pub(crate) declared: HashMap<Point, Declared>,
    pub(crate) called: HashMap<Point, Called>,
}

/// 型の名前を比べるための綴り。PHP のクラス名は、大文字と小文字を区別しない。
pub(crate) fn type_key(lang: LangId, name: &str) -> String {
    let name = normalize_identifier(lang, name);
    match lang {
        LangId::Php => name.to_lowercase(),
        _ => name.into_owned(),
    }
}

/// メンバーの持ち主を読める言語か。
pub(crate) fn is_supported(lang: LangId) -> bool {
    match lang {
        LangId::Javascript
        | LangId::Typescript
        | LangId::Tsx
        | LangId::Kotlin
        | LangId::CSharp
        | LangId::Swift
        | LangId::Go
        | LangId::Php
        | LangId::Java
        | LangId::Ruby => true,
        LangId::Python
        | LangId::Rust
        | LangId::C
        | LangId::Cpp
        | LangId::Zig
        | LangId::Bash
        | LangId::Xojo => false,
    }
}

/// ファイルを読む。構文エラーのあるファイルでは、名前の役割を読み違えうるので `None`。
pub(crate) fn members(
    root: Node<'_>,
    source: &[u8],
    lang: LangId,
    is_wanted: &dyn Fn(&str) -> bool,
) -> Option<Members> {
    if root.has_error() || !is_supported(lang) {
        return None;
    }
    let mut reader = Reader {
        root,
        source,
        lang,
        is_wanted,
        aliases: Aliases::read(root, source, lang),
        parameters: type_parameters(root, source, lang),
        frames: Vec::new(),
        tables: HashMap::new(),
        file: None,
        structs: None,
        replaced: None,
        found: Members::default(),
        own: HashSet::new(),
        bare: Vec::new(),
    };
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        while reader.frames.last().is_some_and(|(at, _)| *at >= depth) {
            reader.frames.pop();
        }
        reader.visit(node, &ancestors);
        reader.open(node, &ancestors);
        ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    Some(reader.finish())
}

/// 型引数の名前。どの型を指すかは、使う所で決まる。
fn type_parameters(root: Node<'_>, source: &[u8], lang: LangId) -> HashSet<String> {
    let mut found = HashSet::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
        let name = |name: &Node<'_>| matches!(name.kind(), "identifier" | "type_identifier");
        let count = match node.kind() {
            "associatedtype_declaration" | "type_parameter" => 1,
            // Go の `[K, V any]`
            "type_parameter_declaration" => usize::MAX,
            _ => 0,
        };
        if count > 0 {
            let names = children(node).into_iter().filter(name).take(count);
            found.extend(names.map(|name| spelling(lang, name, source).to_owned()));
        }
        ControlFlow::Continue(Walk::Descend)
    });
    found
}

/// 走査中に開いている範囲。
enum Frame<'t> {
    Type {
        node: Node<'t>,
        /// 名前で指せない型では `None`。
        name: Option<String>,
        is_open: bool,
    },
    Function {
        node: Node<'t>,
        /// `this` を外側から引き継がない関数か (JavaScript の `function`)。
        hides_this: bool,
    },
    /// 修飾の無い名前と `this` が、囲む型のものとは限らない所 (Kotlin のラムダと拡張関数、Ruby のブロック)。
    Rebound,
}

/// 囲む型。
struct Outer<'t> {
    node: Node<'t>,
    /// 名前で指せない型では `None`。
    name: Option<String>,
    /// 書いていないメンバーを持ちうるか。
    is_open: bool,
    /// この型の中で、いちばん外側の関数。
    function: Option<Node<'t>>,
}

/// 受け手を書かない呼び出し。囲む型のメソッドかもしれない。
struct Bare {
    at: Point,
    name: String,
    /// 囲む型の節と名前と、書いていないメンバーを持ちうるか。内側から。
    outers: Vec<(usize, Option<String>, bool)>,
    /// どの型のメソッドでもなければ、型に属さない関数か。
    may_be_free: bool,
}

struct Reader<'a, 't> {
    root: Node<'t>,
    source: &'a [u8],
    lang: LangId,
    is_wanted: &'a dyn Fn(&str) -> bool,
    aliases: Aliases,
    parameters: HashSet<String>,
    /// (根からの深さ, 範囲)
    frames: Vec<(usize, Frame<'t>)>,
    /// 関数か型の節の番号 → 中の変数。
    tables: HashMap<usize, Rc<Variables>>,
    file: Option<Rc<Variables>>,
    /// Go の構造体の名前 → フィールドの型。
    structs: Option<HashMap<String, HashMap<String, Option<Value>>>>,
    /// 値を入れ直した属性の名前 (`this.log = other`)。
    replaced: Option<HashSet<String>>,
    found: Members,
    /// 型の節の番号と、直に書いたメソッドの名前。
    own: HashSet<(usize, String)>,
    bare: Vec<Bare>,
}

fn is_js(lang: LangId) -> bool {
    syntax::is_js(lang)
}

/// 型の中の修飾の無い名前が、その型のメンバーを指す言語か。
fn has_implicit_receiver(lang: LangId) -> bool {
    matches!(
        lang,
        LangId::Java | LangId::Kotlin | LangId::CSharp | LangId::Swift | LangId::Ruby
    )
}

impl<'t> Reader<'_, 't> {
    fn text(&self, node: Node<'_>) -> &str {
        node.utf8_text(self.source).unwrap_or_default()
    }

    fn wanted(&self, name: Node<'_>) -> Option<String> {
        let name = normalize_identifier(self.lang, self.text(name));
        (self.is_wanted)(&name).then(|| name.into_owned())
    }

    fn visit(&mut self, node: Node<'t>, ancestors: &[Node<'t>]) {
        let parent = ancestors.last().copied();
        let function = syntax::function(self.lang, node, parent, self.source);
        // コンストラクターの名前は、型の名前。
        let is_method = !matches!(
            node.kind(),
            "constructor_declaration" | "preproc_def" | "preproc_function_def"
        );
        if let Some(function) = function.filter(|_| is_method)
            && let Some(name) = self.wanted(function.name)
        {
            self.declare(node, &function, name, ancestors);
        }
        if let Some(symbol) = ruby::own_method_symbol(self.lang, node, ancestors, self.source)
            && (self.is_wanted)(symbol)
        {
            // `:name` の `name` の位置。
            let at = node.start_position();
            let at = Point::new(at.row, at.column + 1);
            let called = Called {
                name: symbol.to_owned(),
                receiver: self.ruby_self(&self.outers()),
                has_other_receiver: false,
                arguments: Arguments::unknown(),
            };
            self.found.called.insert(at, called);
        }
        if let Some(callee) = syntax::callee(self.lang, node, self.source)
            && node.kind() != "object_creation_expression"
            && let Some(name) = self.wanted(callee.name)
        {
            self.call(node, &callee, name, ancestors);
        }
    }

    fn declare(
        &mut self,
        node: Node<'t>,
        function: &syntax::Function<'t>,
        name: String,
        ancestors: &[Node<'t>],
    ) {
        let outers = self.outers();
        // 関数の中の関数は、外から指せない。
        if outers.first().is_some_and(|outer| outer.function.is_some()) {
            return;
        }
        let innermost = outers
            .iter()
            // `class << self` の中のメソッドは、囲むクラスのもの。
            .find(|outer| self.lang != LangId::Ruby || outer.name.is_some())
            .or(outers.last())
            .filter(|outer| outer.node != self.root);
        let owner = match extended_type(self.lang, node, self.source) {
            Some(Some(ty)) => self.resolve(&ty).map(Owner::Type),
            Some(None) => None,
            None => match (&function.owner, innermost) {
                (Some(owner), _) => Some(Owner::Type(owner.clone())),
                (None, None) => Some(Owner::None),
                (None, Some(outer)) => {
                    self.own.insert((outer.node.id(), name));
                    outer.name.clone().map(Owner::Type)
                }
            },
        };
        let Some(owner) = owner else {
            return;
        };
        let owner = match owner {
            Owner::Type(ty) => Owner::Type(type_key(self.lang, &ty)),
            Owner::None => Owner::None,
        };
        let is_plain = !syntax::is_wrapped(self.lang, node, ancestors, self.source);
        let contract = is_plain
            .then(|| parameters(self.lang, function.signature, self.source))
            .flatten();
        let at = function.name.start_position();
        let declared = Declared {
            owner,
            contract,
            is_private: ruby::is_private(self.lang, node, self.source),
        };
        self.found.declared.insert(at, declared);
    }

    /// `node` が型か関数なら、中を読む間だけ範囲を積む。
    fn open(&mut self, node: Node<'t>, ancestors: &[Node<'t>]) {
        let (depth, parent) = (ancestors.len(), ancestors.last().copied());
        if let Some(ty) = syntax::type_name(self.lang, node, parent, self.source) {
            // 拡張に書いたメソッドは、ほかの所に書いたメンバーも使える。
            let is_extension = node.kind() == "class_declaration"
                && node
                    .child_by_field_name("declaration_kind")
                    .is_some_and(|kind| self.text(kind) == "extension");
            let frame = Frame::Type {
                node,
                name: ty.names.and_then(|names| names.last().cloned()),
                is_open: ty.is_open || is_extension,
            };
            self.frames.push((depth, frame));
        }
        if syntax::is_function_scope(self.lang, node.kind()) {
            let hides_this = match node.kind() {
                "method_definition" => parent.is_none_or(|parent| parent.kind() != "class_body"),
                kind => is_js(self.lang) && kind != "arrow_function",
            };
            let frame = Frame::Function { node, hides_this };
            self.frames.push((depth, frame));
        }
        let is_rebound = match self.lang {
            LangId::Kotlin => {
                node.kind() == "lambda_literal"
                    || extended_type(self.lang, node, self.source).is_some()
            }
            LangId::Ruby => ruby::may_change_self(node, parent, self.source),
            _ => false,
        };
        if is_rebound {
            self.frames.push((depth, Frame::Rebound));
        }
    }

    /// 囲む型。内側から並べ、最後はファイル。
    fn outers(&self) -> Vec<Outer<'t>> {
        let mut found = Vec::new();
        let mut function = None;
        for (_, frame) in self.frames.iter().rev() {
            match frame {
                Frame::Type {
                    node,
                    name,
                    is_open,
                } => found.push(Outer {
                    node: *node,
                    name: name.clone(),
                    is_open: *is_open,
                    function: function.take(),
                }),
                Frame::Function { node, .. } => function = Some(*node),
                Frame::Rebound => {}
            }
        }
        found.push(Outer {
            node: self.root,
            name: None,
            is_open: false,
            function,
        });
        found
    }

    fn call(
        &mut self,
        node: Node<'t>,
        callee: &syntax::Callee<'t>,
        name: String,
        ancestors: &[Node<'t>],
    ) {
        let at = callee.name.start_position();
        let outers = self.outers();
        let is_own = matches!(
            callee.receiver,
            syntax::Receiver::None | syntax::Receiver::Own
        );
        let receiver = match (&callee.receiver, callee.object) {
            _ if self.lang == LangId::Ruby => is_own.then(|| self.ruby_self(&outers)).flatten(),
            (syntax::Receiver::None, _) if has_implicit_receiver(self.lang) => {
                let is_rebound = self.is_rebound();
                let is_file = |outer: &&Outer<'_>| outer.node != self.root;
                self.bare.push(Bare {
                    at,
                    name: name.clone(),
                    outers: outers
                        .iter()
                        .filter(is_file)
                        .map(|outer| (outer.node.id(), outer.name.clone(), outer.is_open))
                        .collect(),
                    may_be_free: matches!(self.lang, LangId::Kotlin | LangId::Swift) && !is_rebound,
                });
                None
            }
            (syntax::Receiver::None, _) => Some(Receiver::None),
            (_, Some(object)) => self.receiver(object, &outers),
            (_, None) => None,
        };
        let outer = ancestors.last().copied();
        let arguments = arguments(self.lang, node, outer, self.source);
        self.found.called.insert(
            at,
            Called {
                name,
                receiver,
                has_other_receiver: !is_own,
                arguments,
            },
        );
    }

    /// Ruby の `self`。囲むクラスか、モジュールを取り込んだクラスの値。
    fn ruby_self(&self, outers: &[Outer<'t>]) -> Option<Receiver> {
        if self.is_rebound() {
            return None;
        }
        let ty = outers.iter().find_map(|outer| outer.name.clone())?;
        Some(Receiver::Value(Value {
            ty,
            is_exact: false,
        }))
    }

    fn is_rebound(&self) -> bool {
        let mut frames = self.frames.iter();
        frames.any(|(_, frame)| matches!(frame, Frame::Rebound))
    }

    /// 書いた型の名前の、元の名前。型引数と、元の名前の分からない取り込みは `None`。
    fn resolve(&self, ty: &str) -> Option<String> {
        if self.parameters.contains(ty) {
            return None;
        }
        self.aliases.resolve(&type_key(self.lang, ty))
    }

    fn value(&self, value: Value, outers: &[Outer<'t>]) -> Option<Receiver> {
        let ty = match value.ty.as_str() {
            "Self" | "self" | "static" => outers.first()?.name.clone()?,
            ty => ty.to_owned(),
        };
        let ty = self.resolve(&ty)?;
        let is_exact = value.is_exact;
        Some(Receiver::Value(Value { ty, is_exact }))
    }

    fn receiver(&mut self, object: Node<'t>, outers: &[Outer<'t>]) -> Option<Receiver> {
        let mut object = object;
        // `log!!`・`log!`・`(log)`
        while matches!(
            object.kind(),
            "non_null_expression"
                | "parenthesized_expression"
                | "postfix_expression"
                | "postfix_unary_expression"
                | "tuple_expression"
        ) {
            let [inner] = children(object)[..] else {
                return None;
            };
            object = inner;
        }
        if let Some(value) = value_of(self.lang, object, self.source) {
            if value.is_exact && self.is_variable(&value.ty, object, outers) {
                return None;
            }
            return self.value(value, outers);
        }
        if self.is_own(object) {
            let ty = self.own_type(outers)?;
            return self.value(
                Value {
                    ty,
                    is_exact: false,
                },
                outers,
            );
        }
        match object.kind() {
            "identifier" | "name" | "simple_identifier" | "type_identifier" | "variable_name" => {
                self.named(object, outers)
            }
            "field_access"
            | "member_access_expression"
            | "member_expression"
            | "navigation_expression"
            | "nullsafe_member_access_expression"
            | "selector_expression" => self.field(object, outers),
            _ => None,
        }
    }

    /// `name` が、型ではなく変数の名前か。
    fn is_variable(&mut self, name: &str, at: Node<'t>, outers: &[Outer<'t>]) -> bool {
        self.lookup(name, at.start_byte(), outers, false).is_some()
    }

    fn table(&mut self, node: Node<'t>, extent: Extent) -> Rc<Variables> {
        let (lang, source) = (self.lang, self.source);
        let read = || Rc::new(Variables::read(node, lang, source, extent));
        match extent {
            Extent::File => self.file.get_or_insert_with(read).clone(),
            Extent::Function | Extent::Members => {
                self.tables.entry(node.id()).or_insert_with(read).clone()
            }
        }
    }

    /// 名前 `name` の変数の型。外側の `None` は、このファイルでは変数として宣言していないとき。
    fn lookup(
        &mut self,
        name: &str,
        at: usize,
        outers: &[Outer<'t>],
        is_rebound: bool,
    ) -> Option<Option<Value>> {
        for outer in outers {
            if let Some(function) = outer.function {
                let table = self.table(function, Extent::Function);
                if let Some(found) = table.get(name, at) {
                    return Some(found);
                }
                // PHP の関数の中からは、外の変数は見えない。
                if self.lang == LangId::Php {
                    return Some(None);
                }
            }
            if outer.node == self.root {
                if self.lang == LangId::Php {
                    return Some(None);
                }
                let table = self.table(self.root, Extent::File);
                if let Some(found) = table.get(name, at) {
                    return Some(found);
                }
                continue;
            }
            if !has_implicit_receiver(self.lang) {
                continue;
            }
            // ラムダの受け手のメンバーかもしれない。
            if is_rebound {
                return Some(None);
            }
            let table = self.table(outer.node, Extent::Members);
            if let Some(found) = table.get(name, at) {
                return Some(found);
            }
            // 継承したメンバーかもしれない。
            if outer.is_open {
                return Some(None);
            }
        }
        None
    }

    fn named(&mut self, object: Node<'t>, outers: &[Outer<'t>]) -> Option<Receiver> {
        let name = spelling(self.lang, object, self.source).to_owned();
        // PHP の `Log::put(1)` の `Log` は、型の名前。
        if object.kind() != "name" {
            let is_rebound = self.is_rebound();
            if let Some(found) = self.lookup(&name, object.start_byte(), outers, is_rebound) {
                return self.value(found?, outers);
            }
        }
        self.resolve(&name).map(Receiver::Named)
    }

    /// `this.log` と、Go の `service.log` の型。
    fn field(&mut self, access: Node<'t>, outers: &[Outer<'t>]) -> Option<Receiver> {
        let field = |name| access.child_by_field_name(name);
        let (object, name) = match access.kind() {
            "field_access" => (field("object")?, field("field")?),
            "member_access_expression" if self.lang == LangId::CSharp => {
                // `this` は、名前の無い節になる。
                if self.text(field("expression")?) != "this" {
                    return None;
                }
                return self.own_field(field("name")?, outers);
            }
            "member_access_expression" | "nullsafe_member_access_expression" => {
                (field("object")?, field("name")?)
            }
            "member_expression" => (field("object")?, field("property")?),
            "navigation_expression" => {
                let [object, suffix] = children(access)[..] else {
                    return None;
                };
                (object, *children(suffix).last()?)
            }
            "selector_expression" => (field("operand")?, field("field")?),
            _ => return None,
        };
        if self.lang == LangId::Go {
            let Receiver::Value(owner) = self.receiver(object, outers)? else {
                return None;
            };
            let name = self.text(name).to_owned();
            let value = self.struct_field(&owner.ty, &name)?;
            return self.value(value, outers);
        }
        if !self.is_own(object) || self.own_type(outers).is_none() {
            return None;
        }
        self.own_field(name, outers)
    }

    /// いちばん内側の型の、フィールド `name` の型。
    fn own_field(&mut self, name: Node<'t>, outers: &[Outer<'t>]) -> Option<Receiver> {
        let outer = outers.first().filter(|outer| outer.node != self.root)?;
        if is_js(self.lang) {
            let value = self.js_field(outer.node, name)?;
            return self.value(value, outers);
        }
        let name = spelling(self.lang, name, self.source).to_owned();
        let table = self.table(outer.node, Extent::Members);
        let value = table.get(&name, 0)??;
        self.value(value, outers)
    }

    /// 作った値を入れたきり変えない、JavaScript・TypeScript のフィールドの型。
    fn js_field(&mut self, class: Node<'t>, name: Node<'t>) -> Option<Value> {
        let name = name.utf8_text(self.source).ok()?;
        let body = class.child_by_field_name("body")?;
        let mut fields = children(body).into_iter().filter(|member| {
            matches!(
                member.kind(),
                "field_definition" | "public_field_definition"
            ) && member
                .child_by_field_name("name")
                .or_else(|| member.child_by_field_name("property"))
                .is_some_and(|other| self.text(other) == name)
        });
        let field = fields.next().filter(|_| fields.next().is_none())?;
        let mut cursor = field.walk();
        let is_guarded = name.starts_with('#')
            || field.children(&mut cursor).any(|child| {
                child.kind() == "readonly"
                    || child.kind() == "accessibility_modifier" && self.text(child) == "private"
            });
        let value = field.child_by_field_name("value").filter(|_| is_guarded)?;
        let value = value_of(self.lang, value, self.source)?;
        let replaced = self
            .replaced
            .get_or_insert_with(|| replaced_names(self.root, self.source));
        let is_replaced = replaced.contains(name);
        (!is_replaced).then_some(value)
    }

    /// Go の構造体 `owner` のフィールド `name` の型。このファイルに書いた構造体だけを見る。
    fn struct_field(&mut self, owner: &str, name: &str) -> Option<Value> {
        if self.structs.is_none() {
            self.structs = Some(self.read_structs());
        }
        let structs = self.structs.as_ref()?;
        structs.get(owner)?.get(name)?.clone()
    }

    fn read_structs(&self) -> HashMap<String, HashMap<String, Option<Value>>> {
        let mut found: HashMap<String, HashMap<String, Option<Value>>> = HashMap::new();
        let _: ControlFlow<()> = walk_preorder(self.root, Children::Named, |node, _| {
            if node.kind() != "type_spec" {
                return ControlFlow::Continue(Walk::Descend);
            }
            let name = node.child_by_field_name("name");
            let list = node
                .child_by_field_name("type")
                .and_then(|ty| child_of(ty, &["field_declaration_list"]));
            if let Some((name, list)) = name.zip(list) {
                let mut fields = HashMap::new();
                for field in children(list) {
                    let ty = field.child_by_field_name("type");
                    let ty = ty.and_then(|ty| type_name(self.lang, ty, self.source));
                    let value = ty.map(|ty| Value {
                        ty,
                        is_exact: false,
                    });
                    let mut cursor = field.walk();
                    for name in field.children_by_field_name("name", &mut cursor) {
                        fields.insert(self.text(name).to_owned(), value.clone());
                    }
                }
                found.insert(self.text(name).to_owned(), fields);
            }
            ControlFlow::Continue(Walk::Skip)
        });
        found
    }

    /// 自分自身を指す式か。
    fn is_own(&self, object: Node<'_>) -> bool {
        let spelling = self.text(object);
        match self.lang {
            LangId::Php => matches!(spelling, "$this" | "self" | "static"),
            LangId::Swift => matches!(spelling, "self" | "Self"),
            LangId::Go => false,
            LangId::Ruby => spelling == "self",
            _ => spelling == "this",
        }
    }

    /// `this` の型。
    fn own_type(&self, outers: &[Outer<'t>]) -> Option<String> {
        if self.is_rebound() {
            return None;
        }
        // `function` は、`this` を外側から引き継がない。
        let mut frames = self.frames.iter().rev().map(|(_, frame)| frame);
        let is_hidden = frames
            .find_map(|frame| match frame {
                Frame::Type { .. } => Some(false),
                Frame::Function { hides_this, .. } => hides_this.then_some(true),
                Frame::Rebound => None,
            })
            .unwrap_or(false);
        if is_hidden {
            return None;
        }
        outers.first()?.name.clone()
    }

    fn finish(mut self) -> Members {
        for bare in std::mem::take(&mut self.bare) {
            let mut receiver = bare.may_be_free.then_some(Receiver::None);
            for (node, name, is_open) in &bare.outers {
                if self.own.contains(&(*node, bare.name.clone())) {
                    receiver = name.as_ref().map(|name| {
                        let ty = type_key(self.lang, name);
                        Receiver::Value(Value {
                            ty,
                            is_exact: false,
                        })
                    });
                    break;
                }
                // 継承したメソッドかもしれない。
                if *is_open {
                    receiver = None;
                    break;
                }
            }
            if let Some(called) = self.found.called.get_mut(&bare.at) {
                called.receiver = receiver;
            }
        }
        self.found
    }
}

/// `this.log = other` の `log`。
fn replaced_names(root: Node<'_>, source: &[u8]) -> HashSet<String> {
    let mut found = HashSet::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
        if matches!(
            node.kind(),
            "assignment_expression" | "augmented_assignment_expression"
        ) {
            let left = node.child_by_field_name("left");
            let property = left.and_then(|left| left.child_by_field_name("property"));
            let name = property.and_then(|property| property.utf8_text(source).ok());
            found.extend(name.map(str::to_owned));
        }
        ControlFlow::Continue(Walk::Descend)
    });
    found
}

/// 拡張関数の、拡張した型 (Kotlin の `fun Log.put()` と C# の `Put(this Log log)`)。
///
/// 外側の `None` は拡張でない関数、内側の `None` は型の名前を読み取れない拡張。
fn extended_type(lang: LangId, node: Node<'_>, source: &[u8]) -> Option<Option<String>> {
    match (lang, node.kind()) {
        (LangId::Kotlin, "function_declaration") => {
            let before = children(node)
                .into_iter()
                .take_while(|child| child.kind() != "simple_identifier");
            let mut types =
                before.filter(|child| !matches!(child.kind(), "modifiers" | "type_parameters"));
            types.next().map(|ty| type_name(lang, ty, source))
        }
        (LangId::CSharp, "method_declaration") => {
            let parameters = node.child_by_field_name("parameters")?;
            let first = *children(parameters).first()?;
            let is_receiver = children(first).iter().any(|child| {
                child.kind() == "modifier" && child.utf8_text(source).ok() == Some("this")
            });
            let ty = first.child_by_field_name("type").filter(|_| is_receiver)?;
            Some(type_name(lang, ty, source))
        }
        _ => None,
    }
}
