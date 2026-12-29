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

mod accesses;
mod family;
mod links;
mod ruby;
mod steps;
pub(super) mod swift;
#[cfg(test)]
mod tests;
mod variables;

use accesses::{Object, accesses};
pub(crate) use family::{Group, TypeIndex, Use, may_declare};
use links::Aliases;
pub(crate) use links::links;
use steps::has_written_types;
pub(crate) use steps::{MAX_STEPS, Step, step_types};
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
    /// 型の名前の書き方をした、このファイルに宣言の無い名前か経路 (`shop.Color`)。継承したメンバーの名前かも
    /// しれない。[`members_and_values`] だけが使う。
    Likely(String),
    /// ほかの宣言を読むまで、型が分からない値。[`members_and_values`] だけが使う。
    Path(Path),
}

/// 型 `ty` の値か名前から、フィールドかメソッドをたどった値 (`order.rate`)。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Path {
    pub(crate) ty: String,
    /// たどる名前。先にたどるものを、後ろに置く。
    pub(crate) steps: Vec<String>,
    /// 最初にたどる名前が、`ty` の継承したフィールドではなく、型の名前かもしれないか。
    pub(crate) is_bare: bool,
}

impl Receiver {
    /// 受け手の型の名前と、その使い方。型に属さない関数の呼び出しでは `None`。
    pub(crate) fn ty(&self) -> Option<(&str, Use)> {
        match self {
            Self::Value(value) if value.is_exact => Some((&value.ty, Use::Creates)),
            Self::Value(value) => Some((&value.ty, Use::Holds)),
            Self::Named(name) | Self::Likely(name) => Some((name, Use::Names)),
            Self::None | Self::Path(_) => None,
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

/// メンバーを値として使う所。
#[derive(Clone)]
pub(crate) struct Accessed {
    pub(crate) name: String,
    /// 分からなければ `None`。
    pub(crate) receiver: Option<Receiver>,
    /// 定数として指すか (PHP の `Rate::MAX`)。
    pub(crate) is_constant: bool,
}

/// ファイル 1 つの、探す名前の宣言と呼び出し。名前の位置から引く。
#[derive(Default)]
pub(crate) struct Members {
    pub(crate) declared: HashMap<Point, Declared>,
    pub(crate) called: HashMap<Point, Called>,
    /// 戻り値の型から分かる列挙ケースの候補。宣言との照合は impact だけで行う。
    pub(super) swift_cases: Vec<(Point, swift::Case)>,
    /// [`members_and_values`] だけが読む。
    pub(crate) accessed: HashMap<Point, Accessed>,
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

/// ファイル全体の、変数・引数・フィールドに書いた型。
pub(crate) struct WrittenTypes {
    lang: LangId,
    variables: Variables,
    /// 型の節の範囲と名前。
    types: Vec<(std::ops::Range<usize>, String)>,
}

impl WrittenTypes {
    pub(crate) fn read(root: Node<'_>, source: &[u8], lang: LangId) -> Self {
        let mut types = Vec::new();
        let mut parents: Vec<Node<'_>> = Vec::new();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
            parents.truncate(depth);
            let parent = parents.last().copied();
            parents.push(node);
            let name = syntax::type_name(lang, node, parent, source).and_then(|ty| ty.names);
            if let Some(name) = name.and_then(|names| names.last().cloned()) {
                types.push((node.byte_range(), name));
            }
            ControlFlow::Continue(Walk::Descend)
        });
        Self {
            lang,
            variables: Variables::read(root, lang, source, Extent::Function),
            types,
        }
    }

    /// `color`・`self`・`item.color` の型。`item` の型は見ず、`color` と書いた宣言の型がそろうかだけを見る。
    pub(crate) fn of(&self, value: Node<'_>, source: &[u8]) -> Option<String> {
        let spelling = value.utf8_text(source).ok()?;
        let spelling = spelling.trim_matches(['(', ')']).trim();
        if matches!(spelling, "self" | "this") {
            let mut around = self.types.iter().rev();
            let own = around.find(|(range, _)| range.contains(&value.start_byte()));
            return own.map(|(_, name)| type_key(self.lang, name));
        }
        let name = spelling.rsplit('.').next()?;
        let value = self.variables.get(name, value.start_byte())??;
        Some(type_key(self.lang, &value.ty))
    }
}

/// ファイルを読む。構文エラーのあるファイルでは、名前の役割を読み違えうるので `None`。
pub(crate) fn members(
    root: Node<'_>,
    source: &[u8],
    lang: LangId,
    is_wanted: &dyn Fn(&str) -> bool,
) -> Option<Members> {
    if root.has_error() {
        return None;
    }
    read(root, source, lang, is_wanted, false)
}

/// [`members`] に、値としての利用を足したもの。構文エラーのあるファイルも読む。
pub(crate) fn members_and_values(
    root: Node<'_>,
    source: &[u8],
    lang: LangId,
    is_wanted: &dyn Fn(&str) -> bool,
) -> Option<Members> {
    read(root, source, lang, is_wanted, true)
}

fn read(
    root: Node<'_>,
    source: &[u8],
    lang: LangId,
    is_wanted: &dyn Fn(&str) -> bool,
    reads_values: bool,
) -> Option<Members> {
    if !is_supported(lang) {
        return None;
    }
    let mut reader = Reader::new(root, source, lang, is_wanted, reads_values);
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
    reads_values: bool,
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

/// `log!!`・`log!`・`(log)` の `log`。
fn unwrapped(object: Node<'_>) -> Option<Node<'_>> {
    let mut object = object;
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
    Some(object)
}

impl<'a, 't> Reader<'a, 't> {
    fn new(
        root: Node<'t>,
        source: &'a [u8],
        lang: LangId,
        is_wanted: &'a dyn Fn(&str) -> bool,
        reads_values: bool,
    ) -> Self {
        Self {
            root,
            source,
            lang,
            is_wanted,
            reads_values,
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
        }
    }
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
        if let Some(callee) = syntax::callee(self.lang, node, ancestors, self.source)
            && node.kind() != "object_creation_expression"
            && let Some(name) = self.wanted(callee.name)
        {
            self.call(node, &callee, name, ancestors);
        }
        if self.lang == LangId::Swift
            && !self.reads_values
            && node.kind() == "call_expression"
            && let Some((at, case)) = swift::closure_case(node, ancestors, self.source)
            && (self.is_wanted)(&case.name)
            && self.resolve(&case.ty).as_ref() == Some(&case.ty)
        {
            self.found.swift_cases.push((at, case));
        }
        if self.reads_values {
            for (name, object) in accesses(self.lang, node, ancestors, self.source) {
                if let Some(wanted) = self.wanted_value(name) {
                    let is_constant = node.kind() == "class_constant_access_expression";
                    self.access(name, (wanted, is_constant), object);
                }
            }
        }
    }

    /// 探す名前の、値としての利用か。
    fn wanted_value(&self, name: Node<'_>) -> Option<String> {
        let name = normalize_identifier(self.lang, spelling(self.lang, name, self.source));
        (self.is_wanted)(&name).then(|| name.into_owned())
    }

    fn access(&mut self, at: Node<'t>, (name, is_constant): (String, bool), object: Object<'t>) {
        let outers = self.outers();
        let receiver = match object {
            Object::Value(object) => self.receiver(object, &outers),
            Object::Type { name, is_static } => self.resolve(&name).map(|ty| match is_static {
                true => Receiver::Named(ty),
                false => Receiver::Value(Value {
                    ty,
                    is_exact: false,
                }),
            }),
            Object::Bare => match self.inherited(at, &outers) {
                Some(receiver) => receiver,
                None => return,
            },
            Object::Unknown => None,
        };
        let accessed = Accessed {
            name,
            receiver,
            is_constant,
        };
        self.found.accessed.insert(at.start_position(), accessed);
    }

    /// 受け手を書かない名前 `at` が、囲む型の継承したメンバーを指すなら、その型。外側の `None` は、
    /// このファイルに宣言のある名前。
    fn inherited(&mut self, at: Node<'t>, outers: &[Outer<'t>]) -> Option<Option<Receiver>> {
        let name = spelling(self.lang, at, self.source).to_owned();
        for outer in outers {
            if let Some(function) = outer.function {
                let table = self.table(function, Extent::Function);
                if table.get(&name, at.start_byte()).is_some() {
                    return None;
                }
            }
            if outer.node == self.root {
                let table = self.table(self.root, Extent::File);
                return table.get(&name, at.start_byte()).is_none().then_some(None);
            }
            let table = self.table(outer.node, Extent::Members);
            if table.get(&name, at.start_byte()).is_some() {
                return None;
            }
            if outer.is_open {
                let ty = outer.name.as_ref().filter(|_| !self.is_rebound());
                let ty = ty.map(|ty| type_key(self.lang, ty));
                return Some(ty.map(|ty| {
                    Receiver::Value(Value {
                        ty,
                        is_exact: false,
                    })
                }));
            }
        }
        None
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
        let found = self.known_receiver(object, outers);
        if found.is_some() || !self.reads_values {
            return found;
        }
        self.likely_type(object, outers)
            .or_else(|| self.path(object, outers))
    }

    /// `Color` か `shop.Color` のように、型の名前の書き方をした受け手。
    fn likely_type(&mut self, object: Node<'t>, outers: &[Outer<'t>]) -> Option<Receiver> {
        let mut parts = vec![];
        let mut open = vec![object];
        while let Some(node) = open.pop() {
            match node.kind() {
                "constant" | "identifier" | "simple_identifier" | "property_identifier" => {
                    parts.push(node);
                }
                "field_access"
                | "member_access_expression"
                | "member_expression"
                | "navigation_expression"
                | "navigation_suffix" => {
                    open.extend(children(node).into_iter().rev());
                }
                _ => return None,
            }
        }
        let (first, last) = (*parts.first()?, *parts.last()?);
        let name = self.text(last).to_owned();
        // 最初の名前がこのファイルの変数なら、値の経路。
        let own = self.inherited(first, outers)?;
        if !name.starts_with(char::is_uppercase) {
            return None;
        }
        // `Rate.percent` の `Rate` は、継承したプロパティかもしれない。
        if parts.len() == 1
            && has_written_types(self.lang)
            && let Some(Receiver::Value(own)) = own
        {
            return Some(Receiver::Path(Path {
                ty: own.ty,
                steps: vec![name],
                is_bare: true,
            }));
        }
        self.resolve(&name).map(Receiver::Likely)
    }

    fn known_receiver(&mut self, object: Node<'t>, outers: &[Outer<'t>]) -> Option<Receiver> {
        let object = unwrapped(object)?;
        if let Some(value) = value_of(self.lang, object, self.source) {
            // PHP の変数は `$` で始まるので、型の名前と重ならない。
            let may_be_variable = value.is_exact && self.lang != LangId::Php;
            if may_be_variable && self.is_variable(&value.ty, object, outers) {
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
            "constant" | "identifier" | "name" | "simple_identifier" | "type_identifier"
            | "variable_name" => self.named(object, outers),
            // `Shop::Rate`・`\\Shop\\Rate`
            "qualified_name" | "scope_resolution" => {
                let name = object
                    .child_by_field_name("name")
                    .or_else(|| child_of(object, &["name"]))?;
                self.resolve(self.text(name)).map(Receiver::Named)
            }
            // `parent::MAX`
            "relative_scope" | "super" if self.reads_values => {
                let ty = self.own_type(outers)?;
                self.value(
                    Value {
                        ty,
                        is_exact: false,
                    },
                    outers,
                )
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
        let list_of = |ty: Node<'t>| child_of(ty, &["field_declaration_list"]);
        let mut open: Vec<(String, Node<'t>)> = Vec::new();
        let _: ControlFlow<()> = walk_preorder(self.root, Children::Named, |node, _| {
            if node.kind() != "type_spec" {
                return ControlFlow::Continue(Walk::Descend);
            }
            let name = node.child_by_field_name("name");
            let list = node.child_by_field_name("type").and_then(list_of);
            if let Some((name, list)) = name.zip(list) {
                open.push((self.text(name).to_owned(), list));
            }
            ControlFlow::Continue(Walk::Skip)
        });
        while let Some((owner, list)) = open.pop() {
            let mut fields = HashMap::new();
            for field in children(list) {
                let ty = field.child_by_field_name("type");
                let mut cursor = field.walk();
                let names = field.children_by_field_name("name", &mut cursor);
                let mut names: Vec<_> = names.map(|name| self.text(name).to_owned()).collect();
                // 名前の無い構造体は、最初のフィールドの名前で呼ぶ。
                let inline = ty
                    .filter(|ty| ty.kind() == "struct_type")
                    .and_then(list_of)
                    .zip(names.first());
                let ty = match inline {
                    Some((list, name)) => {
                        let ty = format!("{owner}.{name}");
                        open.push((ty.clone(), list));
                        Some(ty)
                    }
                    None => ty.and_then(|ty| type_name(self.lang, ty, self.source)),
                };
                // 埋め込んだ型は、型の名前がフィールドの名前になる。
                if names.is_empty() {
                    names.extend(ty.clone());
                }
                let value = ty.map(|ty| Value {
                    ty,
                    is_exact: false,
                });
                fields.extend(names.into_iter().map(|name| (name, value.clone())));
            }
            found.insert(owner, fields);
        }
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
