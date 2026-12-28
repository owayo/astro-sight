//! 言語ごとの、関数・型・呼び出しの構文。
//!
//! 節の名前は、`node_kinds_exist_in_every_grammar` で文法と照らし合わせる。

use tree_sitter::Node;

use crate::language::LangId;

/// 修飾として読む名前の数の上限。
const MAX_PATH: usize = 16;

pub(in crate::engine::impact) fn is_js(lang: LangId) -> bool {
    matches!(lang, LangId::Javascript | LangId::Typescript | LangId::Tsx)
}

fn text<'s>(node: Node<'_>, source: &'s [u8]) -> &'s str {
    node.utf8_text(source).unwrap_or_default()
}

/// コメントを除いた、名前付きの子。
fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .collect()
}

fn child_of<'t>(node: Node<'t>, kinds: &[&str]) -> Option<Node<'t>> {
    children(node)
        .into_iter()
        .find(|child| kinds.contains(&child.kind()))
}

fn has_token(node: Node<'_>, tokens: &[&str]) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .any(|child| tokens.contains(&child.kind()))
}

fn is_field(parent: Option<Node<'_>>, fields: &[&str], node: Node<'_>) -> bool {
    parent.is_some_and(|parent| {
        let mut fields = fields.iter();
        fields.any(|field| parent.child_by_field_name(field) == Some(node))
    })
}

/// 型の宣言。
pub(in crate::engine::impact) struct TypeName {
    /// 宣言に書いた経路。名前で指せない型と、名前空間は `None`。
    pub(in crate::engine::impact) names: Option<Vec<String>>,
    /// 宣言に書いていないメンバーを持ちうるか。
    pub(in crate::engine::impact) is_open: bool,
}

impl TypeName {
    const HIDDEN: Self = Self {
        names: None,
        is_open: true,
    };

    fn new(name: Option<&str>, is_open: bool) -> Self {
        Self {
            names: name.map(|name| vec![name.to_owned()]),
            is_open,
        }
    }
}

