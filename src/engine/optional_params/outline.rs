//! 関数の宣言を、引数とそれ以外に分けて比べる。

use tree_sitter::Node;

use crate::engine::callable_contract::declaration_body;
use crate::language::LangId;

/// 引数の並びと、それ以外の字句。
pub(super) struct Outline<'a> {
    /// 引数の並びの前。修飾子・名前・型引数など。
    pub(super) before: Vec<&'a str>,
    parameters: Vec<Parameter<'a>>,
    /// 引数の並びの後ろの、本体の前。戻り値の型など。
    pub(super) after: Vec<&'a str>,
}

struct Parameter<'a> {
    tokens: Vec<&'a str>,
    kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Required,
    Optional,
    /// 名前で渡す引数 (Ruby)。
    Keyword,
    OptionalKeyword,
    /// 残りの引数をまとめて受け取る。
    Rest,
    /// `&block` (Ruby)。
    Block,
}

/// 足した引数。
pub(super) struct Added {
    pub(super) has_keywords: bool,
}

impl<'a> Outline<'a> {
    /// 戻り値の型を本体から決める宣言と、読み取れない形は `None`。
    pub(super) fn read(lang: LangId, declaration: Node<'a>, source: &'a [u8]) -> Option<Self> {
        let body = declaration_body(declaration, lang)?;
        let function = match declaration.kind() {
            "variable_declarator" => declaration.child_by_field_name("value")?,
            _ => declaration,
        };
        let mut outline = Self {
            before: Vec::new(),
            parameters: Vec::new(),
            after: Vec::new(),
        };
        let mut reader = Reader {
            source,
            lang,
            body,
            list: parameter_list(lang, function),
            is_after: false,
        };
        // デコレーターとテンプレートの引数は、宣言の外に書く。
        let mut outer = declaration.prev_named_sibling();
        while let Some(decorator) = outer.filter(|node| node.kind() == "decorator") {
            reader.leaves(decorator, &mut outline);
            outer = decorator.prev_named_sibling();
        }
        let template = declaration
            .parent()
            .filter(|parent| parent.kind() == "template_declaration")
            .and_then(|template| template.child_by_field_name("parameters"));
        if let Some(parameters) = template {
            reader.leaves(parameters, &mut outline);
        }
        reader.leaves(declaration, &mut outline);
        let has_inferred_type = match lang {
            // `fun convert(value: Int) = value`
            LangId::Kotlin => {
                let is_expression = body.and_then(|body| body.child(0));
                is_expression.is_some_and(|first| first.kind() == "=")
                    && !outline.after.contains(&":")
            }
            LangId::Cpp => outline.before.contains(&"auto") && !outline.after.contains(&"->"),
            _ => false,
        };
        (reader.is_after && !has_inferred_type).then_some(outline)
    }

    /// `old` の末尾に、省略できる引数を足しただけなら、足したもの。
    pub(super) fn added_to(&self, old: &Self) -> Option<Added> {
        if self.before != old.before || self.after != old.after {
            return None;
        }
        // `&block` は、いつも最後に書く。
        let (mut before, mut after) = (old.parameters.as_slice(), self.parameters.as_slice());
        if let ([rest @ .., old], [new_rest @ .., new]) = (before, after)
            && old.kind == Kind::Block
            && old.tokens == new.tokens
        {
            (before, after) = (rest, new_rest);
        }
        let has_rest = |parameters: &[Parameter<'_>]| {
            let mut parameters = parameters.iter();
            parameters.any(|parameter| matches!(parameter.kind, Kind::Rest | Kind::Block))
        };
        // 残りをまとめる引数があれば、足した引数が、そこに入っていた実引数を受け取る。
        if after.len() <= before.len() || has_rest(before) || has_rest(after) {
            return None;
        }
        let (kept, added) = after.split_at(before.len());
        let is_kept = |(old, new): (&Parameter<'_>, &Parameter<'_>)| old.tokens == new.tokens;
        let is_optional =
            |added: &Parameter<'_>| matches!(added.kind, Kind::Optional | Kind::OptionalKeyword);
        (before.iter().zip(kept).all(is_kept) && added.iter().all(is_optional)).then(|| Added {
            has_keywords: added
                .iter()
                .any(|added| added.kind == Kind::OptionalKeyword),
        })
    }

