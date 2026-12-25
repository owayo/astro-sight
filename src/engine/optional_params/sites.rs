//! 参照のあるファイルでの、関数の名前の使い方。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::{Node, Point};

use super::outline::Outline;
use super::{Children, ExtendedFunctions, Walk, is_supported, walk_preorder};
use crate::language::{LangId, normalize_identifier};

/// 実引数をそのまま並べた、直接の呼び出し。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Call {
    /// 位置か名前で渡した実引数の数。
    pub(super) arguments: usize,
    /// 名前を付けた実引数がある (Ruby)。
    pub(super) has_keywords: bool,
}

/// 同じ名前の関数の宣言。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Definition {
    pub(super) at: Point,
    /// 囲む型の名前。
    pub(super) owner: Option<String>,
    /// 別の型のメソッドの代わりになる宣言。インターフェースの要件か、`override` を付けたもの。
    pub(super) replaces: bool,
}

/// 1 つのファイルでの、探す名前の使い方。
#[derive(Default)]
pub(crate) struct Sites {
    pub(super) calls: HashMap<Point, Call>,
    /// 決まった数の引数を渡す標準のメソッドに、関数を渡した位置と、その数 (JavaScript・TypeScript)。
    pub(super) callbacks: HashMap<Point, usize>,
    /// 関数を呼びも渡しもしない位置 (`nameof(Convert)`)。
    pub(super) harmless: HashSet<Point>,
    pub(super) definitions: HashMap<String, Vec<Definition>>,
}

impl Sites {
    /// `at` の `name` が、変更の届かない使い方か。
    pub(crate) fn is_unaffected(
        &self,
        functions: &ExtendedFunctions,
        name: &str,
        at: Point,
    ) -> bool {
        self.harmless.contains(&at)
            || functions
                .get(name)
                .zip(self.calls.get(&at))
                .is_some_and(|(extended, call)| extended.accepts(call))
    }

    /// `at` の `name` を受け取った標準のメソッドが、足した引数に値を渡すか。
    pub(crate) fn reaches_added_parameters(
        &self,
        functions: &ExtendedFunctions,
        name: &str,
        at: Point,
    ) -> bool {
        functions
            .get(name)
            .zip(self.callbacks.get(&at))
            .is_some_and(|(extended, passed)| *passed > extended.before)
    }

    /// 変更した関数と多重定義になるか、その代わりになる `name` の宣言の位置。
    pub(crate) fn rivals<'a>(
        &'a self,
        functions: &'a ExtendedFunctions,
        name: &str,
    ) -> impl Iterator<Item = Point> + 'a {
        let extended = functions.get(name);
        let definitions = self.definitions.get(name).into_iter().flatten();
        definitions
            .filter(move |other| extended.is_some_and(|extended| extended.competes_with(other)))
            .map(|definition| definition.at)
    }
}

/// `root` のファイルで `is_wanted` の名前の使い方を読む。構文エラーがあれば、何も言い切らない。
pub(crate) fn read(
    root: Node<'_>,
    source: &[u8],
    lang: LangId,
    is_wanted: &dyn Fn(&str) -> bool,
) -> Sites {
    let mut reader = Reader {
        source,
        lang,
        is_wanted,
        found: Sites::default(),
    };
    if !is_supported(lang) || root.has_error() {
        return reader.found;
    }
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        reader.visit(node, &ancestors);
        ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    reader.found
}

struct Reader<'s, 'w> {
    source: &'s [u8],
    lang: LangId,
    is_wanted: &'w dyn Fn(&str) -> bool,
    found: Sites,
}