/// 節 `node` が型の宣言か、中の名前を外から同じように指せない範囲なら、その名前。
pub(in crate::engine::impact) fn type_name(
    lang: LangId,
    node: Node<'_>,
    parent: Option<Node<'_>>,
    source: &[u8],
) -> Option<TypeName> {
    let name = || {
        let name = node.child_by_field_name("name");
        name.map(|name| text(name, source))
    };
    let kind = node.kind();
    match lang {
        LangId::Python => (kind == "class_definition").then(|| {
            let bases = node.child_by_field_name("superclasses");
            let bases = bases.map_or_else(Vec::new, children);
            let is_open = bases.iter().any(|base| text(*base, source) != "object");
            TypeName::new(name(), is_open)
        }),
        LangId::Javascript | LangId::Typescript | LangId::Tsx => match kind {
            "class_declaration" | "abstract_class_declaration" => {
                Some(TypeName::new(name(), false))
            }
            "class" if node.is_named() => Some(TypeName::HIDDEN),
            "internal_module" | "module" => Some(TypeName::HIDDEN),
            _ => None,
        },
        LangId::Ruby => match kind {
            "class" | "module" if node.is_named() => {
                let path = path_of(node.child_by_field_name("name")?, source);
                let body = node
                    .child_by_field_name("body")
                    .map_or_else(Vec::new, children);
                let mixes = |statement: &Node<'_>| {
                    let method = statement.child_by_field_name("method");
                    method.is_some_and(|method| {
                        matches!(text(method, source), "extend" | "include" | "prepend")
                    })
                };
                Some(TypeName {
                    names: path,
                    is_open: node.child_by_field_name("superclass").is_some()
                        || body.iter().any(mixes),
                })
            }
            "singleton_class" => Some(TypeName::HIDDEN),
            _ => None,
        },
        LangId::Java => match kind {
            "class_declaration" | "enum_declaration" | "record_declaration" => {
                let has = |field| node.child_by_field_name(field).is_some();
                Some(TypeName::new(
                    name(),
                    has("superclass") || has("interfaces"),
                ))
            }
            "interface_declaration" => {
                let is_open = child_of(node, &["extends_interfaces"]).is_some();
                Some(TypeName::new(name(), is_open))
            }
            "annotation_type_declaration" => Some(TypeName::HIDDEN),
            // `new Rates() { ... }` と、本体を持つ enum の定数。
            "class_body"
                if parent.is_some_and(|parent| {
                    matches!(
                        parent.kind(),
                        "object_creation_expression" | "enum_constant"
                    )
                }) =>
            {
                Some(TypeName::HIDDEN)
            }
            _ => None,
        },
        LangId::Kotlin => match kind {
            "class_declaration" | "object_declaration" => {
                let name = child_of(node, &["type_identifier", "simple_identifier"]);
                let is_open = child_of(node, &["delegation_specifier"]).is_some();
                Some(TypeName::new(name.map(|name| text(name, source)), is_open))
            }
            "object_literal" => Some(TypeName::HIDDEN),
            _ => None,
        },
        LangId::CSharp => match kind {
            "class_declaration"
            | "interface_declaration"
            | "record_declaration"
            | "struct_declaration" => {
                let is_open = child_of(node, &["base_list"]).is_some()
                    || modifiers(node, source).contains(&"partial");
                Some(TypeName::new(name(), is_open))
            }
            _ => None,
        },
        LangId::Php => match kind {
            "class_declaration"
            | "enum_declaration"
            | "interface_declaration"
            | "trait_declaration" => {
                let body = node
                    .child_by_field_name("body")
                    .map_or_else(Vec::new, children);
                let is_open = child_of(node, &["base_clause", "class_interface_clause"]).is_some()
                    || body.iter().any(|member| member.kind() == "use_declaration");
                Some(TypeName::new(name(), is_open))
            }
            "declaration_list"
                if parent.is_some_and(|parent| !parent.kind().ends_with("_declaration")) =>
            {
                Some(TypeName::HIDDEN)
            }
            _ => None,
        },
        LangId::Rust => match kind {
            "impl_item" => {
                let mut ty = node.child_by_field_name("type")?;
                while ty.kind() == "generic_type" {
                    ty = ty.child_by_field_name("type")?;
                }
                let name = (ty.kind() == "type_identifier").then(|| text(ty, source));
                Some(TypeName::new(name, false))
            }
            "trait_item" => Some(TypeName::new(name(), true)),
            "mod_item" => Some(TypeName::HIDDEN),
            _ => None,
        },
        LangId::Swift => match kind {
            "class_declaration" | "protocol_declaration" => {
                // `extension Shop.Rates<Int>`
                let name = name().map(|name| name.split('<').next().unwrap_or(name).trim());
                let names = name.map(|name| name.split('.').map(str::to_owned).collect());
                Some(TypeName {
                    names,
                    is_open: child_of(node, &["inheritance_specifier"]).is_some(),
                })
            }
            _ => None,
        },
        LangId::Zig => matches!(
            kind,
            "enum_declaration" | "opaque_declaration" | "struct_declaration" | "union_declaration"
        )
        .then_some(TypeName::HIDDEN),
        LangId::C | LangId::Go | LangId::Cpp | LangId::Bash | LangId::Xojo => None,
    }
}

fn modifiers<'s>(node: Node<'_>, source: &'s [u8]) -> Vec<&'s str> {
    children(node)
        .into_iter()
        .flat_map(|child| match child.kind() {
            "modifiers" => children(child),
            "modifier" | "static_modifier" => vec![child],
            _ => Vec::new(),
        })
        .map(|modifier| text(modifier, source))
        .collect()
}

/// 関数かメソッドの宣言。
pub(in crate::engine::impact) struct Function<'t> {
    pub(in crate::engine::impact) name: Node<'t>,
    /// 引数の並びを持つ節。
    pub(in crate::engine::impact) signature: Node<'t>,
    /// 型の外に書いたメソッドの型 (Go)。
    pub(in crate::engine::impact) owner: Option<String>,
    pub(in crate::engine::impact) is_static: bool,
    /// メソッドなら、先頭の引数で受け手を受け取るか (Python)。
    pub(in crate::engine::impact) takes_receiver: bool,
}

