//! 変数・引数・フィールドの、書いた型。
//!
//! 読むだけと分かる場所のほかは、どれも宣言とみなす。読み取れない書き方で宣言した名前は「分からない」になる。

use std::collections::{HashMap, HashSet};
use std::ops::{ControlFlow, Range};

use tree_sitter::Node;

use super::super::stale_calls::syntax::{is_function_scope, is_js, type_name as type_declaration};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

/// 値の型。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Value {
    /// 型の名前。修飾と型引数は除く。
    pub(crate) ty: String,
    /// この型ちょうどの値か。書いた型だけなら、下位の型の値も入る。
    pub(crate) is_exact: bool,
}

impl Value {
    pub(super) fn of(ty: String, is_exact: bool) -> Option<Self> {
        Some(Self { ty, is_exact })
    }
}

/// 宣言を集める範囲。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Extent {
    /// 関数の中の全部。
    Function,
    /// 型の本体に直に書いたもの。
    Members,
    /// 関数と型の外。
    File,
}

/// 宣言 1 つ。
struct Binding {
    /// 名前がこの宣言を指しうる範囲。
    seen: Range<usize>,
    value: Option<Value>,
    /// 型を書かず、値からも読み取れない宣言の、値の範囲 (`val log = order.log`)。
    source: Option<Range<usize>>,
}

const EVERYWHERE: Range<usize> = 0..usize::MAX;

/// 名前ごとの宣言。
#[derive(Default)]
pub(super) struct Variables {
    bindings: HashMap<String, Vec<Binding>>,
    /// 名前を文字列で決めて変数を書き換えるものがある (PHP の `$$name` と `extract`)。
    is_opaque: bool,
}

impl Variables {
    pub(super) fn read(scope: Node<'_>, lang: LangId, source: &[u8], extent: Extent) -> Self {
        let mut found = Self::default();
        let mut known: HashSet<usize> = HashSet::new();
        let mut ancestors: Vec<Node<'_>> = Vec::new();
        let _: ControlFlow<()> = walk_preorder(scope, Children::Named, |node, depth| {
            ancestors.truncate(depth);
            let parent = ancestors.last().copied();
            if depth > 0 && is_outside(extent, lang, node, parent, source) {
                return ControlFlow::Continue(Walk::Skip);
            }
            found.is_opaque |= is_opaque(lang, node, source);
            for (name, value, from) in declared(lang, node, parent, extent, source) {
                known.insert(name.id());
                let seen = match extent {
                    Extent::Members => EVERYWHERE,
                    Extent::Function | Extent::File => seen_from(lang, node, &ancestors),
                };
                let from = from.filter(|_| value.is_none());
                let binding = Binding {
                    seen,
                    value,
                    source: from.map(|from| from.byte_range()),
                };
                found.add(spelling(lang, name, source), binding);
            }
            // 読み取れない書き方の宣言と代入は、どこまで効くかも分からない。
            if is_variable(lang, node)
                && !known.contains(&node.id())
                && !is_read(lang, node, &ancestors)
            {
                let binding = Binding {
                    seen: EVERYWHERE,
                    value: None,
                    source: None,
                };
                found.add(spelling(lang, node, source), binding);
            }
            ancestors.push(node);
            ControlFlow::Continue(Walk::Descend)
        });
        found
    }

    fn add(&mut self, name: &str, binding: Binding) {
        let bindings = self.bindings.entry(name.to_owned()).or_default();
        // どこでも分からない名前は、もう変わらない。
        let is_lost = |known: &Binding| {
            known.value.is_none() && known.source.is_none() && known.seen == EVERYWHERE
        };
        if bindings.last().is_none_or(|last| !is_lost(last)) {
            bindings.push(binding);
        }
    }

    /// 位置 `at` に書いた `name` の値の型。外側の `None` は、この範囲の宣言を指さないとき。
    ///
    /// 指しうる宣言の型がそろわなければ、分からないとする。
    pub(super) fn get(&self, name: &str, at: usize) -> Option<Option<Value>> {
        if self.is_opaque {
            return Some(None);
        }
        let bindings = self.bindings.get(name)?.iter();
        let mut seen = bindings.filter(|binding| binding.seen.contains(&at));
        let first = seen.next()?.value.clone();
        let mut same = first;
        for other in seen {
            same = match (same, &other.value) {
                (Some(known), Some(other)) if known.ty == other.ty => {
                    Value::of(known.ty, known.is_exact && other.is_exact)
                }
                _ => None,
            };
        }
        Some(same)
    }
}

impl Variables {
    /// 位置 `at` に書いた `name` に入れた値の範囲。指しうる宣言が 1 つだけで、型を読み取れないとき。
    pub(super) fn source(&self, name: &str, at: usize) -> Option<Range<usize>> {
        let bindings = self.bindings.get(name)?.iter();
        let mut seen = bindings.filter(|binding| binding.seen.contains(&at));
        let only = seen.next().filter(|_| !self.is_opaque)?;
        seen.next().is_none().then(|| only.source.clone())?
    }
}