impl<'s> Reader<'s, '_> {
    fn text(&self, node: Node<'_>) -> &'s str {
        node.utf8_text(self.source).unwrap_or_default()
    }

    fn is_wanted(&self, name: Node<'_>) -> bool {
        (self.is_wanted)(&normalize_identifier(self.lang, self.text(name)))
    }

    fn visit(&mut self, node: Node<'_>, ancestors: &[Node<'_>]) {
        if definition_kinds(self.lang).contains(&node.kind()) {
            self.definition(node, ancestors);
        } else if node.kind() == call_kind(self.lang) {
            self.call(node, ancestors);
        } else {
            self.other(node, ancestors);
        }
    }

    fn definition(&mut self, node: Node<'_>, ancestors: &[Node<'_>]) {
        let Some(name) = declared_name(self.lang, node).filter(|name| self.is_wanted(*name)) else {
            return;
        };
        let is_requirement = is_requirement(ancestors);
        let definition = Definition {
            at: name.start_position(),
            owner: owner(self.lang, ancestors, self.source),
            replaces: is_requirement
                || modifiers(node)
                    .iter()
                    .any(|modifier| self.text(*modifier) == "override"),
        };
        let name = normalize_identifier(self.lang, self.text(name)).into_owned();
        self.found
            .definitions
            .entry(name)
            .or_default()
            .push(definition);
    }

    fn call(&mut self, call: Node<'_>, ancestors: &[Node<'_>]) {
        let Some(name) = callee(self.lang, call) else {
            return;
        };
        if matches!(
            self.lang,
            LangId::Javascript | LangId::Typescript | LangId::Tsx
        ) {
            self.callback(call, name);
        }
        if self.lang == LangId::CSharp && self.text(name) == "nameof" {
            for argument in arguments(call).unwrap_or_default() {
                if let Some(name) = argument.named_child(0).and_then(last_name)
                    && self.is_wanted(name)
                {
                    self.found.harmless.insert(name.start_position());
                }
            }
        }
        if !self.is_wanted(name) || !is_plain(self.lang, call, ancestors) {
            return;
        }
        let Some(arguments) = arguments(call) else {
            return;
        };
        let is_named = |argument: &&Node<'_>| argument.kind() == "pair";
        let named = arguments.iter().filter(is_named).count();
        // 名前を付けた実引数は、名前で渡す引数が無ければ、1 つのハッシュになる (Ruby)。
        let count = arguments.len() - named + usize::from(named > 0);
        let call = Call {
            arguments: if self.lang == LangId::Ruby {
                count
            } else {
                arguments.len()
            },
            has_keywords: self.lang == LangId::Ruby && named > 0,
        };
        self.found.calls.insert(name.start_position(), call);
    }

    /// `rows.map(convert)` のように、決まった数の引数を渡す標準のメソッドに関数を渡した。
    fn callback(&mut self, call: Node<'_>, method: Node<'_>) {
        if method.kind() != "property_identifier" {
            return;
        }
        let Some((position, passed)) = passed_arguments(self.text(method)) else {
            return;
        };
        let argument = arguments(call).and_then(|arguments| arguments.get(position).copied());
        if let Some(name) = argument.and_then(last_name)
            && self.is_wanted(name)
        {
            self.found.callbacks.insert(name.start_position(), passed);
        }
    }

    fn other(&mut self, node: Node<'_>, ancestors: &[Node<'_>]) {
        let Some(&parent) = ancestors.last() else {
            return;
        };
        let is_harmless = match (self.lang, node.kind()) {
            // 裸の名前は、変数か、引数の無い呼び出し。
            (LangId::Ruby, "identifier") => {
                let is_call = !matches!(
                    parent.kind(),
                    "alias" | "undef" | "call" | "method" | "singleton_method"
                );
                if is_call && self.is_wanted(node) {
                    let call = Call {
                        arguments: 0,
                        has_keywords: false,
                    };
                    self.found.calls.insert(node.start_position(), call);
                }
                return;
            }
            // `private :convert`
            (LangId::Ruby, "simple_symbol") => {
                let method = ancestors.iter().rev().nth(1);
                let method = method.and_then(|call| call.child_by_field_name("method"));
                let is_visibility = method.is_some_and(|method| {
                    matches!(
                        self.text(method),
                        "module_function"
                            | "private"
                            | "private_class_method"
                            | "protected"
                            | "public"
                            | "public_class_method"
                    )
                });
                let name = self.text(node).trim_start_matches(':');
                if is_visibility && (self.is_wanted)(name) {
                    // 出現の位置は、コロンの次。
                    let at = node.start_position();
                    let at = Point::new(at.row, at.column + 1);
                    self.found.harmless.insert(at);
                }
                return;
            }
            // `const { convert } = require('./rates');` の後の利用は、同じ名前で現れる。
            (
                LangId::Javascript | LangId::Typescript | LangId::Tsx,
                "shorthand_property_identifier_pattern",
            ) => true,
            (
                LangId::Javascript | LangId::Typescript | LangId::Tsx,
                "identifier" | "shorthand_property_identifier" | "property_identifier",
            ) => self.is_exported(node, parent, ancestors) || parent.kind() == "unary_expression",
            _ => false,
        };
        if is_harmless && self.is_wanted(node) {
            self.found.harmless.insert(node.start_position());
        }
    }

    /// `module.exports = { convert }` か `exports.convert = convert` か。
    fn is_exported(&self, name: Node<'_>, parent: Node<'_>, ancestors: &[Node<'_>]) -> bool {
        let is_exports = |node: Node<'_>| matches!(self.text(node), "module.exports" | "exports");
        let outer = ancestors.iter().rev().nth(1);
        match parent.kind() {
            "object" => outer.is_some_and(|assignment| {
                assignment.kind() == "assignment_expression"
                    && assignment
                        .child_by_field_name("left")
                        .is_some_and(is_exports)
            }),
            // 左の `exports.convert`。
            "member_expression" => {
                parent.child_by_field_name("object").is_some_and(is_exports)
                    && outer.is_some_and(|assignment| {
                        assignment.kind() == "assignment_expression"
                            && assignment.child_by_field_name("left") == Some(parent)
                    })
            }
            "assignment_expression" => parent.child_by_field_name("left").is_some_and(|left| {
                let property = left.child_by_field_name("property");
                left.child_by_field_name("object").is_some_and(is_exports)
                    && property.is_some_and(|property| self.text(property) == self.text(name))
            }),
            _ => false,
        }
    }
}