pub(in crate::engine::impact) fn function<'t>(
    lang: LangId,
    node: Node<'t>,
    parent: Option<Node<'t>>,
    source: &[u8],
) -> Option<Function<'t>> {
    let field = |name| node.child_by_field_name(name);
    let found = |name: Node<'t>, is_static: bool| {
        Some(Function {
            name,
            signature: node,
            owner: None,
            is_static,
            takes_receiver: false,
        })
    };
    let kind = node.kind();
    match lang {
        LangId::Python => {
            if kind != "function_definition" {
                return None;
            }
            let decorators = decorators(parent, source);
            let has = |name: &str| decorators.contains(&name);
            Some(Function {
                takes_receiver: !has("staticmethod"),
                ..found(field("name")?, has("staticmethod") || has("classmethod"))?
            })
        }
        LangId::Javascript | LangId::Typescript | LangId::Tsx => match kind {
            "function_declaration" | "function_signature" | "generator_function_declaration" => {
                found(field("name")?, false)
            }
            "abstract_method_signature" | "method_definition" | "method_signature"
                if parent.is_some_and(|parent| parent.kind() == "class_body") =>
            {
                found(field("name")?, has_token(node, &["static"]))
            }
            "field_definition" | "public_field_definition" | "variable_declarator" => {
                let value = field("value").filter(|value| is_function_value(value.kind()))?;
                let name = field("name").or_else(|| field("property"))?;
                matches!(
                    name.kind(),
                    "identifier" | "private_property_identifier" | "property_identifier"
                )
                .then_some(Function {
                    name,
                    signature: value,
                    owner: None,
                    is_static: has_token(node, &["static"]),
                    takes_receiver: false,
                })
            }
            _ => None,
        },
        LangId::Ruby => match kind {
            "method" => found(field("name")?, false),
            "singleton_method" => {
                let is_own = field("object").is_some_and(|object| object.kind() == "self");
                found(field("name").filter(|_| is_own)?, true)
            }
            _ => None,
        },
        LangId::Go => match kind {
            "function_declaration" => found(field("name")?, false),
            "method_declaration" => Some(Function {
                owner: Some(go_receiver(node, source)?.1),
                ..found(field("name")?, false)?
            }),
            _ => None,
        },
        // コンストラクターは、型の名前を持つ静的なメソッドとして読む。
        LangId::Java if kind == "constructor_declaration" => found(field("name")?, true),
        LangId::Java | LangId::CSharp => {
            if kind != "method_declaration" {
                return None;
            }
            let is_static = modifiers(node, source)
                .iter()
                .any(|modifiers| modifiers.split_whitespace().any(|word| word == "static"))
                || child_of(node, &["modifiers"])
                    .is_some_and(|modifiers| has_token(modifiers, &["static"]));
            found(field("name")?, is_static)
        }
        LangId::Php => match kind {
            "function_definition" => found(field("name")?, false),
            "method_declaration" => found(
                field("name")?,
                child_of(node, &["static_modifier"]).is_some(),
            ),
            _ => None,
        },
        LangId::Kotlin => (kind == "function_declaration")
            .then(|| found(child_of(node, &["simple_identifier"])?, true))?,
        LangId::Swift => match kind {
            "function_declaration" | "protocol_function_declaration" => {
                let modifiers = child_of(node, &["modifiers"]);
                let mut words = modifiers.map_or("", |m| text(m, source)).split_whitespace();
                found(
                    field("name").filter(|name| name.kind() == "simple_identifier")?,
                    words.any(|word| matches!(word, "class" | "static")),
                )
            }
            _ => None,
        },
        LangId::Rust => match kind {
            "function_item" | "function_signature_item" => {
                let parameters = field("parameters")?;
                let has_receiver = child_of(parameters, &["self_parameter"]).is_some();
                found(field("name")?, !has_receiver)
            }
            _ => None,
        },
        LangId::Zig => (kind == "function_declaration").then(|| found(field("name")?, true))?,
        LangId::C => match kind {
            "declaration" | "function_definition" => {
                let mut declarator = field("declarator")?;
                while declarator.kind() != "function_declarator" {
                    declarator = declarator.child_by_field_name("declarator")?;
                }
                let name = declarator.child_by_field_name("declarator");
                Some(Function {
                    signature: declarator,
                    ..found(name.filter(|name| name.kind() == "identifier")?, false)?
                })
            }
            // 同じ名前のマクロは、呼び出しを書き換える。
            "preproc_def" | "preproc_function_def" => found(field("name")?, false),
            _ => None,
        },
        LangId::Cpp | LangId::Bash | LangId::Xojo => None,
    }
}

/// 本体の前までの、最後の行。
pub(super) fn end_of_header(signature: Node<'_>) -> usize {
    let mut cursor = signature.walk();
    let last = signature
        .children(&mut cursor)
        .take_while(|child| {
            !matches!(child.kind(), "block" | "body_statement" | "function_body")
                && signature.child_by_field_name("body") != Some(*child)
        })
        .last();
    last.unwrap_or(signature).end_position().row
}

fn is_function_value(kind: &str) -> bool {
    matches!(
        kind,
        "arrow_function" | "function_expression" | "generator_function"
    )
}