/// 宣言 `node` の名前が見える範囲。
fn seen_from(lang: LangId, node: Node<'_>, ancestors: &[Node<'_>]) -> Range<usize> {
    let is_var = is_js(lang)
        && ancestors
            .last()
            .is_some_and(|parent| parent.kind() == "variable_declaration");
    // 自分の本体の中だけで見える名前 (`for (const log of logs) { ... }`)。
    let own = Some(node).filter(|node| !is_var && is_scope(lang, node.kind()));
    let mut outer = ancestors.iter().rev().copied();
    let scope = own.or_else(|| {
        outer.find(|outer| match is_var {
            true => is_function_scope(lang, outer.kind()),
            false => is_scope(lang, outer.kind()),
        })
    });
    match scope {
        // 型のメンバーと、PHP・`var` の変数は、宣言の前からも見える。
        Some(scope) if is_var || lang == LangId::Php || is_type_scope(scope.kind()) => {
            scope.byte_range()
        }
        Some(scope) => node.start_byte()..scope.end_byte(),
        None => EVERYWHERE,
    }
}

fn is_type_scope(kind: &str) -> bool {
    matches!(
        kind,
        "class_body"
            | "class_declaration"
            | "declaration_list"
            | "enum_body"
            | "enum_class_body"
            | "interface_body"
            | "protocol_body"
            | "record_declaration"
            | "struct_declaration"
    )
}

/// 中で宣言した名前が、外から見えない範囲。
fn is_scope(lang: LangId, kind: &str) -> bool {
    is_function_scope(lang, kind) || scopes(lang).contains(&kind)
}

/// 関数のほかの、名前の範囲を区切る節。
fn scopes(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::Javascript | LangId::Typescript | LangId::Tsx => &[
            "catch_clause",
            "class_static_block",
            "for_in_statement",
            "for_statement",
            "statement_block",
            "switch_body",
        ],
        LangId::Kotlin => &[
            "catch_block",
            "class_body",
            "class_declaration",
            "control_structure_body",
            "enum_class_body",
            "for_statement",
            "statements",
            "when_entry",
            "when_expression",
        ],
        LangId::CSharp => &[
            "block",
            "catch_clause",
            "class_declaration",
            "declaration_list",
            "fixed_statement",
            "for_statement",
            "foreach_statement",
            "query_expression",
            "record_declaration",
            "struct_declaration",
            "switch_expression_arm",
            "switch_section",
            "using_statement",
        ],
        LangId::Java => &[
            "block",
            "catch_clause",
            "class_body",
            "constructor_body",
            "enhanced_for_statement",
            "enum_body",
            "for_statement",
            "interface_body",
            "record_declaration",
            "switch_block_statement_group",
            "switch_rule",
            "try_with_resources_statement",
        ],
        // `guard let` の名前は、囲むブロックの終わりまで見える。
        LangId::Swift => &[
            "catch_block",
            "class_body",
            "computed_property",
            "enum_class_body",
            "for_statement",
            "if_statement",
            "protocol_body",
            "statements",
            "switch_entry",
            "while_statement",
        ],
        LangId::Go => &[
            "block",
            "communication_case",
            "default_case",
            "expression_case",
            "expression_switch_statement",
            "for_statement",
            "if_statement",
            "select_statement",
            "type_case",
            "type_switch_statement",
        ],
        // 変数は、関数の中のどこでも同じものを指す。
        LangId::Php => &[],
        LangId::Python
        | LangId::Ruby
        | LangId::Rust
        | LangId::C
        | LangId::Cpp
        | LangId::Zig
        | LangId::Bash
        | LangId::Xojo => &[],
    }
}

/// 関数の範囲と同じく、中の名前が型やファイルのものではない節。
fn bodies(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::CSharp => &[
            "conversion_operator_declaration",
            "delegate_declaration",
            "destructor_declaration",
            "indexer_declaration",
            "operator_declaration",
        ],
        LangId::Java => &["block", "static_initializer"],
        LangId::Swift => &[
            "computed_property",
            "deinit_declaration",
            "protocol_function_declaration",
            "subscript_declaration",
        ],
        _ => &[],
    }
}

/// 中の名前が、型の中の引数の名前などで、変数ではない節。
fn is_type_syntax(kind: &str) -> bool {
    matches!(
        kind,
        "function_type"
            | "interface_type"
            | "struct_type"
            | "tuple_type"
            | "type_annotation"
            | "type_argument_list"
            | "type_arguments"
            | "type_parameter_list"
            | "type_parameters"
    )
}

fn text<'s>(node: Node<'_>, source: &'s [u8]) -> &'s str {
    node.utf8_text(source).unwrap_or_default()
}

/// コメントを除いた、名前付きの子。
pub(super) fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .collect()
}

