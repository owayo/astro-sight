//! 見出しの構文木から、契約にあたる字句の列を取り出す。
//!
//! 空白・コメント・末尾のカンマと、呼び出す側に見えないものだけを外す。残りはノードの入れ子ごと並べるので、
//! 字句の並びが同じでも組み立ての違う式は区別できる。読み取れない形は `failed` にして、比べない。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use crate::engine::js_binding_pattern::visit_pattern_bindings;
use crate::engine::js_string;
use crate::language::LangId;

use super::annotations::{self, Effect};
use super::rules::{Names, Rules, is_default_modifier};

/// 契約の字句。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Token<'a> {
    Open(&'a str),
    Close,
    Text(Cow<'a, str>),
    /// 何番目の引数を指すか。引数の名前だけの変更を、同じ列にする。
    Parameter(usize),
}

/// これから並べるもの。構文木を再帰で辿らないよう、スタックに積む。
enum Step<'a> {
    Node(Node<'a>),
    Token(Token<'a>),
}

type Steps<'a> = Vec<Step<'a>>;

fn text_step<'a>(text: impl Into<Cow<'a, str>>) -> Step<'a> {
    Step::Token(Token::Text(text.into()))
}

fn open(kind: &str) -> Step<'_> {
    Step::Token(Token::Open(kind))
}

const CLOSE: Step<'static> = Step::Token(Token::Close);