/// Python の `decorated_definition` に付いたデコレーターの、引数を除いた綴り。
fn decorators<'s>(parent: Option<Node<'_>>, source: &'s [u8]) -> Vec<&'s str> {
    let decorated = parent.filter(|parent| parent.kind() == "decorated_definition");
    let children = decorated.map_or_else(Vec::new, children).into_iter();
    children
        .filter(|child| child.kind() == "decorator")
        .map(|decorator| {
            let text = text(decorator, source).trim_start_matches('@');
            text.split('(').next().unwrap_or(text).trim()
        })
        .collect()
}

/// Go のメソッドの、受け手の名前と型。
fn go_receiver(method: Node<'_>, source: &[u8]) -> Option<(String, String)> {
    let receiver = method.child_by_field_name("receiver")?;
    let receiver = *children(receiver).first()?;
    let mut ty = receiver.child_by_field_name("type")?;
    while ty.kind() != "type_identifier" {
        ty = match ty.kind() {
            "generic_type" => ty.child_by_field_name("type")?,
            _ => *children(ty).first()?,
        };
    }
    let name = receiver.child_by_field_name("name");
    let name = name.map_or("", |name| text(name, source));
    Some((name.to_owned(), text(ty, source).to_owned()))
}

/// 呼び方を変えうるものが、宣言 `node` に付いているか。
pub(in crate::engine::impact) fn is_wrapped(
    lang: LangId,
    node: Node<'_>,
    ancestors: &[Node<'_>],
    source: &[u8],
) -> bool {
    let has_modifier = |words: &[&str]| {
        let mut modifiers = modifiers(node, source).into_iter();
        modifiers.any(|modifier| words.contains(&modifier))
    };
    let previous = |kind: &str| {
        let siblings = std::iter::successors(node.prev_named_sibling(), Node::prev_named_sibling);
        siblings
            .filter(|sibling| !sibling.is_extra())
            .take_while(|sibling| sibling.kind() == kind)
            .collect::<Vec<_>>()
    };
    match lang {
        LangId::Python => {
            // 呼び方を変えないもの。
            let is_plain = |decorator: &&str| {
                let name = decorator.rsplit('.').next().unwrap_or(decorator);
                matches!(
                    name,
                    "abstractmethod"
                        | "cache"
                        | "classmethod"
                        | "final"
                        | "lru_cache"
                        | "override"
                        | "staticmethod"
                )
            };
            !decorators(ancestors.last().copied(), source)
                .iter()
                .all(is_plain)
        }
        LangId::Javascript | LangId::Typescript | LangId::Tsx => {
            // `const convert: Handler = ...` の呼び方は、書いた型で決まる。
            node.child_by_field_name("type").is_some()
                || has_token(node, &["get", "set"])
                || child_of(node, &["decorator"]).is_some()
                || !previous("decorator").is_empty()
        }
        LangId::Java => {
            let annotations = child_of(node, &["modifiers"]).map_or_else(Vec::new, children);
            annotations.iter().any(|annotation| {
                let name = annotation.child_by_field_name("name");
                name.is_some_and(|name| text(name, source) == "Override")
            })
        }
        LangId::CSharp => {
            let first = node.child_by_field_name("parameters");
            let first = first.and_then(|list| children(list).first().copied());
            has_modifier(&["override", "partial"])
                || child_of(node, &["explicit_interface_specifier"]).is_some()
                // 拡張メソッド。
                || first.is_some_and(|first| modifiers(first, source).contains(&"this"))
        }
        LangId::Kotlin => {
            let mut before = children(node)
                .into_iter()
                .take_while(|child| child.kind() != "simple_identifier");
            has_modifier(&["actual", "expect", "infix", "operator", "override"])
                // 拡張関数の、受け手の型。
                || before.any(|child| !matches!(child.kind(), "modifiers" | "type_parameters"))
        }
        LangId::Swift => {
            let modifiers = child_of(node, &["modifiers"]);
            let words = modifiers.map_or("", |modifiers| text(modifiers, source));
            words.split_whitespace().any(|word| {
                matches!(word, "dynamic" | "override" | "@objc") || word.starts_with("@_")
            })
        }
        LangId::Rust => {
            let is_plain = |attribute: &Node<'_>| {
                let text = text(*attribute, source).trim_start_matches(['#', '[', ' ']);
                let end = text.find(|c: char| !(c.is_alphanumeric() || "_:".contains(c)));
                matches!(
                    &text[..end.unwrap_or(text.len())],
                    "allow"
                        | "cfg"
                        | "cold"
                        | "deny"
                        | "deprecated"
                        | "doc"
                        | "expect"
                        | "inline"
                        | "must_use"
                        | "no_mangle"
                        | "track_caller"
                        | "warn"
                )
            };
            !previous("attribute_item").iter().all(is_plain)
        }
        LangId::C => node.kind().starts_with("preproc_"),
        LangId::Go | LangId::Php | LangId::Ruby | LangId::Zig => false,
        LangId::Cpp | LangId::Bash | LangId::Xojo => true,
    }
}