pub(super) fn child_of<'t>(node: Node<'t>, kinds: &[&str]) -> Option<Node<'t>> {
    children(node)
        .into_iter()
        .find(|child| kinds.contains(&child.kind()))
}

/// 変数の名前の綴り。
pub(super) fn spelling<'s>(lang: LangId, name: Node<'_>, source: &'s [u8]) -> &'s str {
    let name = text(name, source);
    match lang {
        LangId::Php => name.trim_start_matches('$'),
        LangId::Kotlin | LangId::Swift => name.trim_matches('`'),
        _ => name,
    }
}

fn is_outside(
    extent: Extent,
    lang: LangId,
    node: Node<'_>,
    parent: Option<Node<'_>>,
    source: &[u8],
) -> bool {
    let kind = node.kind();
    if is_type_syntax(kind) || is_import(lang, kind) {
        return true;
    }
    let is_type = || type_declaration(lang, node, parent, source).is_some();
    let is_body = || is_function_scope(lang, kind) || bodies(lang).contains(&kind);
    match extent {
        Extent::Function => false,
        // PHP のプロパティは、コンストラクターの引数にも書ける。
        Extent::Members if lang == LangId::Php => {
            matches!(
                kind,
                "compound_statement" | "simple_parameter" | "variadic_parameter"
            ) || is_type()
        }
        Extent::Members | Extent::File => is_body() || is_type(),
    }
}

pub(super) fn is_import(lang: LangId, kind: &str) -> bool {
    match lang {
        LangId::Javascript | LangId::Typescript | LangId::Tsx => kind == "import_statement",
        LangId::Go | LangId::Java | LangId::Swift => kind == "import_declaration",
        LangId::Kotlin => matches!(kind, "import_header" | "package_header"),
        LangId::CSharp => kind == "using_directive",
        LangId::Php => kind == "namespace_use_declaration",
        _ => false,
    }
}

fn is_opaque(lang: LangId, node: Node<'_>, source: &[u8]) -> bool {
    if lang != LangId::Php {
        return false;
    }
    match node.kind() {
        "dynamic_variable_name"
        | "include_expression"
        | "include_once_expression"
        | "require_expression"
        | "require_once_expression" => true,
        "function_call_expression" => {
            let function = node.child_by_field_name("function");
            function.is_some_and(|function| {
                let name = text(function, source).trim_start_matches('\\');
                ["eval", "extract", "parse_str"]
                    .iter()
                    .any(|other| name.eq_ignore_ascii_case(other))
            })
        }
        _ => false,
    }
}

fn is_variable(lang: LangId, node: Node<'_>) -> bool {
    match lang {
        LangId::Kotlin | LangId::Swift => node.kind() == "simple_identifier",
        LangId::Php => node.kind() == "variable_name",
        LangId::Javascript | LangId::Typescript | LangId::Tsx => matches!(
            node.kind(),
            "identifier" | "shorthand_property_identifier_pattern"
        ),
        _ => node.kind() == "identifier",
    }
}

/// 宣言した名前と、値の型と、型を書かずに入れた値。
type Declared<'t> = (Node<'t>, Option<Value>, Option<Node<'t>>);