fn call_kind(lang: LangId) -> &'static str {
    match lang {
        LangId::Ruby => "call",
        LangId::CSharp => "invocation_expression",
        _ => "call_expression",
    }
}

/// 多重定義のある言語の、関数の宣言。
fn definition_kinds(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::Kotlin => &["function_declaration"],
        LangId::Swift => &["function_declaration", "protocol_function_declaration"],
        LangId::CSharp => &["method_declaration"],
        LangId::Cpp => &["function_definition", "declaration", "field_declaration"],
        _ => &[],
    }
}

fn declared_name(lang: LangId, declaration: Node<'_>) -> Option<Node<'_>> {
    match lang {
        LangId::Kotlin => {
            let mut cursor = declaration.walk();
            declaration
                .named_children(&mut cursor)
                .find(|child| child.kind() == "simple_identifier")
        }
        LangId::Cpp => {
            let mut declarator = declaration.child_by_field_name("declarator")?;
            let mut is_function = false;
            loop {
                is_function |= declarator.kind() == "function_declarator";
                if matches!(declarator.kind(), "identifier" | "field_identifier") {
                    return is_function.then_some(declarator);
                }
                declarator = declarator
                    .child_by_field_name("declarator")
                    .or_else(|| declarator.child_by_field_name("name"))
                    .or_else(|| declarator.named_child(0))?;
            }
        }
        _ => declaration.child_by_field_name("name"),
    }
}

/// 呼び出し `call` の、関数の名前。
fn callee(lang: LangId, call: Node<'_>) -> Option<Node<'_>> {
    let function = match lang {
        LangId::Ruby => call.child_by_field_name("method")?,
        LangId::Kotlin | LangId::Swift => call.named_child(0)?,
        _ => call.child_by_field_name("function")?,
    };
    last_name(function)
}

/// `a.b.convert` の `convert`。関数の名前で終わらなければ `None`。
fn last_name(expression: Node<'_>) -> Option<Node<'_>> {
    let mut node = expression;
    loop {
        node = match node.kind() {
            "identifier" | "simple_identifier" | "field_identifier" | "property_identifier" => {
                return Some(node);
            }
            "member_expression" => node.child_by_field_name("property")?,
            "navigation_expression" => last_child(node)?,
            "navigation_suffix" => last_child(node)?,
            "member_access_expression"
            | "member_binding_expression"
            | "qualified_identifier"
            | "template_function" => node.child_by_field_name("name")?,
            "conditional_access_expression" => last_child(node)?,
            "generic_name" => node.named_child(0)?,
            "field_expression" => node.child_by_field_name("field")?,
            _ => return None,
        };
    }
}

fn last_child(node: Node<'_>) -> Option<Node<'_>> {
    named_children(node).last().copied()
}

/// 呼び出しの実引数。末尾のラムダ・展開・値の無いラベルがあれば `None`。
fn arguments(call: Node<'_>) -> Option<Vec<Node<'_>>> {
    let suffix = named_children(call)
        .into_iter()
        .find(|child| child.kind() == "call_suffix");
    let list = match suffix {
        Some(suffix) => {
            let parts = named_children(suffix);
            let is_plain =
                |part: &Node<'_>| matches!(part.kind(), "type_arguments" | "value_arguments");
            if !parts.iter().all(is_plain) {
                return None;
            }
            parts
                .into_iter()
                .find(|part| part.kind() == "value_arguments")?
        }
        None => match call.child_by_field_name("arguments") {
            Some(list) => list,
            // `row.convert` (Ruby)
            None => return Some(Vec::new()),
        },
    };
    let is_list = matches!(
        list.kind(),
        "arguments" | "argument_list" | "value_arguments"
    );
    let arguments = named_children(list);
    let is_spread = |argument: &Node<'_>| {
        matches!(
            argument.kind(),
            "spread_element"
                | "splat_argument"
                | "hash_splat_argument"
                | "forward_argument"
                | "parameter_pack_expansion"
        ) || argument.kind() == "value_argument"
            && (named_children(*argument)
                .iter()
                .any(|part| part.kind() == "spread_expression")
                // Swift の `convert(_:rate:)` は、関数の名前。
                || argument.child_by_field_name("reference_specifier").is_some())
    };
    let is_block = |argument: &Node<'_>| argument.kind() == "block_argument";
    (is_list && !arguments.iter().any(is_spread)).then(|| {
        let mut arguments = arguments;
        arguments.retain(|argument| !is_block(argument));
        arguments
    })
}

/// 省略した引数を書けない場所と、末尾のラムダのある呼び出しを除く。
fn is_plain(lang: LangId, call: Node<'_>, ancestors: &[Node<'_>]) -> bool {
    match lang {
        // `convert(1) { … }` は、`convert(1)` の呼び出しをもう 1 つの呼び出しが囲む。
        LangId::Kotlin => !ancestors.last().is_some_and(|outer| {
            outer.kind() == "call_expression" && outer.named_child(0) == Some(call)
        }),
        // 式木になるラムダとクエリ式では、省略した引数がエラーになる (CS0854)。
        LangId::CSharp => !ancestors.iter().any(|outer| match outer.kind() {
            "query_expression" => true,
            "lambda_expression" => outer
                .child_by_field_name("body")
                .is_none_or(|body| body.kind() != "block"),
            _ => false,
        }),
        _ => true,
    }
}

/// 関数を受け取る標準のメソッドの、関数を渡す位置と、その関数に渡る引数の数。
fn passed_arguments(method: &str) -> Option<(usize, usize)> {
    match method {
        "every" | "filter" | "find" | "findIndex" | "findLast" | "findLastIndex" | "flatMap"
        | "forEach" | "map" | "some" => Some((0, 3)),
        "reduce" | "reduceRight" => Some((0, 4)),
        "sort" | "toSorted" => Some((0, 2)),
        "from" => Some((1, 2)),
        "replace" | "replaceAll" => Some((1, 3)),
        _ => None,
    }
}

/// 型の宣言か。中に書いた関数は、その型のメンバーになる。
fn is_type(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "class_declaration"
            | "interface_declaration"
            | "object_declaration"
            | "protocol_declaration"
            | "record_declaration"
            | "struct_declaration"
    )
}

/// 囲む型の名前。
pub(super) fn owner(lang: LangId, ancestors: &[Node<'_>], source: &[u8]) -> Option<String> {
    let ty = ancestors.iter().rev().find(|node| is_type(**node))?;
    let name = ty.child_by_field_name("name").or_else(|| {
        named_children(*ty)
            .into_iter()
            .find(|child| child.kind() == "type_identifier")
    })?;
    let name = name.utf8_text(source).ok()?;
    // `extension Shop.Rates<Int>`
    let name = name.split('<').next().unwrap_or(name);
    let name = name.rsplit('.').next().unwrap_or(name).trim();
    Some(normalize_identifier(lang, name).into_owned())
}

/// インターフェースかプロトコルの要件か。
fn is_requirement(ancestors: &[Node<'_>]) -> bool {
    let ty = ancestors.iter().rev().find(|node| is_type(**node));
    ty.is_some_and(|ty| {
        matches!(ty.kind(), "interface_declaration" | "protocol_declaration")
            || ty.child(0).is_some_and(|first| first.kind() == "interface")
            || children(*ty)
                .iter()
                .any(|child| child.kind() == "interface")
    })
}

/// 別の宣言が代わりになりうるか、呼び出し方の決まりがほかと違う宣言か。
pub(super) fn is_replaceable(
    lang: LangId,
    outline: &Outline<'_>,
    ancestors: &[Node<'_>],
    source: &[u8],
) -> bool {
    let has = |words: &[&str]| outline.before.iter().any(|token| words.contains(token));
    match lang {
        LangId::Kotlin => {
            is_requirement(ancestors)
                || has(&[
                    "abstract", "actual", "expect", "external", "infix", "open", "operator",
                    "override",
                ])
        }
        LangId::Swift => is_requirement(ancestors) || has(&["dynamic", "override", "@objc"]),
        LangId::CSharp => {
            let ty = ancestors.iter().rev().find(|node| is_type(**node));
            let is_partial = ty.is_some_and(|ty| {
                modifiers(*ty)
                    .iter()
                    .any(|modifier| modifier.utf8_text(source) == Ok("partial"))
            });
            is_partial
                || is_requirement(ancestors)
                || has(&["abstract", "extern", "override", "partial", "virtual"])
                // 拡張メソッドは、別のクラスの同じ名前と並ぶ。
                || outline.starts_with_parameter("this")
        }
        LangId::Cpp => {
            has(&["operator", "virtual"])
                || outline
                    .after
                    .iter()
                    .any(|token| matches!(*token, "final" | "override"))
                || ancestors
                    .iter()
                    .any(|outer| outer.kind() == "linkage_specification")
        }
        _ => false,
    }
}

/// 宣言に付けた修飾子。
fn modifiers(declaration: Node<'_>) -> Vec<Node<'_>> {
    named_children(declaration)
        .into_iter()
        .flat_map(|child| match child.kind() {
            "modifiers" => named_children(child),
            "modifier" => vec![child],
            _ => Vec::new(),
        })
        .collect()
}

fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.children(&mut cursor).collect()
}

fn named_children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .collect()
}