/// 中に書いた関数が、外から名前で指せない範囲。
pub(in crate::engine::impact) fn is_function_scope(lang: LangId, kind: &str) -> bool {
    function_scopes(lang).contains(&kind)
}

pub(in crate::engine::impact) fn function_scopes(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::Python => &["function_definition", "lambda"],
        LangId::Javascript | LangId::Typescript | LangId::Tsx => &[
            "arrow_function",
            "function_declaration",
            "function_expression",
            "generator_function",
            "generator_function_declaration",
            "method_definition",
        ],
        LangId::Ruby => &["method", "singleton_method"],
        LangId::Go => &["func_literal", "function_declaration", "method_declaration"],
        LangId::Java => &[
            "compact_constructor_declaration",
            "constructor_declaration",
            "lambda_expression",
            "method_declaration",
        ],
        LangId::Kotlin => &[
            "anonymous_function",
            "anonymous_initializer",
            "function_declaration",
            "getter",
            "lambda_literal",
            "secondary_constructor",
            "setter",
        ],
        LangId::CSharp => &[
            "accessor_declaration",
            "anonymous_method_expression",
            "constructor_declaration",
            "lambda_expression",
            "local_function_statement",
            "method_declaration",
        ],
        LangId::Php => &[
            "anonymous_function",
            "arrow_function",
            "function_definition",
            "method_declaration",
        ],
        LangId::C => &["function_definition"],
        LangId::Rust => &["closure_expression", "function_item"],
        LangId::Swift => &["function_declaration", "init_declaration", "lambda_literal"],
        LangId::Zig => &["function_declaration"],
        LangId::Cpp | LangId::Bash | LangId::Xojo => &[],
    }
}

/// 関数 `node` が、囲む型のメソッドか。
pub(super) fn is_member(lang: LangId, node: Node<'_>, parent: Option<Node<'_>>) -> bool {
    match lang {
        LangId::Javascript | LangId::Typescript | LangId::Tsx => {
            node.kind() == "method_definition"
                && parent.is_some_and(|parent| parent.kind() == "class_body")
        }
        LangId::Python => node.kind() == "function_definition",
        _ => true,
    }
}

/// 自分自身を指す名前と、宣言に書いた型の名前。
pub(super) fn receiver_name(
    lang: LangId,
    node: Node<'_>,
    source: &[u8],
) -> Option<(String, Option<String>)> {
    match (lang, node.kind()) {
        (LangId::Python, "function_definition") => {
            let parameters = node.child_by_field_name("parameters")?;
            let first = *children(parameters).first()?;
            let name = match first.kind() {
                "identifier" => first,
                "typed_parameter" => first.named_child(0)?,
                _ => return None,
            };
            Some((text(name, source).to_owned(), None))
        }
        (LangId::Go, "method_declaration") => {
            let (name, ty) = go_receiver(node, source)?;
            Some((name, Some(ty)))
        }
        _ => None,
    }
}

/// 条件が合うときだけコンパイルする範囲か。
pub(super) fn is_conditional(lang: LangId, node: Node<'_>, parent: Option<Node<'_>>) -> bool {
    matches!(lang, LangId::C | LangId::CSharp)
        && matches!(
            node.kind(),
            "preproc_elif" | "preproc_elifdef" | "preproc_else" | "preproc_if" | "preproc_ifdef"
        )
        // ヘッダーの全体を囲む `#ifndef RATES_H`。
        && !(node.kind() == "preproc_ifdef"
            && parent.is_some_and(|parent| parent.kind() == "translation_unit")
            && node.prev_named_sibling().is_none())
}

/// 呼び出しの、関数の名前と受け手。
pub(in crate::engine::impact) struct Callee<'t> {
    pub(in crate::engine::impact) name: Node<'t>,
    pub(in crate::engine::impact) receiver: Receiver,
    /// 受け手の式。書いていなければ `None`。
    pub(in crate::engine::impact) object: Option<Node<'t>>,
}