    /// 位置で渡す引数の数。
    pub(super) fn positional(&self) -> usize {
        let is_positional =
            |parameter: &&Parameter<'_>| matches!(parameter.kind, Kind::Required | Kind::Optional);
        self.parameters.iter().filter(is_positional).count()
    }

    pub(super) fn has_keywords(&self) -> bool {
        let mut parameters = self.parameters.iter();
        parameters.any(|parameter| matches!(parameter.kind, Kind::Keyword | Kind::OptionalKeyword))
    }

    /// 最初の引数に `word` があるか。
    pub(super) fn starts_with_parameter(&self, word: &str) -> bool {
        self.parameters
            .first()
            .is_some_and(|first| first.tokens.contains(&word))
    }
}

/// 引数の並びのノード。Swift の引数は、宣言に直に並ぶ。
fn parameter_list<'a>(lang: LangId, function: Node<'a>) -> Option<Node<'a>> {
    match lang {
        LangId::Kotlin => {
            let mut cursor = function.walk();
            function
                .named_children(&mut cursor)
                .find(|child| child.kind() == "function_value_parameters")
        }
        LangId::Cpp => {
            let mut declarator = function.child_by_field_name("declarator")?;
            while declarator.kind() != "function_declarator" {
                declarator = declarator
                    .child_by_field_name("declarator")
                    .or_else(|| declarator.named_child(0))?;
            }
            declarator.child_by_field_name("parameters")
        }
        LangId::Swift => None,
        _ => function
            .child_by_field_name("parameters")
            // `value => value`
            .or_else(|| function.child_by_field_name("parameter")),
    }
}

struct Reader<'a> {
    source: &'a [u8],
    lang: LangId,
    body: Option<Node<'a>>,
    list: Option<Node<'a>>,
    /// 引数の並びを読み終えたか。
    is_after: bool,
}

impl<'a> Reader<'a> {
    /// `node` の中の、コメントと本体を除いた字句を足す。
    fn leaves(&mut self, node: Node<'a>, outline: &mut Outline<'a>) {
        let mut open = vec![node];
        while let Some(node) = open.pop() {
            if Some(node) == self.body || node.is_extra() {
                continue;
            }
            if Some(node) == self.list {
                outline.parameters = self.parameters(children(node));
                self.is_after = true;
                continue;
            }
            let mut children = children(node);
            let swift_list = (self.lang == LangId::Swift
                && node.kind().ends_with("function_declaration"))
            .then(|| swift_parameters(&children))
            .flatten();
            if let Some(range) = swift_list {
                let after = children.split_off(range.end);
                let list = children.split_off(range.start);
                for child in children {
                    self.leaves(child, outline);
                }
                outline.parameters = self.parameters(list);
                self.is_after = true;
                open.extend(after.into_iter().rev());
                continue;
            }
            if children.is_empty() {
                let text = node.utf8_text(self.source).unwrap_or_default().trim();
                if !text.is_empty() {
                    let part = if self.is_after {
                        &mut outline.after
                    } else {
                        &mut outline.before
                    };
                    part.push(text);
                }
                // `def convert` は、引数の並びを書かない。
                self.is_after |=
                    self.lang == LangId::Ruby && self.list.is_none() && node.kind() == "identifier";
                continue;
            }
            children.reverse();
            open.extend(children);
        }
    }