/// 節 `node` が宣言する名前のうち、型を読み取れるもの。
fn declared<'t>(
    lang: LangId,
    node: Node<'t>,
    parent: Option<Node<'t>>,
    extent: Extent,
    source: &[u8],
) -> Vec<Declared<'t>> {
    let field = |name| node.child_by_field_name(name);
    let written = |ty: Option<Node<'_>>| {
        let ty = ty.and_then(|ty| type_name(lang, ty, source));
        ty.and_then(|ty| Value::of(ty, false))
    };
    // 書いた型が無ければ、値の型。
    let typed = |name: Option<Node<'t>>, ty: Option<Node<'t>>, value: Option<Node<'t>>| {
        let from = value.filter(|_| ty.is_none());
        let value = match ty {
            Some(ty) => written(Some(ty)),
            None => value.and_then(|value| value_of(lang, value, source)),
        };
        name.map(|name| (name, value, from)).into_iter().collect()
    };
    let untyped = |name: Option<Node<'t>>| -> Vec<Declared<'t>> {
        let name = name.filter(|name| is_variable(lang, *name));
        name.map(|name| (name, None, None)).into_iter().collect()
    };
    match (lang, node.kind()) {
        (LangId::Javascript | LangId::Typescript | LangId::Tsx, "variable_declarator") => {
            // 関数の外の `let` は、別の関数の中でも書き換えられる。
            let is_const = parent.and_then(|parent| parent.child_by_field_name("kind"));
            let is_const = is_const.is_some_and(|kind| text(kind, source) == "const");
            let name = field("name").filter(|name| name.kind() == "identifier");
            let value = field("value").filter(|_| is_const || extent == Extent::Function);
            // 書いた型は、同じ形の別の型の値も受ける。
            typed(name, None, value)
        }
        // 型の分からない引数も、見える範囲は分かる。
        (
            LangId::Javascript | LangId::Typescript | LangId::Tsx,
            "optional_parameter" | "required_parameter",
        ) => untyped(field("pattern")),
        (LangId::Javascript | LangId::Typescript | LangId::Tsx, "arrow_function") => {
            untyped(field("parameter"))
        }
        (LangId::Javascript | LangId::Typescript | LangId::Tsx, "catch_clause") => {
            untyped(field("parameter"))
        }
        (LangId::Javascript | LangId::Typescript | LangId::Tsx, "formal_parameters") => {
            children(node)
                .into_iter()
                .flat_map(|name| untyped(Some(name)))
                .collect()
        }
        (LangId::Kotlin, "class_parameter" | "parameter") => {
            let parts = children(node);
            let at = parts
                .iter()
                .position(|part| part.kind() == "simple_identifier");
            at.map_or_else(Vec::new, |at| {
                typed(Some(parts[at]), parts.get(at + 1).copied(), None)
            })
        }
        (LangId::Kotlin, "variable_declaration") => {
            let parts = children(node);
            let name = parts.iter().find(|part| part.kind() == "simple_identifier");
            let ty = name.and_then(|name| {
                let after = |part: &&Node<'_>| part.start_byte() >= name.end_byte();
                parts.iter().find(after)
            });
            let holds_value = |parent: &Node<'_>| {
                matches!(parent.kind(), "property_declaration" | "when_subject")
            };
            let value = parent.filter(holds_value).and_then(|parent| {
                let after = |part: &Node<'_>| part.start_byte() >= node.end_byte();
                children(parent).into_iter().find(after)
            });
            typed(name.copied(), ty.copied(), value)
        }
        (LangId::Kotlin, "catch_block") => {
            let parts = children(node);
            let name = parts
                .first()
                .filter(|name| name.kind() == "simple_identifier");
            typed(name.copied(), parts.get(1).copied(), None)
        }
        (LangId::CSharp, "variable_declaration") => {
            let ty = field("type").filter(|ty| ty.kind() != "implicit_type");
            let declarators = children(node).into_iter();
            declarators
                .filter(|child| child.kind() == "variable_declarator")
                .flat_map(|declarator| {
                    let name = declarator.child_by_field_name("name");
                    let value = children(declarator).last().copied();
                    typed(name, ty, value.filter(|value| Some(*value) != name))
                })
                .collect()
        }
        (
            LangId::CSharp,
            "catch_declaration"
            | "declaration_expression"
            | "declaration_pattern"
            | "foreach_statement"
            | "parameter"
            | "property_declaration"
            | "recursive_pattern",
        ) => {
            let name = field("name")
                .or_else(|| field("left"))
                .filter(|name| name.kind() == "identifier");
            typed(name, field("type"), None)
        }
        // `log => log.Put(1)` の引数は、識別子ではない節になる。
        (LangId::CSharp, "implicit_parameter") => vec![(node, None, None)],
        (LangId::Java, "lambda_expression") => untyped(field("parameters")),
        (LangId::Java, "inferred_parameters") => children(node)
            .into_iter()
            .flat_map(|name| untyped(Some(name)))
            .collect(),
        (LangId::Java, "field_declaration" | "local_variable_declaration") => {
            let ty = field("type").filter(|ty| text(*ty, source) != "var");
            let mut cursor = node.walk();
            node.children_by_field_name("declarator", &mut cursor)
                .flat_map(|declarator| {
                    let name = declarator.child_by_field_name("name");
                    if declarator.child_by_field_name("dimensions").is_some() {
                        return name.map(|name| (name, None, None)).into_iter().collect();
                    }
                    typed(name, ty, declarator.child_by_field_name("value"))
                })
                .collect()
        }
        (
            LangId::Java,
            "catch_formal_parameter" | "enhanced_for_statement" | "formal_parameter" | "resource",
        ) => {
            let caught = child_of(node, &["catch_type"]).map(children);
            let ty = match caught.as_deref() {
                Some([only]) => Some(*only),
                Some(_) => None,
                None => field("type").filter(|_| field("dimensions").is_none()),
            };
            typed(field("name"), ty, None)
        }
        (LangId::Java, "instanceof_expression") => typed(field("name"), field("right"), None),
        (LangId::Java, "record_pattern_component" | "type_pattern") => match children(node)[..] {
            [ty, name] if name.kind() == "identifier" => typed(Some(name), Some(ty), None),
            _ => Vec::new(),
        },
        (LangId::Swift, "lambda_parameter" | "parameter") => {
            let parts = children(node);
            let name = parts
                .iter()
                .rfind(|part| part.kind() == "simple_identifier")
                .copied();
            let ty = parts
                .last()
                .filter(|ty| !matches!(ty.kind(), "parameter_modifiers" | "simple_identifier"));
            typed(name, ty.copied(), None)
        }
        (LangId::Swift, "property_declaration") => swift_properties(node)
            .into_iter()
            .flat_map(|(name, ty, value)| typed(Some(name), ty, value))
            .collect(),
        (LangId::Swift, "guard_statement" | "if_statement" | "while_statement") => {
            let mut cursor = node.walk();
            node.children_by_field_name("bound_identifier", &mut cursor)
                .flat_map(|name| untyped(Some(name)))
                .collect()
        }
        (LangId::Swift, "for_statement") => {
            let item = field("item");
            untyped(item.and_then(|item| item.child_by_field_name("bound_identifier")))
        }
        (LangId::Go, "range_clause" | "receive_statement" | "type_switch_statement") => {
            let names = field("left").or_else(|| field("alias"));
            let names = names.map_or_else(Vec::new, children);
            names
                .into_iter()
                .flat_map(|name| untyped(Some(name)))
                .collect()
        }
        (LangId::Go, "parameter_declaration" | "var_spec") => {
            let mut cursor = node.walk();
            let names: Vec<_> = node.children_by_field_name("name", &mut cursor).collect();
            let values = field("value").map_or_else(Vec::new, children);
            let is_paired = values.len() == names.len();
            let value = |index: usize| values.get(index).copied().filter(|_| is_paired);
            names
                .iter()
                .enumerate()
                .flat_map(|(index, name)| typed(Some(*name), field("type"), value(index)))
                .collect()
        }
        (LangId::Go, "short_var_declaration") => {
            let names = field("left").map_or_else(Vec::new, children);
            let values = field("right").map_or_else(Vec::new, children);
            // `log, ok := value.(*Log)` と `log, err := open()` の、最初の名前。
            let is_paired = values.len() == names.len()
                || matches!(values[..], [only] if matches!(only.kind(), "call_expression" | "type_assertion_expression"));
            let value = |index: usize| values.get(index).copied().filter(|_| is_paired);
            names
                .iter()
                .enumerate()
                .filter(|(_, name)| name.kind() == "identifier")
                .flat_map(|(index, name)| typed(Some(*name), None, value(index)))
                .collect()
        }
        (LangId::Php, "property_promotion_parameter" | "simple_parameter") => {
            typed(field("name"), field("type"), None)
        }
        (LangId::Php, "property_declaration") => {
            let names = children(node).into_iter();
            names
                .filter(|child| child.kind() == "property_element")
                .flat_map(|element| typed(element.child_by_field_name("name"), field("type"), None))
                .collect()
        }
        (LangId::Php, "assignment_expression") if extent != Extent::File => {
            let name = field("left").filter(|left| left.kind() == "variable_name");
            typed(name, None, field("right"))
        }
        (LangId::Ruby, "assignment") => {
            let name = field("left").filter(|left| left.kind() == "identifier");
            typed(name, None, field("right"))
        }
        (LangId::Php, "catch_clause") => {
            let ty = field("type").map_or_else(Vec::new, children);
            let ty = Some(&ty[..]).filter(|types| types.len() == 1);
            typed(field("name"), ty.map(|types| types[0]), None)
        }
        _ => Vec::new(),
    }
}