/// 宣言の子を、どこまで並べるか。
#[derive(Clone, Copy)]
pub(super) enum Until<'a> {
    /// 本体の前まで。本体の無い宣言は最後まで。
    Body(Option<Node<'a>>),
    /// この子か、波括弧の前まで (囲む宣言の見出し)。
    Child(Node<'a>),
}

pub(super) fn is_comment(node: Node<'_>) -> bool {
    node.is_extra() && node.kind().contains("comment")
}

/// 中の空白まで意味を持つノードか。
pub(crate) fn is_literal(kind: &str) -> bool {
    ["string", "char", "heredoc", "symbol"]
        .iter()
        .any(|part| kind.contains(part))
        || matches!(
            kind,
            "regex" | "regex_literal" | "rune_literal" | "nowdoc" | "template_literal_type"
        )
}

/// 宣言や import が束縛しうる名前の綴りか。
pub(super) fn as_name(text: &str) -> Option<&str> {
    let name = text.trim_start_matches([':', '$', '@', '\\', '#']);
    let mut chars = name.chars();
    (chars
        .next()
        .is_some_and(|first| first == '_' || first.is_alphabetic())
        && chars.all(|c| c == '_' || c == '$' || c.is_alphanumeric()))
    .then_some(name)
}

/// C と C++ の宣言子を内側へ 1 段たどる。
fn inner_declarator(node: Node<'_>) -> Option<Node<'_>> {
    if let Some(inner) = node.child_by_field_name("declarator") {
        return Some(inner);
    }
    if !matches!(
        node.kind(),
        "reference_declarator" | "parenthesized_declarator" | "variadic_declarator"
    ) {
        return None;
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .last()
}

/// C と C++ の関数の、名前と引数を直に持つ宣言子。
fn function_declarator(definition: Node<'_>) -> Option<Node<'_>> {
    let mut innermost = None;
    let mut current = definition.child_by_field_name("declarator");
    while let Some(node) = current {
        if node.kind() == "function_declarator" {
            innermost = Some(node);
        }
        current = inner_declarator(node);
    }
    innermost
}

/// 宣言した名前のノード。
pub(crate) fn declared_name(lang: LangId, declaration: Node<'_>) -> Option<Node<'_>> {
    match lang {
        LangId::C | LangId::Cpp => {
            let mut name = function_declarator(declaration)?.child_by_field_name("declarator")?;
            while name.kind() == "qualified_identifier" {
                name = name.child_by_field_name("name")?;
            }
            Some(name)
        }
        LangId::Kotlin => {
            let mut cursor = declaration.walk();
            declaration
                .named_children(&mut cursor)
                .find(|child| child.kind() == "simple_identifier")
        }
        // `convert = lambda value: value`
        LangId::Python if declaration.kind() == "assignment" => {
            declaration.child_by_field_name("left")
        }
        LangId::Javascript if declaration.kind() == "field_definition" => {
            declaration.child_by_field_name("property")
        }
        _ => declaration.child_by_field_name("name"),
    }
}

/// 戻り値の型を書かず、本体から決めるか。型の無い言語の戻り値は、もともと契約に現れない。
pub(super) fn infers_return_type(
    lang: LangId,
    declaration: Node<'_>,
    function: Node<'_>,
    body: Node<'_>,
    source: &[u8],
) -> bool {
    let has_child = |node: Node<'_>, kind: &str| {
        let mut cursor = node.walk();
        node.children(&mut cursor).any(|child| child.kind() == kind)
    };
    match lang {
        LangId::Typescript | LangId::Tsx => {
            function.child_by_field_name("return_type").is_none()
                && (declaration == function || declaration.child_by_field_name("type").is_none())
                && !has_child(function, "set")
                && declared_name(lang, declaration)
                    .is_none_or(|name| name.utf8_text(source) != Ok("constructor"))
        }
        LangId::Kotlin => {
            body.child(0).is_some_and(|first| first.kind() == "=") && !has_child(function, ":")
        }
        LangId::Cpp | LangId::C => {
            function
                .child_by_field_name("type")
                .is_some_and(|ty| ty.kind() == "placeholder_type_specifier")
                && !function_declarator(function)
                    .is_some_and(|declarator| has_child(declarator, "trailing_return_type"))
        }
        // エラーの種類を書かない `!T` と、型を返す関数。
        LangId::Zig => function.child_by_field_name("type").is_some_and(|ty| {
            ty.utf8_text(source) == Ok("type")
                || (ty.kind() == "error_union_type" && ty.child_by_field_name("error").is_none())
        }),
        LangId::Rust
        | LangId::Python
        | LangId::Javascript
        | LangId::Go
        | LangId::Php
        | LangId::Java
        | LangId::Swift
        | LangId::CSharp
        | LangId::Bash
        | LangId::Ruby
        | LangId::Xojo => false,
    }
}

/// 宣言 1 つの字句を集める。
pub(super) struct Header<'a, 'r> {
    lang: LangId,
    rules: &'r Rules,
    source: &'a [u8],
    /// PHP の名前空間の中か。
    namespaced: bool,
    tokens: Vec<Token<'a>>,
    /// 見出しに現れた名前。
    pub(super) names: Vec<&'a str>,
    /// 標準のものとみなした注釈の名前。
    pub(super) assumed: Vec<&'static str>,
    /// 呼び出す側の警告を止める注釈の名前。字句には出さない。
    pub(super) quiets: Vec<&'static str>,
    /// 見出しの引数のノード。
    parameters: HashSet<usize>,
    /// 引数の名前を宣言するノード。字句には出さない。
    bindings: HashSet<usize>,
    references: HashMap<&'a str, usize>,
    /// 字句に出さない分割代入が束縛する名前。
    hidden: HashSet<&'a str>,
    own_name: Option<usize>,
    names_are_contract: bool,
    pub(super) failed: bool,
}

impl<'a, 'r> Header<'a, 'r> {
    pub(super) fn new(lang: LangId, rules: &'r Rules, source: &'a [u8], namespaced: bool) -> Self {
        Self {
            lang,
            rules,
            source,
            namespaced,
            tokens: Vec::new(),
            names: Vec::new(),
            assumed: Vec::new(),
            quiets: Vec::new(),
            parameters: HashSet::new(),
            bindings: HashSet::new(),
            references: HashMap::new(),
            hidden: HashSet::new(),
            own_name: None,
            names_are_contract: rules.names == Names::Called,
            failed: false,
        }
    }

    pub(super) fn take_tokens(&mut self) -> Vec<Token<'a>> {
        std::mem::take(&mut self.tokens)
    }

    pub(super) fn append(&mut self, other: &mut Self) {
        self.tokens.append(&mut other.tokens);
        self.failed |= other.failed;
    }

    /// 旧新の本体が、引数の名前の違いを除いて同じか。
    pub(super) fn has_same_body(
        &mut self,
        body: Node<'a>,
        new: &mut Self,
        new_body: Node<'a>,
    ) -> bool {
        if self.references == new.references
            && self.source.get(body.byte_range()) == new.source.get(new_body.byte_range())
        {
            return true;
        }
        self.node(body);
        new.node(new_body);
        self.take_tokens() == new.take_tokens() && !self.failed && !new.failed
    }

    /// 関数の宣言の見出し。`declaration` は関数そのものか、関数を束縛する変数の宣言。
    /// `decorated` は、宣言の前に知らない注釈があるか。
    pub(super) fn declaration(
        &mut self,
        declaration: Node<'a>,
        function: Node<'a>,
        body: Option<Node<'a>>,
        owner: Option<Node<'a>>,
        (inferred, decorated): (bool, bool),
    ) {
        self.own_name = declared_name(self.lang, declaration).map(|name| name.id());
        self.names_are_contract |= decorated || self.has_unknown_annotation(function);
        self.bind_parameters(function, !inferred);
        let mut steps = Steps::new();
        // JS の通常の矢印関数フィールドとメソッドでは、受け手と引数の並びを同じ形で比べる。
        if self.lang == LangId::Javascript
            && declaration.kind() == "field_definition"
            && function.kind() == "arrow_function"
            && function.child_by_field_name("parameters").is_some()
            && !function
                .children(&mut function.walk())
                .any(|n| n.kind() == "async")
        {
            steps.push(open("method_definition"));
            for (child, field) in self.children(declaration) {
                if child != function && child.kind() != "=" {
                    self.child(child, field, &mut steps);
                }
            }
            for (child, field) in self.children(function) {
                if Some(child) != body && child.kind() != "=>" {
                    self.child(child, field, &mut steps);
                }
            }
            steps.push(CLOSE);
            self.run(steps);
            return;
        }
        let bound = declaration != function;
        if bound {
            steps.push(open(declaration.kind()));
            if matches!(
                declaration.kind(),
                "field_definition" | "public_field_definition"
            ) {
                // static や readonly もフィールドの契約に含める。
                self.parts(declaration, Until::Child(function), owner, &mut steps);
            } else {
                steps.extend(declared_name(self.lang, declaration).map(Step::Node));
                steps.extend(declaration.child_by_field_name("type").map(Step::Node));
            }
        }
        steps.push(open(function.kind()));
        if self.lang == LangId::Bash {
            self.shell_function(function, body, &mut steps);
        } else {
            self.parts(function, Until::Body(body), owner, &mut steps);
        }
        steps.push(CLOSE);
        if bound {
            steps.push(CLOSE);
        }
        self.run(steps);
    }

    /// 囲む宣言の見出しのうち、`child` より前の部分。
    pub(super) fn enclosing(&mut self, node: Node<'a>, child: Node<'a>) {
        let mut steps = vec![open(node.kind())];
        self.parts(node, Until::Child(child), None, &mut steps);
        self.run(steps);
    }

    /// 囲む並びの種別と、条件や名前の欄だけを並べる。
    pub(super) fn list(&mut self, node: Node<'a>) {
        let mut steps = vec![open(node.kind())];
        for field in ["name", "condition"] {
            steps.extend(node.child_by_field_name(field).map(Step::Node));
        }
        self.run(steps);
    }

    /// ノードをそのまま並べる。
    pub(super) fn node(&mut self, node: Node<'a>) {
        self.run(vec![Step::Node(node)]);
    }

    fn run(&mut self, steps: Steps<'a>) {
        let mut pending = steps;
        pending.reverse();
        let mut expanded = Steps::new();
        while let Some(step) = pending.pop() {
            match step {
                Step::Token(token) => self.tokens.push(token),
                Step::Node(node) => {
                    self.expand(node, &mut expanded);
                    pending.extend(expanded.drain(..).rev());
                }
            }
        }
    }

    fn text(&mut self, node: Node<'_>) -> &'a str {
        node.utf8_text(self.source).unwrap_or_else(|_| {
            self.failed = true;
            ""
        })
    }

    fn is_js(&self) -> bool {
        matches!(
            self.lang,
            LangId::Javascript | LangId::Typescript | LangId::Tsx
        )
    }

    /// 型や診断を変えるコメントか。TypeScript の `@internal` は、`stripInternal` で宣言ファイルから外す印になる。
    fn is_meaningful_comment(&self, comment: Node<'_>) -> bool {
        self.is_js()
            && comment.utf8_text(self.source).is_ok_and(|text| {
                text.contains("@internal")
                    || text.contains("@ts-")
                    // `/** @type {string} */` は、型として読まれる。
                    || (self.lang == LangId::Javascript
                        && text.starts_with("/**")
                        && text.contains('@'))
            })
    }

    /// コメントを除いた子と、その欄。閉じ括弧の前のカンマと、型のメンバーの区切りは落とす。
    fn children(&self, node: Node<'a>) -> Vec<(Node<'a>, Option<&'a str>)> {
        let mut all = Vec::new();
        let mut cursor = node.walk();
        if cursor.goto_first_child() {
            loop {
                let child = cursor.node();
                if !is_comment(child) || self.is_meaningful_comment(child) {
                    all.push((child, cursor.field_name()));
                }
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
        }
        let separated = matches!(node.kind(), "object_type" | "interface_body");
        let is_dropped = |index: usize| {
            let child = all[index].0;
            if child.is_named() || !matches!(child.kind(), "," | ";") {
                return false;
            }
            separated
                || (child.kind() == ","
                    && self.lang != LangId::Ruby
                    && index > 0
                    && all[index - 1].0.is_named()
                    && all.get(index + 1).is_some_and(|(next, _)| {
                        !next.is_named() && matches!(next.kind(), ")" | "]" | "}" | ">")
                    }))
        };
        (0..all.len())
            .filter(|&index| !is_dropped(index))
            .map(|index| all[index])
            .collect()
    }

    /// 子のどれにも入らない綴りがあるか。あれば、子だけを見ると変更を見落とす。
    fn has_loose_text(&self, node: Node<'_>) -> bool {
        let mut position = node.start_byte();
        let is_blank = |from: usize, to: usize| {
            self.source
                .get(from..to)
                .is_some_and(|gap| gap.iter().all(u8::is_ascii_whitespace))
        };
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if !is_blank(position, child.start_byte()) {
                return true;
            }
            position = child.end_byte();
        }
        !is_blank(position, node.end_byte())
    }

    fn expand(&mut self, node: Node<'a>, out: &mut Steps<'a>) {
        if node.is_error() || node.is_missing() {
            self.failed = true;
            return;
        }
        if self.parameters.contains(&node.id()) {
            return self.parameter(node, out);
        }
        if self.bindings.contains(&node.id()) {
            return;
        }
        match (self.lang, node.kind()) {
            // 折り返した union の先頭の `|` は、意味を変えない。
            (_, "union_type" | "intersection_type") if node.named_child_count() == 1 => {
                out.extend(node.named_child(0).map(Step::Node));
            }
            (LangId::Go, "parameter_list") => {
                out.push(open(node.kind()));
                self.go_parameters(node, out);
                out.push(CLOSE);
            }
            (LangId::Go, "type_parameter_declaration") => self.go_type_parameters(node, out),
            (LangId::Cpp, "virtual_specifier") if self.text(node) == "override" => {}
            (LangId::Ruby, "method_parameters") => {
                for (child, _) in self.children(node) {
                    if !matches!(child.kind(), "(" | ")") {
                        out.push(Step::Node(child));
                    }
                }
            }
            (_, "shorthand_property_identifier_pattern") => self.shorthand_binding(node, out),
            (_, "object_assignment_pattern") => self.shorthand_default(node, out),
            _ => self.plain(node, out),
        }
    }

    fn plain(&mut self, node: Node<'a>, out: &mut Steps<'a>) {
        if self.is_js() && node.kind() == "string" {
            let text = self.text(node);
            let value = js_string::quoted_contents(text).and_then(js_string::decoded);
            out.extend([
                open("string"),
                text_step(value.unwrap_or(text.into())),
                CLOSE,
            ]);
            return;
        }
        if node.child_count() == 0 || is_literal(node.kind()) || self.has_loose_text(node) {
            return self.leaf(node, out);
        }
        // 名前の無い引数 (`int *`) と、名前のある引数 (`int *a`) を同じ形にする。
        let kind = node.kind();
        out.push(open(kind.strip_prefix("abstract_").unwrap_or(kind)));
        for (child, field) in self.children(node) {
            self.child(child, field, out);
        }
        out.push(CLOSE);
    }

    fn child(&mut self, child: Node<'a>, field: Option<&'a str>, out: &mut Steps<'a>) {
        match (self.lang, field) {
            // `(int)` と `int`、名前付きの戻り値は同じ型。
            (LangId::Go, Some("result")) => {
                out.push(open("result"));
                if child.kind() == "parameter_list" {
                    self.go_parameters(child, out);
                } else {
                    out.extend([open("parameter_declaration"), Step::Node(child), CLOSE]);
                }
                out.push(CLOSE);
            }
            // `a => a` と `(a) => a`。
            (LangId::Javascript | LangId::Typescript | LangId::Tsx, Some("parameter")) => {
                out.extend([open("formal_parameters"), text_step("(")]);
                out.extend([Step::Node(child), text_step(")"), CLOSE]);
            }
            // メンバーの名前は、引数を指さない。
            (LangId::Zig, Some("member")) | (LangId::Ruby, Some("method")) => {
                let text = self.text(child);
                out.push(text_step(text));
            }
            _ => out.push(Step::Node(child)),
        }
    }

    fn leaf(&mut self, node: Node<'a>, out: &mut Steps<'a>) {
        let text = self.text(node);
        if Some(node.id()) == self.own_name {
            out.push(text_step(text));
            return;
        }
        let is_shorthand = node.kind() == "shorthand_property_identifier";
        if is_shorthand || self.rules.references.contains(&node.kind()) {
            // 外した分割代入の中の名前を使う既定値や型は、何を指すかを比べられない。
            self.failed |= self.hidden.contains(text);
            if let Some(&index) = self.references.get(text) {
                // `{ a }` は、引数を指すと同時にプロパティの名前にもなる。
                if is_shorthand {
                    out.push(text_step(text));
                }
                out.push(Step::Token(Token::Parameter(index)));
                return;
            }
        }
        if node.is_named() && !is_literal(node.kind()) {
            self.names.extend(as_name(text));
        }
        out.push(text_step(text));
    }

    /// 宣言の子を、知らない注釈・並べ替えた修飾子・残りの順に並べる。
    fn parts(
        &mut self,
        node: Node<'a>,
        until: Until<'a>,
        owner: Option<Node<'a>>,
        out: &mut Steps<'a>,
    ) {
        // 囲む宣言の注釈は、標準のものかを確かめないので、すべて残す。
        let is_enclosing = matches!(until, Until::Child(_));
        let mut unknown = Vec::new();
        let mut words: Vec<&'a str> = Vec::new();
        let mut rest = Vec::new();
        for (child, field) in self.children(node) {
            match until {
                Until::Child(end) if child == end => break,
                Until::Child(_) if !child.is_named() && child.kind() == "{" => break,
                Until::Body(Some(body)) if child == body => continue,
                Until::Body(_) if !child.is_named() && child.kind() == ";" => continue,
                _ => {}
            }
            // C++ のコンストラクターの初期化子は、本体の一部。
            if child.kind() == "field_initializer_list"
                || (self.lang == LangId::Ruby && !child.is_named() && field.is_none())
            {
                continue;
            }
            if child.kind() == "modifiers" {
                for (modifier, _) in self.children(child) {
                    if !self.rules.annotations.contains(&modifier.kind()) {
                        let word = self.text(modifier);
                        words.push(word.trim());
                    } else if is_enclosing {
                        unknown.push(Step::Node(modifier));
                    } else {
                        self.annotation(modifier, &mut unknown);
                    }
                }
            } else if self.rules.annotations.contains(&child.kind()) && !is_enclosing {
                self.annotation(child, &mut unknown);
            } else if self.rules.modifiers.contains(&child.kind()) {
                let word = self.text(child);
                words.push(word.trim());
            } else {
                rest.push((child, field));
            }
        }
        if !is_enclosing {
            let has_body = matches!(until, Until::Body(Some(_)));
            let written = words.clone();
            words.retain(|word| {
                !self.rules.harmless_modifiers.contains(word)
                    && !is_default_modifier(self.lang, word, &written, owner, has_body)
            });
            if !has_body && self.lang != LangId::Ruby {
                out.push(text_step("<no body>"));
            }
        }
        words.sort_unstable();
        out.append(&mut unknown);
        out.extend(words.into_iter().map(text_step));
        for (child, field) in rest {
            self.child(child, field, out);
        }
    }

    /// 害が無いと分かる注釈を外し、残りを `out` に並べる。
    fn annotation(&mut self, annotation: Node<'a>, out: &mut Steps<'a>) {
        for item in annotations::items(annotation) {
            let standard =
                annotations::standard_effect(self.lang, item, self.source, self.namespaced);
            self.assumed.extend(standard.map(|(name, _)| name));
            match standard {
                Some((_, Effect::Harmless)) => {}
                Some((name, Effect::Quiets)) => self.quiets.push(name),
                Some((_, Effect::Warns)) | None => {
                    out.extend([open("annotation"), Step::Node(item), CLOSE]);
                }
            }
        }
    }

    /// 知らない注釈は、引数の名前を外の契約 (`@RequestParam` など) に使うことがある。
    fn has_unknown_annotation(&self, function: Node<'a>) -> bool {
        let is_unknown = |node: Node<'a>| {
            self.rules.annotations.contains(&node.kind())
                && annotations::items(node).into_iter().any(|item| {
                    annotations::standard_effect(self.lang, item, self.source, self.namespaced)
                        .is_none()
                })
        };
        let has_unknown = |node: Node<'a>| {
            self.children(node).into_iter().any(|(child, _)| {
                is_unknown(child)
                    || (child.kind() == "modifiers"
                        && self
                            .children(child)
                            .into_iter()
                            .any(|(modifier, _)| is_unknown(modifier)))
            })
        };
        has_unknown(function)
            || self
                .parameter_nodes(function)
                .is_some_and(|parameters| parameters.into_iter().any(has_unknown))
    }

    /// 見出しの引数のノード。読み取れない形なら `None`。
    fn parameter_nodes(&self, function: Node<'a>) -> Option<Vec<Node<'a>>> {
        let named = |list: Option<Node<'a>>| -> Vec<Node<'a>> {
            list.into_iter()
                .flat_map(|list| self.children(list))
                .map(|(child, _)| child)
                .filter(|child| child.is_named() && !is_comment(*child))
                .collect()
        };
        let list = function.child_by_field_name("parameters");
        Some(match self.lang {
            LangId::Javascript | LangId::Typescript | LangId::Tsx => {
                match function.child_by_field_name("parameter") {
                    Some(parameter) => vec![parameter],
                    None => named(list),
                }
            }
            LangId::Ruby => named(list),
            LangId::Java | LangId::CSharp | LangId::Php => {
                let mut parameters = named(list);
                parameters.retain(|parameter| parameter.kind().contains("parameter"));
                parameters
            }
            LangId::Swift => {
                let mut parameters = named(Some(function));
                parameters.retain(|parameter| parameter.kind() == "parameter");
                parameters
            }
            LangId::Zig => {
                let mut cursor = function.walk();
                let list = function
                    .children(&mut cursor)
                    .find(|child| child.kind() == "parameters");
                named(list)
            }
            LangId::C | LangId::Cpp => {
                let list = function_declarator(function)?.child_by_field_name("parameters");
                let parameters = named(list);
                // 型を後ろに書く古い定義と、マクロで書いた引数は読み取らない。
                if parameters
                    .iter()
                    .any(|parameter| !parameter.kind().contains("parameter"))
                {
                    return None;
                }
                parameters
            }
            // Go は `go_parameters` が並べる。ほかの言語は、引数の名前も契約に含める。
            LangId::Go
            | LangId::Kotlin
            | LangId::Rust
            | LangId::Python
            | LangId::Bash
            | LangId::Xojo => Vec::new(),
        })
    }

    /// 引数の宣言と、呼び出す側に見えない名前を覚える。`elides` は、型の付いた分割代入の中を外すか。
    fn bind_parameters(&mut self, function: Node<'a>, elides: bool) {
        let Some(parameters) = self.parameter_nodes(function) else {
            self.failed = true;
            return;
        };
        let mut count = 0;
        for parameter in parameters {
            self.parameters.insert(parameter.id());
            if self.names_are_contract {
                continue;
            }
            let elided = elided_pattern(self.lang, parameter).filter(|_| elides);
            for name in self.local_names(parameter) {
                let text = self.text(name);
                if elided.is_some() {
                    self.hidden.insert(text);
                    continue;
                }
                // `{ a }` の名前は、呼び出す側が渡すキーでもある。
                if name.kind() != "shorthand_property_identifier_pattern" {
                    self.bindings.insert(name.id());
                }
                self.references.insert(text, count);
                count += 1;
            }
            if let Some(pattern) = elided {
                self.bindings.insert(pattern.id());
            }
        }
    }

    /// 引数 1 つが宣言する、呼び出す側に見えない名前のノード。
    fn local_names(&mut self, parameter: Node<'a>) -> Vec<Node<'a>> {
        let mut names = Vec::new();
        match self.lang {
            LangId::Javascript | LangId::Typescript | LangId::Tsx => {
                // `constructor(private a: number)` の名前は、フィールドの名前になる。
                let is_field = self.children(parameter).into_iter().any(|(child, _)| {
                    matches!(
                        child.kind(),
                        "accessibility_modifier" | "override_modifier" | "readonly"
                    )
                });
                if !is_field {
                    let _ = visit_pattern_bindings(parameter, &mut |name| {
                        names.push(name);
                        ControlFlow::Continue(())
                    });
                }
            }
            LangId::Java => {
                let mut cursor = parameter.walk();
                let declarator = parameter
                    .named_children(&mut cursor)
                    .find(|child| child.kind() == "variable_declarator");
                names.extend(declarator.unwrap_or(parameter).child_by_field_name("name"));
            }
            LangId::C | LangId::Cpp => names.extend(c_parameter_name(parameter)),
            LangId::Zig => names.extend(parameter.child_by_field_name("name")),
            LangId::Ruby => {
                let mut pending = vec![parameter];
                while let Some(node) = pending.pop() {
                    match node.kind() {
                        "identifier" => {
                            // 分割した引数の中の名前も、1 つの引数として数える。
                            self.parameters.insert(node.id());
                            names.push(node);
                        }
                        "destructured_parameter" => {
                            let mut cursor = node.walk();
                            pending.extend(node.named_children(&mut cursor));
                        }
                        "optional_parameter"
                        | "splat_parameter"
                        | "hash_splat_parameter"
                        | "block_parameter" => names.extend(node.child_by_field_name("name")),
                        _ => {}
                    }
                }
            }
            // Swift の内側の名前は `parameter` が外す。
            LangId::Swift
            | LangId::Go
            | LangId::Php
            | LangId::Kotlin
            | LangId::CSharp
            | LangId::Python
            | LangId::Rust
            | LangId::Bash
            | LangId::Xojo => {}
        }
        names
    }

    /// 引数 1 つ。名前だけの引数も、1 つあることを残す。
    fn parameter(&mut self, parameter: Node<'a>, out: &mut Steps<'a>) {
        let kind = match (self.lang, parameter.kind()) {
            (LangId::Typescript | LangId::Tsx, "identifier") => "required_parameter",
            (_, kind) => kind,
        };
        out.push(open(kind));
        if parameter.child_count() == 0 {
            if !self.bindings.contains(&parameter.id()) {
                self.leaf(parameter, out);
            }
            out.push(CLOSE);
            return;
        }
        let elided = elided_pattern(self.lang, parameter)
            .filter(|pattern| self.bindings.contains(&pattern.id()));
        let mut labels = 0;
        for (child, field) in self.children(parameter) {
            let is_modifiers = child.kind() == "modifiers";
            if is_modifiers || self.rules.annotations.contains(&child.kind()) {
                let modifiers = if is_modifiers {
                    self.children(child)
                } else {
                    vec![(child, field)]
                };
                for (modifier, _) in modifiers {
                    if self.rules.annotations.contains(&modifier.kind()) {
                        self.annotation(modifier, out);
                    } else if modifier.kind() != "final" {
                        out.push(Step::Node(modifier));
                    }
                }
            } else if elided == Some(child) {
                out.extend([open(child.kind()), CLOSE]);
            } else if self.is_top_level_qualifier(parameter, child) {
                // 値で渡す `const int a` の `const` は、関数の型に入らない。
            } else if self.lang == LangId::Swift && child.kind() == "simple_identifier" {
                // 呼び出す側に見えるのは、最初に書いたラベルだけ。
                labels += 1;
                if labels == 1 || self.names_are_contract {
                    let label = self.text(child);
                    out.push(text_step(label));
                }
            } else {
                self.child(child, field, out);
            }
        }
        out.push(CLOSE);
    }

    fn is_top_level_qualifier(&self, parameter: Node<'a>, child: Node<'a>) -> bool {
        matches!(self.lang, LangId::C | LangId::Cpp)
            && child.kind() == "type_qualifier"
            && matches!(child.utf8_text(self.source), Ok("const" | "volatile"))
            && parameter
                .child_by_field_name("type")
                .is_some_and(|ty| matches!(ty.kind(), "primitive_type" | "sized_type_specifier"))
            && parameter
                .child_by_field_name("declarator")
                .is_none_or(|declarator| declarator.kind() == "identifier")
    }

    /// `{ a }` を `{ a: a }` と同じ形にする。
    fn shorthand_binding(&mut self, name: Node<'a>, out: &mut Steps<'a>) {
        let text = self.text(name);
        out.extend([open("pair_pattern"), text_step(text), text_step(":")]);
        if !self.references.contains_key(text) {
            out.push(text_step(text));
        }
        out.push(CLOSE);
    }

    /// `{ a = 1 }` を `{ a: a = 1 }` と同じ形にする。
    fn shorthand_default(&mut self, pattern: Node<'a>, out: &mut Steps<'a>) {
        let (Some(name), Some(value)) = (
            pattern.child_by_field_name("left"),
            pattern.child_by_field_name("right"),
        ) else {
            self.failed = true;
            return;
        };
        if name.kind() != "shorthand_property_identifier_pattern" {
            return self.plain(pattern, out);
        }
        let text = self.text(name);
        out.extend([open("pair_pattern"), text_step(text), text_step(":")]);
        out.push(open("assignment_pattern"));
        if !self.references.contains_key(text) {
            out.push(text_step(text));
        }
        out.extend([text_step("="), Step::Node(value), CLOSE, CLOSE]);
    }

    /// Go の引数・受け手・戻り値の並び。名前を外し、`a, b int` を 1 つずつに分ける。
    fn go_parameters(&mut self, list: Node<'a>, out: &mut Steps<'a>) {
        for (child, _) in self.children(list) {
            if !matches!(
                child.kind(),
                "parameter_declaration" | "variadic_parameter_declaration"
            ) {
                self.failed |= child.is_named();
                continue;
            }
            let mut cursor = child.walk();
            let names = child.children_by_field_name("name", &mut cursor).count();
            for _ in 0..names.max(1) {
                out.push(open(child.kind()));
                out.extend(child.child_by_field_name("type").map(Step::Node));
                out.push(CLOSE);
            }
        }
    }

    /// `[K, V any]` を `[K any, V any]` と同じ並びにする。
    fn go_type_parameters(&mut self, declaration: Node<'a>, out: &mut Steps<'a>) {
        let mut cursor = declaration.walk();
        let names: Vec<_> = declaration
            .children_by_field_name("name", &mut cursor)
            .collect();
        for (index, name) in names.into_iter().enumerate() {
            if index > 0 {
                out.push(text_step(","));
            }
            out.extend([open(declaration.kind()), Step::Node(name)]);
            out.extend(declaration.child_by_field_name("type").map(Step::Node));
            out.push(CLOSE);
        }
    }

    /// `total() { … }` と `function total { … }` は同じ。`( … )` の本体は別のシェルで動く。
    fn shell_function(&mut self, function: Node<'a>, body: Option<Node<'a>>, out: &mut Steps<'a>) {
        for (child, _) in self.children(function) {
            if Some(child) == body {
                out.extend([open(child.kind()), CLOSE]);
            } else if child.is_named() {
                out.push(Step::Node(child));
            }
        }
    }
}

/// 型を書いた分割代入の引数の、パターン。呼び出す側が渡す値は型だけで決まる。
fn elided_pattern(lang: LangId, parameter: Node<'_>) -> Option<Node<'_>> {
    if !matches!(lang, LangId::Typescript | LangId::Tsx) {
        return None;
    }
    parameter.child_by_field_name("type")?;
    parameter
        .child_by_field_name("pattern")
        .filter(|pattern| matches!(pattern.kind(), "object_pattern" | "array_pattern"))
}

/// C と C++ の引数の名前。`UNUSED(a)` のようなマクロは、名前と区別できないので読み取らない。
fn c_parameter_name(parameter: Node<'_>) -> Option<Node<'_>> {
    let mut outer = parameter;
    let mut current = parameter.child_by_field_name("declarator")?;
    while current.kind() != "identifier" {
        outer = current;
        current = inner_declarator(current)?;
    }
    (outer.kind() != "function_declarator").then_some(current)
}