pub(in crate::engine::impact) enum Receiver {
    None,
    /// `self`・`this`・`Self`。
    Own,
    /// 名前だけを並べたもの。
    Named(Vec<String>),
    Unknown,
}

pub(super) fn call_kinds(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::Python | LangId::Ruby => &["call"],
        LangId::Java => &["method_invocation", "object_creation_expression"],
        LangId::CSharp => &["invocation_expression"],
        LangId::Php => &[
            "function_call_expression",
            "member_call_expression",
            "nullsafe_member_call_expression",
            "scoped_call_expression",
        ],
        LangId::Javascript
        | LangId::Typescript
        | LangId::Tsx
        | LangId::Go
        | LangId::C
        | LangId::Rust
        | LangId::Kotlin
        | LangId::Swift
        | LangId::Zig => &["call_expression"],
        LangId::Cpp | LangId::Bash | LangId::Xojo => &[],
    }
}

pub(in crate::engine::impact) fn callee<'t>(
    lang: LangId,
    call: Node<'t>,
    ancestors: &[Node<'t>],
    source: &[u8],
) -> Option<Callee<'t>> {
    if !call_kinds(lang).contains(&call.kind()) {
        return None;
    }
    let field = |name| call.child_by_field_name(name);
    match lang {
        LangId::Java if call.kind() == "object_creation_expression" => {
            let mut ty = field("type")?;
            if ty.kind() == "generic_type" {
                ty = *children(ty).first()?;
            }
            let name = match ty.kind() {
                "type_identifier" => ty,
                "scoped_type_identifier" => *children(ty).last()?,
                _ => return None,
            };
            Some(Callee {
                name,
                receiver: Receiver::Named(vec![text(name, source).to_owned()]),
                object: None,
            })
        }
        LangId::Java => Some(Callee {
            name: field("name")?,
            receiver: receiver(lang, field("object"), source),
            object: field("object"),
        }),
        LangId::Ruby => Some(Callee {
            name: field("method")?,
            receiver: receiver(lang, field("receiver"), source),
            object: field("receiver"),
        }),
        LangId::Php if call.kind() != "function_call_expression" => {
            let object = field("object").or_else(|| field("scope"));
            Some(Callee {
                name: field("name")?,
                receiver: receiver(lang, object, source),
                object,
            })
        }
        LangId::Php => {
            // 名前空間を付けた関数も、名前だけを見る。どの名前空間かは、影響の分析が確かめている。
            let function = field("function")?;
            let name = match function.kind() {
                "name" => function,
                "qualified_name" => child_of(function, &["name"])?,
                _ => return None,
            };
            Some(Callee {
                name,
                receiver: Receiver::None,
                object: None,
            })
        }
        LangId::Kotlin | LangId::Swift => {
            let mut function = *children(call).first()?;
            // Swift の文法は、`a + convert(1)` を `(a + convert)(1)` と読む。
            while let Some(right) = function.child_by_field_name("rhs") {
                function = right;
            }
            member(lang, function, ancestors, source)
        }
        _ => {
            let mut function = field("function")?;
            // `convert::<u8>(1)`
            while matches!(function.kind(), "generic_function" | "generic_name") {
                function = function
                    .child_by_field_name("function")
                    .or_else(|| function.named_child(0))?;
            }
            member(lang, function, ancestors, source)
        }
    }
}

/// `rates?.Convert(1)` の受け手は呼び出しを囲む条件付きアクセスにある。
pub(in crate::engine::impact) fn csharp_receiver<'t>(
    method: Node<'t>,
    ancestors: &[Node<'t>],
) -> Option<Node<'t>> {
    match method.kind() {
        "member_access_expression" => method.child_by_field_name("expression"),
        "member_binding_expression" => {
            // `log?.Put(1)?.Trim()` では `.Put(1)` から始まる内側の節を飛ばす。
            ancestors
                .iter()
                .rev()
                .find(|node| node.start_byte() < method.start_byte())
                .filter(|node| node.kind() == "conditional_access_expression")?
                .child_by_field_name("condition")
        }
        _ => None,
    }
}

