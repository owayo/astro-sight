//! ファイル 1 つの、探す名前の関数の宣言・呼び出し・取り込みを、1 回の走査で読む。

use std::collections::{HashMap, HashSet};
use std::ops::{ControlFlow, Range, RangeInclusive};

use tree_sitter::{Node, Point};

use super::super::constructors::{Arguments, Contract, arguments, parameters};
use super::imports::{self, Import};
use super::syntax::{self, Callee, Receiver, TypeName};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::{LangId, normalize_identifier};

/// 関数かメソッドの宣言。関数の中に書いたものは含めない。
pub(super) struct Function {
    pub(super) name: String,
    /// 囲む型の経路。型に属さない関数では空。
    pub(super) owner: Vec<String>,
    /// 引数の並び。読み取れないか、装飾などで呼び方が変わりうれば `None`。
    pub(super) contract: Option<Contract>,
    /// 型の名前だけで呼べるか。
    pub(super) is_static: bool,
    /// 宣言の始まりから、引数の並びの終わりまで。
    pub(super) rows: RangeInclusive<usize>,
    /// 宣言の始まり。
    pub(super) start: Point,
}

/// 呼び出しの、関数の指し方。
pub(super) enum Target {
    /// 修飾の無い名前。
    Bare,
    /// `self` や `this` のメンバー。持つ型の経路。
    Own(Vec<String>),
    /// 名前で修飾した。型かモジュールの経路。
    Named(Vec<String>),
}

pub(super) struct Call {
    /// 探す名前。
    pub(super) name: String,
    /// 書いた名前。取り込みで別の名前を付けていれば、`name` と違う。
    pub(super) written: String,
    pub(super) target: Target,
    pub(super) arguments: Arguments,
    /// 名前の位置。
    pub(super) at: Point,
    /// 名前から引数の終わりまで。
    pub(super) bytes: Range<usize>,
    pub(super) rows: RangeInclusive<usize>,
    /// 囲む型の経路。
    pub(super) scope: Vec<String>,
}

/// 関数の本体。
pub(super) struct Body {
    pub(super) bytes: Range<usize>,
    pub(super) rows: RangeInclusive<usize>,
}

/// 型の宣言。
#[derive(Clone, Copy, Default)]
pub(super) struct Type {
    /// 基底か、ほかの所に書いた続きから、宣言に書いていないメンバーを受け取りうるか。
    pub(super) is_open: bool,
}

#[derive(Default)]
pub(super) struct Scan {
    pub(super) functions: Vec<Function>,
    pub(super) calls: Vec<Call>,
    pub(super) types: HashMap<Vec<String>, Type>,
    /// 変数や引数か、関数の中の関数にも付けた名前。
    pub(super) bound: HashSet<String>,
    /// 値を入れ直した属性の名前 (`self.convert = ...`)。
    pub(super) replaced: HashSet<String>,
    pub(super) imports: Vec<Import>,
    pub(super) bodies: Vec<Body>,
}

impl Scan {
    /// 構文エラーのあるファイルでは、名前の役割を読み違えうるので `None`。
    pub(super) fn read(
        root: Node<'_>,
        source: &[u8],
        lang: LangId,
        is_wanted: &dyn Fn(&str) -> bool,
    ) -> Option<Self> {
        if root.has_error() {
            return None;
        }
        let mut reader = Reader {
            source,
            lang,
            is_wanted,
            found: Self::default(),
            aliases: HashMap::new(),
            frames: Vec::new(),
            conditions: 0,
        };
        let mut ancestors: Vec<Node<'_>> = Vec::new();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
            ancestors.truncate(depth);
            while reader.frames.last().is_some_and(|(at, _)| *at >= depth) {
                reader.frames.pop();
            }
            let walk = reader.visit(node, &ancestors);
            ancestors.push(node);
            ControlFlow::Continue(walk)
        });
        Some(reader.found)
    }

    /// `owner` の型に書いた `name` の宣言。
    pub(super) fn functions_of<'a>(
        &'a self,
        owner: &'a [String],
        name: &'a str,
    ) -> impl Iterator<Item = &'a Function> {
        let functions = self.functions.iter();
        functions.filter(move |function| function.owner == owner && function.name == name)
    }

    /// `bytes` の呼び出しの、渡した関数の本体を除いた行のどれかを、`is_changed` が変えた行とするか。
    pub(super) fn touches(
        &self,
        bytes: &Range<usize>,
        rows: &RangeInclusive<usize>,
        is_changed: impl Fn(usize) -> bool,
    ) -> bool {
        let is_passed =
            |body: &&Body| bytes.start < body.bytes.start && body.bytes.end <= bytes.end;
        let passed: Vec<&Body> = self.bodies.iter().filter(is_passed).collect();
        let is_inside = |row: usize| {
            let mut bodies = passed.iter();
            bodies.any(|body| *body.rows.start() < row && row < *body.rows.end())
        };
        let mut rows = rows.clone();
        rows.any(|row| is_changed(row) && !is_inside(row))
    }
}