    /// 引数の並び。`(` と `)` を含んでもよい。
    fn parameters(&self, list: Vec<Node<'a>>) -> Vec<Parameter<'a>> {
        let mut found = Vec::new();
        // `value => value` は、引数そのものが並びになる。
        if list.is_empty() {
            let only = self
                .list
                .filter(|only| only.is_named() && only.kind() != "parameter_list");
            let is_name = |only: &Node<'_>| only.kind() == "identifier";
            found.extend(only.filter(is_name).map(|only| self.parameter(&[only])));
            return found;
        }
        let mut current: Vec<Node<'a>> = Vec::new();
        for node in list {
            match node.kind() {
                "(" | ")" => {}
                "," => found.push(self.parameter(&std::mem::take(&mut current))),
                _ if node.is_extra() => {}
                _ => current.push(node),
            }
        }
        if !current.is_empty() {
            found.push(self.parameter(&current));
        }
        // `int convert(void)`
        found.retain(|parameter| parameter.tokens != ["void"]);
        found
    }

    fn parameter(&self, nodes: &[Node<'a>]) -> Parameter<'a> {
        let mut tokens = Vec::new();
        let mut open: Vec<Node<'a>> = nodes.iter().rev().copied().collect();
        while let Some(node) = open.pop() {
            if node.is_extra() {
                continue;
            }
            let mut children = children(node);
            if children.is_empty() {
                let text = node.utf8_text(self.source).unwrap_or_default().trim();
                tokens.push(text);
            }
            children.reverse();
            open.extend(children);
        }
        let has = |kind: &str| nodes.iter().any(|node| node.kind() == kind);
        let kind = match self.lang {
            LangId::Kotlin if tokens.contains(&"vararg") => Kind::Rest,
            // `_ values: Int...`。既定値の `1...3` は、範囲を作る。
            LangId::Swift
                if tokens
                    .iter()
                    .take_while(|token| **token != "=")
                    .any(|token| *token == "...") =>
            {
                Kind::Rest
            }
            LangId::Kotlin | LangId::Swift if has("=") => Kind::Optional,
            LangId::Kotlin | LangId::Swift => Kind::Required,
            // `params int[] rest` は、`parameter` にならない。
            LangId::CSharp if !has("parameter") || tokens.contains(&"params") => Kind::Rest,
            LangId::CSharp => {
                let mut parameters = nodes.iter().flat_map(|node| children(*node));
                if parameters.any(|child| child.kind() == "=") {
                    Kind::Optional
                } else {
                    Kind::Required
                }
            }
            _ => nodes.first().map_or(Kind::Rest, |node| kind_of(*node)),
        };
        Parameter { tokens, kind }
    }
}

/// 1 つのノードで引数を表す言語の、引数の種類。
fn kind_of(parameter: Node<'_>) -> Kind {
    let has_value = parameter.child_by_field_name("value").is_some();
    let is_rest = parameter
        .child_by_field_name("pattern")
        .is_some_and(|pattern| pattern.kind() == "rest_pattern");
    match parameter.kind() {
        "rest_pattern"
        | "splat_parameter"
        | "hash_splat_parameter"
        | "hash_splat_nil"
        | "forward_parameter"
        | "variadic_parameter_declaration"
        | "..." => Kind::Rest,
        "required_parameter" if is_rest => Kind::Rest,
        "assignment_pattern" | "optional_parameter" | "optional_parameter_declaration" => {
            Kind::Optional
        }
        "required_parameter" if has_value => Kind::Optional,
        "block_parameter" => Kind::Block,
        "keyword_parameter" if has_value => Kind::OptionalKeyword,
        "keyword_parameter" => Kind::Keyword,
        _ => Kind::Required,
    }
}

/// Swift の宣言に直に並ぶ、`(` から `)` までの範囲。
fn swift_parameters(children: &[Node<'_>]) -> Option<std::ops::Range<usize>> {
    let at = |kind: &str| children.iter().position(|child| child.kind() == kind);
    let (open, close) = (at("(")?, at(")")?);
    (open < close).then_some(open..close + 1)
}

fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.children(&mut cursor).collect()
}