/// `rates.convert` の、`convert` と受け手。
fn member<'t>(
    lang: LangId,
    function: Node<'t>,
    ancestors: &[Node<'t>],
    source: &[u8],
) -> Option<Callee<'t>> {
    let field = |name| function.child_by_field_name(name);
    let (object, name) = match function.kind() {
        "identifier" | "simple_identifier" => {
            return Some(Callee {
                name: function,
                receiver: Receiver::None,
                object: None,
            });
        }
        "attribute" => (field("object"), field("attribute")?),
        "member_expression" => (field("object"), field("property")?),
        "selector_expression" => (field("operand"), field("field")?),
        "field_expression" if lang == LangId::Zig => (field("object"), field("member")?),
        "field_expression" => (field("value"), field("field")?),
        "scoped_identifier" => (field("path"), field("name")?),
        "member_access_expression" | "member_binding_expression" => {
            (csharp_receiver(function, ancestors), field("name")?)
        }
        "navigation_expression" => {
            let parts = children(function);
            let [object, .., suffix] = parts.as_slice() else {
                return None;
            };
            (Some(*object), *children(*suffix).last()?)
        }
        _ => return None,
    };
    // `Convert<int>(1)`
    let name = match name.kind() {
        "generic_name" => name.named_child(0)?,
        _ => name,
    };
    let receiver = match object {
        Some(_) => receiver(lang, object, source),
        None => Receiver::Unknown,
    };
    Some(Callee {
        name,
        receiver,
        object,
    })
}

fn receiver(lang: LangId, object: Option<Node<'_>>, source: &[u8]) -> Receiver {
    let Some(object) = object else {
        return Receiver::None;
    };
    let spelling = text(object, source);
    let is_own = match lang {
        LangId::Rust => matches!(spelling, "self" | "Self"),
        LangId::Php => matches!(spelling, "$this" | "self" | "static"),
        LangId::Swift => matches!(spelling, "self" | "Self"),
        LangId::Ruby => matches!(spelling, "self" | "self.class"),
        LangId::Python | LangId::Go | LangId::C | LangId::Zig => false,
        _ => spelling == "this",
    };
    if is_own {
        return Receiver::Own;
    }
    path_of(object, source).map_or(Receiver::Unknown, Receiver::Named)
}

/// 名前だけを並べた式の経路。
fn path_of(node: Node<'_>, source: &[u8]) -> Option<Vec<String>> {
    let mut path = Vec::new();
    let mut current = node;
    while path.len() < MAX_PATH {
        let field = |name| current.child_by_field_name(name);
        let (left, name) = match current.kind() {
            "constant" | "identifier" | "name" | "simple_identifier" | "type_identifier" => {
                path.push(text(current, source).to_owned());
                path.reverse();
                return Some(path);
            }
            // `crate::rates` と `super::rates`。
            "crate" | "super" if !path.is_empty() => {
                path.reverse();
                return Some(path);
            }
            "attribute" => (field("object")?, field("attribute")?),
            "field_access" => (field("object")?, field("field")?),
            "member_access_expression" => (field("expression")?, field("name")?),
            "member_expression" => (field("object")?, field("property")?),
            "navigation_expression" => {
                let parts = children(current);
                let [object, suffix] = parts.as_slice() else {
                    return None;
                };
                (*object, *children(*suffix).last()?)
            }
            "qualified_name" => {
                let name = child_of(current, &["name"])?;
                path.push(text(name, source).to_owned());
                path.reverse();
                return Some(path);
            }
            "scope_resolution" => (field("scope")?, field("name")?),
            "scoped_identifier" => (field("path")?, field("name")?),
            _ => return None,
        };
        path.push(text(name, source).to_owned());
        current = left;
    }
    None
}

/// 変数や引数か、関数の中の関数として宣言した名前。宣言した関数の名前は、呼び出す側で見分ける。
///
/// 読むだけと分かる場所を除き、残りはどれも宣言とみなす。
pub(super) fn declared_name<'t>(
    lang: LangId,
    node: Node<'t>,
    ancestors: &[Node<'t>],
    source: &[u8],
) -> Option<Node<'t>> {
    let parent = ancestors.last().copied()?;
    let is_name = match lang {
        // 変数と関数の名前を、別に持つ。
        LangId::Java | LangId::Php => return None,
        LangId::Ruby => return ruby_definition(node, parent, source),
        LangId::Javascript | LangId::Typescript | LangId::Tsx => matches!(
            node.kind(),
            "identifier" | "shorthand_property_identifier_pattern"
        ),
        LangId::Rust => matches!(node.kind(), "identifier" | "shorthand_field_identifier"),
        LangId::Kotlin | LangId::Swift => node.kind() == "simple_identifier",
        LangId::Python | LangId::Go | LangId::C | LangId::CSharp | LangId::Zig => {
            node.kind() == "identifier"
        }
        LangId::Cpp | LangId::Bash | LangId::Xojo => return None,
    };
    (is_name && !is_read(lang, node, parent, ancestors)).then_some(node)
}