/// `let a: A, b = B()` の名前と、型と、値。
fn swift_properties(node: Node<'_>) -> Vec<(Node<'_>, Option<Node<'_>>, Option<Node<'_>>)> {
    let mut found: Vec<(Node<'_>, Option<Node<'_>>, Option<Node<'_>>)> = Vec::new();
    for child in children(node) {
        match child.kind() {
            "pattern" => {
                // `let (a, b) = ...` は、読むだけでない名前として後で拾う。
                let name = child.child_by_field_name("bound_identifier");
                match name {
                    Some(name) => found.push((name, None, None)),
                    None => return Vec::new(),
                }
            }
            "attribute" | "modifiers" | "ownership_modifier" | "value_binding_pattern" => {}
            "type_annotation" => {
                if let Some((_, ty, _)) = found.last_mut() {
                    *ty = Some(child);
                }
            }
            _ => {
                if let Some((_, _, value)) = found.last_mut() {
                    value.get_or_insert(child);
                }
            }
        }
    }
    found
}

/// 書いた型の名前。いくつかの型を組み合わせた型と、配列などの型は `None`。
pub(super) fn type_name(lang: LangId, ty: Node<'_>, source: &[u8]) -> Option<String> {
    let mut ty = ty;
    loop {
        let field = |name| ty.child_by_field_name(name);
        ty = match ty.kind() {
            "identifier" | "name" | "type_identifier" => {
                let name = text(ty, source);
                // 型を決めない書き方。
                let is_open = matches!(
                    (lang, name),
                    (LangId::CSharp, "dynamic" | "var") | (LangId::Java, "var")
                );
                return (!is_open).then(|| name.trim_matches('`').to_owned());
            }
            "predefined_type" => return Some(text(ty, source).to_owned()),
            "user_type" => {
                let mut names = children(ty).into_iter();
                names.rfind(|part| part.kind() == "type_identifier")?
            }
            "scoped_type_identifier" => *children(ty).last()?,
            "generic_type" if lang == LangId::Java => *children(ty).first()?,
            // `record Log(int Size) : Base(Size)`
            "primary_constructor_base_type" => field("type").or(children(ty).first().copied())?,
            "generic_type" => field("type").or_else(|| field("name"))?,
            "generic_name" => *children(ty).first()?,
            "alias_qualified_name" | "qualified_type" => field("name")?,
            "qualified_name" => field("name").or_else(|| child_of(ty, &["name"]))?,
            "existential_type" | "named_type" | "not_nullable_type" | "nullable_type"
            | "opaque_type" | "optional_type" | "parenthesized_type" | "pointer_type"
            | "type_annotation" => match children(ty)[..] {
                [only] => only,
                _ => return None,
            },
            // `Log|null`
            "union_type" if lang == LangId::Php => {
                let parts = children(ty).into_iter();
                let named: Vec<_> = parts.filter(|part| text(*part, source) != "null").collect();
                match named[..] {
                    [only] => only,
                    _ => return None,
                }
            }
            _ => return None,
        };
    }
}

/// その場で作った値か、書いた型に変えた値の型。
pub(super) fn value_of(lang: LangId, value: Node<'_>, source: &[u8]) -> Option<Value> {
    let mut value = value;
    loop {
        let field = |name| value.child_by_field_name(name);
        let written = |ty: Node<'_>| Value::of(type_name(lang, ty, source)?, false);
        value = match value.kind() {
            "parenthesized_expression" | "try_expression" => match children(value)[..] {
                [only] => only,
                _ => return None,
            },
            "new_expression" => {
                let constructor = field("constructor")?;
                let name = match constructor.kind() {
                    "identifier" => constructor,
                    "member_expression" => constructor.child_by_field_name("property")?,
                    _ => return None,
                };
                return Value::of(text(name, source).to_owned(), true);
            }
            // `Rate.new`
            "call" if lang == LangId::Ruby => {
                let class = field("receiver")?;
                let class = class.child_by_field_name("name").unwrap_or(class);
                let is_new = field("method").is_some_and(|name| text(name, source) == "new");
                let is_class = is_new && class.kind() == "constant";
                return Value::of(is_class.then(|| text(class, source).to_owned())?, true);
            }
            "object_creation_expression" if lang == LangId::Php => {
                let class = *children(value).first()?;
                let is_named = matches!(class.kind(), "name" | "qualified_name");
                return Value::of(type_name(lang, is_named.then_some(class)?, source)?, true);
            }
            "object_creation_expression" => {
                let is_exact = child_of(value, &["class_body"]).is_none();
                return Value::of(type_name(lang, field("type")?, source)?, is_exact);
            }
            "call_expression" if matches!(lang, LangId::Kotlin | LangId::Swift) => {
                let parts = children(value);
                let [name, suffix] = parts[..] else {
                    return None;
                };
                // `rates[0]` も、呼び出しの形に読まれる。
                let is_call = suffix.kind() == "call_suffix"
                    && source.get(suffix.start_byte()) != Some(&b'[');
                let name = text(name, source);
                let is_type = name.starts_with(char::is_uppercase)
                    && name.chars().all(|c| c.is_alphanumeric() || c == '_');
                return Value::of((is_call && is_type).then(|| name.to_owned())?, true);
            }
            "composite_literal" => {
                return Value::of(type_name(lang, field("type")?, source)?, true);
            }
            "unary_expression" if lang == LangId::Go => field("operand")?,
            "call_expression" if lang == LangId::Go => {
                if text(field("function")?, source) != "new" {
                    return None;
                }
                let ty = *children(field("arguments")?).first()?;
                return Value::of(type_name(lang, ty, source)?, true);
            }
            "type_assertion_expression" => return written(field("type")?),
            "cast_expression" => return written(field("type")?),
            "as_expression" if lang == LangId::CSharp => return written(field("right")?),
            "as_expression" if matches!(lang, LangId::Kotlin | LangId::Swift) => {
                return written(*children(value).last()?);
            }
            _ => return None,
        };
    }
}

/// 中の名前が、どこにあっても読むだけの節。
fn readers(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::Javascript | LangId::Typescript | LangId::Tsx => &[
            "arguments",
            "array",
            "as_expression",
            "await_expression",
            "binary_expression",
            "call_expression",
            "class_declaration",
            "class_heritage",
            "computed_property_name",
            "decorator",
            "export_specifier",
            "export_statement",
            "expression_statement",
            "extends_clause",
            "jsx_closing_element",
            "jsx_expression",
            "jsx_opening_element",
            "jsx_self_closing_element",
            "member_expression",
            "nested_identifier",
            "new_expression",
            "non_null_expression",
            "pair",
            "parenthesized_expression",
            "return_statement",
            "satisfies_expression",
            "sequence_expression",
            "spread_element",
            "subscript_expression",
            "switch_case",
            "template_substitution",
            "ternary_expression",
            "throw_statement",
            "type_query",
            "unary_expression",
            "yield_expression",
        ],
        // 確かめた型で読めるようになる節 (`if (log is Cache) log.put(1)`) は含めない。
        LangId::Kotlin => &[
            "additive_expression",
            "assignment",
            "call_expression",
            "call_suffix",
            "callable_reference",
            "collection_literal",
            "comparison_expression",
            "conjunction_expression",
            "control_structure_body",
            "directly_assignable_expression",
            "disjunction_expression",
            "elvis_expression",
            "equality_expression",
            "explicit_delegation",
            "for_statement",
            "function_body",
            "function_declaration",
            "function_value_parameters",
            "identifier",
            "if_expression",
            "indexing_expression",
            "indexing_suffix",
            "infix_expression",
            "interpolated_expression",
            "jump_expression",
            "multiplicative_expression",
            "navigation_expression",
            "navigation_suffix",
            "parenthesized_expression",
            "postfix_expression",
            "prefix_expression",
            "property_declaration",
            "property_delegate",
            "range_expression",
            "range_test",
            "spread_expression",
            "statements",
            "value_argument",
            "when_condition",
            "while_statement",
        ],
        LangId::CSharp => &[
            "alias_qualified_name",
            "anonymous_object_creation_expression",
            "argument",
            "array_type",
            "arrow_expression_clause",
            "as_expression",
            "assignment_expression",
            "attribute",
            "attribute_argument",
            "await_expression",
            "base_list",
            "binary_expression",
            "cast_expression",
            "class_declaration",
            "conditional_access_expression",
            "conditional_expression",
            "constant_pattern",
            "constructor_declaration",
            "default_expression",
            "element_access_expression",
            "enum_declaration",
            "enum_member_declaration",
            "explicit_interface_specifier",
            "expression_statement",
            "file_scoped_namespace_declaration",
            "generic_name",
            "goto_statement",
            "group_clause",
            "if_statement",
            "initializer_expression",
            "interface_declaration",
            "interpolation",
            "invocation_expression",
            "is_expression",
            "is_pattern_expression",
            "labeled_statement",
            "local_function_statement",
            "lock_statement",
            "member_access_expression",
            "member_binding_expression",
            "method_declaration",
            "namespace_declaration",
            "nullable_type",
            "object_creation_expression",
            "parenthesized_expression",
            "pointer_type",
            "postfix_unary_expression",
            "prefix_unary_expression",
            "qualified_name",
            "range_expression",
            "record_declaration",
            "ref_type",
            "return_statement",
            "select_clause",
            "struct_declaration",
            "subpattern",
            "switch_expression",
            "switch_statement",
            "throw_expression",
            "throw_statement",
            "type_argument_list",
            "type_parameter_constraint",
            "type_parameter_constraints_clause",
            "typeof_expression",
            "using_statement",
            "where_clause",
            "while_statement",
            "with_expression",
            "yield_statement",
        ],
        LangId::Java => &[
            "annotation",
            "argument_list",
            "array_access",
            "array_creation_expression",
            "array_initializer",
            "assert_statement",
            "assignment_expression",
            "binary_expression",
            "break_statement",
            "cast_expression",
            "class_declaration",
            "constructor_declaration",
            "continue_statement",
            "dimensions_expr",
            "element_value_pair",
            "enum_declaration",
            "explicit_constructor_invocation",
            "expression_statement",
            "field_access",
            "interface_declaration",
            "labeled_statement",
            "marker_annotation",
            "method_declaration",
            "method_invocation",
            "method_reference",
            "object_creation_expression",
            "parenthesized_expression",
            "record_declaration",
            "return_statement",
            "scoped_identifier",
            "switch_label",
            "ternary_expression",
            "throw_statement",
            "unary_expression",
            "update_expression",
            "yield_statement",
        ],
        LangId::Swift => &[
            "additive_expression",
            "array_literal",
            "as_expression",
            "assignment",
            "await_expression",
            "call_expression",
            "call_suffix",
            "check_expression",
            "comparison_expression",
            "conjunction_expression",
            "control_transfer_statement",
            "dictionary_literal",
            "directly_assignable_expression",
            "disjunction_expression",
            "equality_expression",
            "function_declaration",
            "infix_expression",
            "interpolated_expression",
            "key_path_expression",
            "multiplicative_expression",
            "navigation_expression",
            "navigation_suffix",
            "nil_coalescing_expression",
            "postfix_expression",
            "prefix_expression",
            "range_expression",
            "selector_expression",
            "statements",
            "ternary_expression",
            "try_expression",
            "tuple_expression",
            "value_argument",
            "value_argument_label",
        ],
        LangId::Go => &[
            "argument_list",
            "binary_expression",
            "call_expression",
            "communication_case",
            "dec_statement",
            "defer_statement",
            "expression_case",
            "expression_statement",
            "expression_switch_statement",
            "function_declaration",
            "go_statement",
            "inc_statement",
            "index_expression",
            "keyed_element",
            "literal_element",
            "parenthesized_expression",
            "return_statement",
            "selector_expression",
            "send_statement",
            "slice_expression",
            "type_assertion_expression",
            "type_conversion_expression",
            "unary_expression",
        ],
        LangId::Php => &[
            "anonymous_function_use_clause",
            "argument",
            "array_element_initializer",
            "binary_expression",
            "case_statement",
            "cast_expression",
            "class_constant_access_expression",
            "clone_expression",
            "conditional_expression",
            "echo_statement",
            "encapsed_string",
            "error_suppression_expression",
            "exit_statement",
            "expression_statement",
            "function_call_expression",
            "heredoc_body",
            "match_condition_list",
            "match_conditional_expression",
            "match_expression",
            "member_access_expression",
            "member_call_expression",
            "nullsafe_member_access_expression",
            "nullsafe_member_call_expression",
            "object_creation_expression",
            "parenthesized_expression",
            "print_intrinsic",
            "return_statement",
            "scoped_call_expression",
            "scoped_property_access_expression",
            "subscript_expression",
            "throw_expression",
            "unary_op_expression",
            "variadic_unpacking",
            "yield_expression",
        ],
        LangId::Ruby => &[
            "argument_list",
            "array",
            "binary",
            "body_statement",
            "call",
            "conditional",
            "element_reference",
            "hash_splat_argument",
            "if_modifier",
            "interpolation",
            "pair",
            "parenthesized_statements",
            "range",
            "return",
            "splat_argument",
            "then",
            "unary",
            "unless_modifier",
        ],
        LangId::Python
        | LangId::Rust
        | LangId::C
        | LangId::Cpp
        | LangId::Zig
        | LangId::Bash
        | LangId::Xojo => &[],
    }
}