/// 走査中に開いている範囲。
enum Frame {
    /// 型の宣言。名前で指せない型と、名前空間は `None`。
    Type(Option<Vec<String>>),
    Function {
        /// 自分自身を指す名前 (Python の `self`、Go のレシーバー) と、宣言に書いた型の名前。
        receiver: Option<(String, Option<String>)>,
        /// 型の本体に直に書いたメソッドか。
        is_member: bool,
        /// `this` を外側から引き継ぐか (JavaScript のアロー関数)。
        keeps_this: bool,
        /// 呼び出し方で、修飾の無い名前の指す先が変わるか (Kotlin のラムダ)。
        rebinds: bool,
    },
    /// 条件が合うときだけコンパイルする範囲。
    Conditional,
}

struct Reader<'s, 'w> {
    source: &'s [u8],
    lang: LangId,
    is_wanted: &'w dyn Fn(&str) -> bool,
    found: Scan,
    /// 取り込みで付けた別の名前 → 探す名前。
    aliases: HashMap<String, String>,
    frames: Vec<(usize, Frame)>,
    /// 開いている `#if` の数 (Swift)。
    conditions: usize,
}

impl<'s> Reader<'s, '_> {
    fn text(&self, node: Node<'_>) -> &'s str {
        node.utf8_text(self.source).unwrap_or_default()
    }

    /// 探す名前なら、その綴り。
    fn wanted(&self, node: Node<'_>) -> Option<String> {
        let name = match node.kind() {
            // `:convert` (Ruby)
            "simple_symbol" => self.text(node).trim_start_matches(':'),
            _ => self.text(node),
        };
        let name = normalize_identifier(self.lang, name);
        if let Some(name) = self.aliases.get(&*name) {
            return Some(name.clone());
        }
        (self.is_wanted)(&name).then(|| name.into_owned())
    }

    fn import(&mut self, imports: Vec<Import>) {
        for import in imports {
            if let Some(name) = &import.name
                && import.local != *name
                && (self.is_wanted)(name)
            {
                self.aliases.insert(import.local.clone(), name.clone());
            }
            self.found.imports.push(import);
        }
    }

    fn visit(&mut self, node: Node<'_>, ancestors: &[Node<'_>]) -> Walk {
        let (depth, kind) = (ancestors.len(), node.kind());
        let parent = ancestors.last().copied();
        if imports::is_statement(self.lang, kind) {
            self.import(imports::read(self.lang, node, self.source));
            return Walk::Skip;
        }
        if let Some(imports) = imports::binding(self.lang, node, self.source) {
            self.import(imports);
            return Walk::Skip;
        }
        if syntax::is_conditional(self.lang, node, parent) {
            self.frames.push((depth, Frame::Conditional));
        } else if kind == "directive" && self.lang == LangId::Swift {
            let text = self.text(node).trim_start();
            if text.starts_with("#if") {
                self.conditions += 1;
            } else if text.starts_with("#endif") {
                self.conditions = self.conditions.saturating_sub(1);
            }
        } else if let Some(ty) = syntax::type_name(self.lang, node, parent, self.source) {
            self.open_type(depth, ty);
        }
        if let Some(function) = syntax::function(self.lang, node, parent, self.source) {
            self.function(node, function, ancestors);
        }
        if syntax::is_function_scope(self.lang, kind) {
            self.open_function(depth, node, parent);
        }
        if let Some(callee) = syntax::callee(self.lang, node, ancestors, self.source) {
            self.call(node, callee, parent);
        }
        if let Some(name) = syntax::declared_name(self.lang, node, ancestors, self.source)
            && let Some(name) = self.wanted(name)
        {
            // クラスの本体に直に書いた代入は、メソッドを置き換える。
            let is_member = matches!(self.enclosing(), Some(Frame::Type(_)));
            let names = if is_member {
                &mut self.found.replaced
            } else {
                &mut self.found.bound
            };
            names.insert(name);
        }
        if let Some(name) = syntax::replaced_name(self.lang, node)
            && let Some(name) = self.wanted(name)
        {
            self.found.replaced.insert(name);
        }
        Walk::Descend
    }

    fn open_type(&mut self, depth: usize, ty: TypeName) {
        let path = ty.names.and_then(|names| {
            let mut path = self.scope()?;
            path.extend(names);
            Some(path)
        });
        if let Some(path) = path.clone()
            && self.enclosing_function().is_none()
        {
            let known = self.found.types.entry(path).or_default();
            known.is_open |= ty.is_open;
        }
        self.frames.push((depth, Frame::Type(path)));
    }

    /// 囲む型の経路。名前で指せない型の中では `None`。
    fn scope(&self) -> Option<Vec<String>> {
        let mut frames = self.frames.iter().rev();
        let ty = frames.find_map(|(_, frame)| match frame {
            Frame::Type(path) => Some(path.clone()),
            Frame::Function { .. } | Frame::Conditional => None,
        });
        ty.unwrap_or_else(|| Some(Vec::new()))
    }

    /// いちばん内側の、型か関数。
    fn enclosing(&self) -> Option<&Frame> {
        let mut frames = self.frames.iter().rev().map(|(_, frame)| frame);
        frames.find(|frame| !matches!(frame, Frame::Conditional))
    }

    fn enclosing_function(&self) -> Option<&Frame> {
        let mut frames = self.frames.iter().rev().map(|(_, frame)| frame);
        frames.find(|frame| matches!(frame, Frame::Function { .. }))
    }

    fn function(&mut self, node: Node<'_>, function: syntax::Function<'_>, ancestors: &[Node<'_>]) {
        let Some(name) = self.wanted(function.name) else {
            return;
        };
        let owner = match function.owner {
            // Go のメソッドは、型の外に書く。
            Some(owner) => Some(vec![owner]),
            None => self.scope(),
        };
        let Some(owner) = owner.filter(|_| self.enclosing_function().is_none()) else {
            self.found.bound.insert(name);
            return;
        };
        let is_plain = !syntax::is_wrapped(self.lang, node, ancestors, self.source);
        let mut contract = is_plain
            .then(|| parameters(self.lang, function.signature, self.source))
            .flatten();
        if function.takes_receiver
            && !owner.is_empty()
            && let Some(contract) = &mut contract
        {
            contract.drop_receiver();
        }
        self.found.functions.push(Function {
            name,
            owner,
            contract,
            is_static: function.is_static,
            rows: node.start_position().row..=syntax::end_of_header(function.signature),
            start: node.start_position(),
        });
    }

    fn open_function(&mut self, depth: usize, node: Node<'_>, parent: Option<Node<'_>>) {
        if let Some(body) = node.child_by_field_name("body") {
            self.found.bodies.push(Body {
                bytes: body.byte_range(),
                rows: body.start_position().row..=body.end_position().row,
            });
        }
        let is_member = matches!(self.enclosing(), Some(Frame::Type(_)))
            && syntax::is_member(self.lang, node, parent);
        self.frames.push((
            depth,
            Frame::Function {
                receiver: syntax::receiver_name(self.lang, node, self.source),
                is_member,
                keeps_this: node.kind() == "arrow_function",
                rebinds: self.lang == LangId::Kotlin && node.kind() == "lambda_literal",
            },
        ));
    }

    fn call(&mut self, node: Node<'_>, callee: Callee<'_>, outer: Option<Node<'_>>) {
        let Some(name) = self.wanted(callee.name) else {
            return;
        };
        let is_conditional = self.conditions > 0
            || self
                .frames
                .iter()
                .any(|(_, frame)| matches!(frame, Frame::Conditional));
        let Some(scope) = self.scope().filter(|_| !is_conditional) else {
            return;
        };
        let target = match callee.receiver {
            Receiver::None if self.may_rebind() => return,
            Receiver::None => Target::Bare,
            Receiver::Own => match self.own_type() {
                Some(owner) => Target::Own(owner),
                None => return,
            },
            Receiver::Named(path) => match self.named_receiver(&path) {
                Some(owner) => Target::Own(owner),
                None => Target::Named(path),
            },
            Receiver::Unknown => return,
        };
        let end = node.end_position();
        self.found.calls.push(Call {
            name,
            written: self.text(callee.name).to_owned(),
            target,
            arguments: arguments(self.lang, node, outer, self.source),
            at: callee.name.start_position(),
            bytes: callee.name.start_byte()..node.end_byte(),
            rows: callee.name.start_position().row..=end.row,
            scope,
        });
    }

    /// 修飾の無い名前が、渡した先の決める `this` のメンバーを指しうるか。
    fn may_rebind(&self) -> bool {
        self.frames
            .iter()
            .any(|(_, frame)| matches!(frame, Frame::Function { rebinds: true, .. }))
    }

    /// `this` の型。
    fn own_type(&self) -> Option<Vec<String>> {
        for (_, frame) in self.frames.iter().rev() {
            match frame {
                Frame::Type(path) => return path.clone(),
                Frame::Function { rebinds: true, .. } => return None,
                // JavaScript の `function` は、`this` を外側から引き継がない。
                Frame::Function {
                    is_member,
                    keeps_this,
                    ..
                } if syntax::is_js(self.lang) && !is_member && !keeps_this => return None,
                Frame::Function { .. } | Frame::Conditional => {}
            }
        }
        None
    }

    /// `path` が、囲むメソッドの受け手の名前なら、その型。
    fn named_receiver(&self, path: &[String]) -> Option<Vec<String>> {
        let [name] = path else {
            return None;
        };
        for (_, frame) in self.frames.iter().rev() {
            match frame {
                Frame::Type(_) => return None,
                Frame::Function {
                    receiver: Some((receiver, ty)),
                    is_member,
                    ..
                } if receiver == name => {
                    return match ty {
                        Some(ty) => Some(vec![ty.clone()]),
                        None if *is_member => self.scope(),
                        None => None,
                    };
                }
                Frame::Function { .. } | Frame::Conditional => {}
            }
        }
        None
    }
}