/// 名前を読むだけの場所か、関数の宣言の名前か。
fn is_read(lang: LangId, node: Node<'_>, parent: Node<'_>, ancestors: &[Node<'_>]) -> bool {
    let outer = ancestors.iter().rev().nth(1).copied();
    let is = |fields: &[&str]| is_field(Some(parent), fields, node);
    match parent.kind() {
        // 宣言した関数の名前。関数の中のものは、読み取る側で束縛に数える。
        "function_declaration"
        | "function_definition"
        | "function_item"
        | "function_signature"
        | "function_signature_item"
        | "generator_function_declaration"
        | "method_declaration" => is(&["name"]) || lang == LangId::Kotlin,
        "function_declarator" => is(&["declarator"]),
        "preproc_def" | "preproc_function_def" => is(&["name"]),
        "variable_declarator" if is_js(lang) => {
            let value = parent.child_by_field_name("value");
            is(&["value"]) || value.is_some_and(|value| is_function_value(value.kind()))
        }
        // 引数と、並べた値。
        "argument"
        | "argument_list"
        | "arguments"
        | "array"
        | "call_expression"
        | "initializer_list"
        | "list"
        | "literal_element"
        | "parenthesized_expression"
        | "return_statement"
        | "set"
        | "tuple"
        | "value_argument" => true,
        // 引数に付けた名前。
        "keyword_argument" | "value_argument_label" => true,
        "binary_expression"
        | "binary_operator"
        | "boolean_operator"
        | "comparison_operator"
        | "conditional_expression"
        | "decorator"
        | "export_specifier"
        | "generic_function"
        | "generic_name"
        | "initializer_pair"
        | "not_operator"
        | "pair"
        | "ternary_expression"
        | "unary_expression" => true,
        "interpolation" | "invocation_expression" | "navigation_suffix" => true,
        "expression_list" => outer.is_some_and(|outer| {
            outer.kind() == "return_statement" || outer.child_by_field_name("right") == Some(parent)
        }),
        // `value.convert` と、`convert.name`。
        "attribute"
        | "field_expression"
        | "member_access_expression"
        | "member_expression"
        | "navigation_expression"
        | "scoped_identifier"
        | "selector_expression" => true,
        "call" => true,
        _ => {
            is(&[
                "alternative",
                "body",
                "condition",
                "consequence",
                "function",
                "lhs",
                "rhs",
                "right",
                "value",
            ]) || outer.is_some_and(|outer| outer.kind() == "decorator")
        }
    }
}

/// Ruby で、同じ名前のメソッドを別に作るもの。変数は、引数のある呼び出しを隠さない。
fn ruby_definition<'t>(node: Node<'t>, parent: Node<'t>, source: &[u8]) -> Option<Node<'t>> {
    match (node.kind(), parent.kind()) {
        ("identifier", "alias" | "undef") => Some(node),
        ("simple_symbol", "argument_list") => {
            let call = parent.prev_named_sibling()?;
            matches!(
                text(call, source),
                "alias_method" | "define_method" | "define_singleton_method" | "undef_method"
            )
            .then_some(node)
        }
        _ => None,
    }
}

/// 値を入れ直した属性の名前 (Python・JavaScript・TypeScript)。
pub(super) fn replaced_name(lang: LangId, node: Node<'_>) -> Option<Node<'_>> {
    let is_assignment = match lang {
        LangId::Python => node.kind() == "assignment",
        _ => is_js(lang) && node.kind() == "assignment_expression",
    };
    if !is_assignment {
        return None;
    }
    let left = node.child_by_field_name("left")?;
    left.child_by_field_name("attribute")
        .or_else(|| left.child_by_field_name("property"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 文法に無い節の名前は、エラーにならずに読み飛ばされる。
    #[test]
    fn node_kinds_exist_in_every_grammar() {
        let langs = [
            LangId::Python,
            LangId::Javascript,
            LangId::Typescript,
            LangId::Tsx,
            LangId::Ruby,
            LangId::Go,
            LangId::Java,
            LangId::Kotlin,
            LangId::CSharp,
            LangId::Php,
            LangId::C,
            LangId::Rust,
            LangId::Swift,
            LangId::Zig,
        ];
        for lang in langs {
            let grammar = lang.ts_language();
            let kinds = call_kinds(lang).iter().chain(function_scopes(lang));
            for kind in kinds {
                assert_ne!(grammar.id_for_node_kind(kind, true), 0, "{lang:?} {kind}");
            }
        }
    }
}