/// 名前 `node` を読むだけの場所か。
pub(super) fn is_read(lang: LangId, node: Node<'_>, ancestors: &[Node<'_>]) -> bool {
    let Some(parent) = ancestors.last().copied() else {
        return false;
    };
    if readers(lang).contains(&parent.kind()) {
        return true;
    }
    let is = |fields: &[&str]| {
        let mut fields = fields.iter();
        fields.any(|field| parent.child_by_field_name(field) == Some(node))
    };
    match (lang, parent.kind()) {
        (LangId::Javascript | LangId::Typescript | LangId::Tsx, kind) => {
            kind != "pair_pattern" && is(&["body", "right", "value"])
        }
        (LangId::CSharp, "variable_declarator") => !is(&["name"]),
        (LangId::CSharp, _) => is(&["body", "returns", "right", "type", "value"]),
        (LangId::Java, "instanceof_expression") => is(&["left"]),
        (LangId::Java, _) => is(&["body", "value"]),
        (LangId::Swift, "guard_statement" | "if_statement" | "while_statement") => {
            !is_bound(parent, node)
        }
        (LangId::Swift, "for_statement") => is(&["collection"]),
        (LangId::Swift, "parameter") => is(&["external_name"]),
        (LangId::Swift, "property_declaration") => is(&["value"]),
        (LangId::Swift, "switch_statement") => is(&["expr"]),
        (LangId::Go, "expression_list") => {
            let outer = ancestors.iter().rev().nth(1);
            outer.is_some_and(|outer| {
                outer.kind() == "assignment_statement"
                    || outer.kind() != "type_switch_statement"
                        && outer.child_by_field_name("left") != Some(parent)
            })
        }
        (LangId::Go, _) => is(&["condition", "right", "value"]),
        // 繰り返す値。
        (LangId::Php, "foreach_statement") => children(parent).first() == Some(&node),
        (LangId::Php, "assignment_expression" | "augmented_assignment_expression") => {
            is(&["right"])
        }
        (LangId::Php, "arrow_function") => is(&["body"]),
        (LangId::Ruby, "assignment" | "operator_assignment") => is(&["right"]),
        (LangId::Ruby, "if" | "unless" | "while" | "until") => is(&["condition"]),
        _ => false,
    }
}

/// 表に書いた節の名前。
#[cfg(test)]
pub(super) fn node_kinds(lang: LangId) -> impl Iterator<Item = &'static str> {
    let tables = [readers(lang), scopes(lang), bodies(lang)];
    tables.into_iter().flatten().copied()
}

/// `if let log = ...` の `log` か (Swift)。
fn is_bound(statement: Node<'_>, name: Node<'_>) -> bool {
    let mut cursor = statement.walk();
    statement
        .children_by_field_name("bound_identifier", &mut cursor)
        .any(|bound| bound == name)
}
