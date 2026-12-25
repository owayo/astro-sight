//! コンストラクターのほかの関数とメソッドの、引数の並びと、呼び出しに書いた引数。
//!
//! コンストラクターを読む言語ではその読み取り方を使い、位置でだけ渡す言語 (C・Go・Java・Rust・Zig) は
//! ここで読む。

use tree_sitter::Node;

use super::contract::{Arguments, Contract, Kind, MAX_PARAMETERS, Parameter, Rules};
use super::{children, csharp, js, kotlin, php, python, ruby, swift, text};
use crate::language::LangId;

mod js_uses;

/// `function` の引数の並び。読み取れない形と、C++ は `None`。
pub(in crate::engine::impact) fn parameters(
    lang: LangId,
    function: Node<'_>,
    source: &[u8],
) -> Option<Contract> {
    let list = function.child_by_field_name("parameters");
    let contract = match lang {
        LangId::Python => Contract {
            rules: Rules::STRICT,
            parameters: python::parameters(list?, source)?,
        },
        LangId::Javascript => untyped(&js_list(function)?, function, source)?,
        LangId::Typescript | LangId::Tsx => typed(js_list(function)?, source)?,
        LangId::Ruby => ruby::constructor(function, source).contract?,
        LangId::Php => php::constructor(function, source)?.contract?,
        LangId::CSharp => csharp::contract(list?, source)?,
        LangId::Kotlin => kotlin::contract(
            kotlin::child_of(function, "function_value_parameters")?,
            source,
        ),
        LangId::Swift => swift::parameters(function, source)?,
        LangId::C | LangId::Go | LangId::Java | LangId::Rust | LangId::Zig => {
            let list = match lang {
                LangId::Zig => children(function)
                    .into_iter()
                    .find(|child| child.kind() == "parameters"),
                _ => list,
            };
            Contract {
                rules: Rules::STRICT,
                parameters: positional(lang, list?, source)?,
            }
        }
        LangId::Cpp | LangId::Bash | LangId::Xojo => return None,
    };
    (contract.parameters.len() <= MAX_PARAMETERS).then_some(contract)
}

/// JavaScript と TypeScript の、引数を並べた節。
fn js_list(function: Node<'_>) -> Option<Vec<Node<'_>>> {
    match function.child_by_field_name("parameters") {
        Some(list) => Some(children(list)),
        // `value => value`
        None => Some(vec![function.child_by_field_name("parameter")?]),
    }
}

fn typed(mut list: Vec<Node<'_>>, source: &[u8]) -> Option<Contract> {
    // `this: Rates` は、呼び出しに書かない。
    list.retain(|parameter| {
        let pattern = parameter.child_by_field_name("pattern");
        pattern.is_none_or(|pattern| pattern.kind() != "this")
    });
    let mut contract = js::read(&list, source, Rules::STRICT)?;
    for parameter in &mut contract.parameters {
        // `void` を受ける引数は、省略できる。
        let ty = parameter.ty.as_deref().unwrap_or_default();
        let mut words = ty.split(|c: char| !(c.is_alphanumeric() || c == '_'));
        parameter.optional |= words.any(|word| word == "void");
    }
    Some(contract)
}

/// 型を書かない関数では、足りない引数が未定義の値になる。値のあることを前提に使う引数だけを必須とする。
fn untyped(list: &[Node<'_>], function: Node<'_>, source: &[u8]) -> Option<Contract> {
    let rules = Rules {
        drops_extra: true,
        ..Rules::STRICT
    };
    let mut contract = js::read(list, source, rules)?;
    let uses = js_uses::Uses::read(function.child_by_field_name("body")?, source);
    for (parameter, node) in contract.parameters.iter_mut().zip(list) {
        // 分割代入は、未定義の値ではエラーになる。
        let is_needed = node.kind() != "identifier" || uses.needs(text(*node, source));
        parameter.optional |= !is_needed;
    }
    Some(contract)
}

/// 位置でだけ渡す言語の引数。
fn positional(lang: LangId, list: Node<'_>, source: &[u8]) -> Option<Vec<Parameter>> {
    let nodes = children(list);
    if lang == LangId::C {
        match nodes.as_slice() {
            // `int convert()` は、引数を決めない宣言になる。
            [] => return None,
            [only] if text(*only, source).trim() == "void" => return Some(Vec::new()),
            _ => {}
        }
    }
    let mut found = Vec::new();
    for node in nodes {
        let mut cursor = node.walk();
        let count = match node.kind() {
            // `a, b int` は、1 つの節に名前が並ぶ。名前の無い引数は、型だけを書く。
            "parameter_declaration" if lang == LangId::Go => node
                .children_by_field_name("name", &mut cursor)
                .count()
                .max(1),
            "parameter_declaration" | "formal_parameter" | "parameter" => 1,
            // メソッドの `self` と、型だけを書く `this` は、呼び出しに書かない。
            "self_parameter" | "receiver_parameter" => 0,
            "variadic_parameter" | "variadic_parameter_declaration" | "spread_parameter" => {
                found.push(Parameter::new(Kind::Rest, None));
                0
            }
            _ => return None,
        };
        found.extend(std::iter::repeat_n(
            Parameter::new(Kind::Positional, None),
            count,
        ));
    }
    Some(found)
}

/// 呼び出し `call` に書いた引数。`outer` は `call` を囲む節で、末尾のクロージャを持つことがある。
pub(in crate::engine::impact) fn arguments(
    lang: LangId,
    call: Node<'_>,
    outer: Option<Node<'_>>,
    source: &[u8],
) -> Arguments {
    match lang {
        LangId::Python => python::arguments(call, source),
        LangId::Javascript | LangId::Typescript | LangId::Tsx => js::arguments(call),
        LangId::Ruby => ruby::arguments(call, source),
        LangId::Php => php::arguments(call, source),
        LangId::CSharp => csharp::arguments(call, source),
        LangId::Kotlin => kotlin::call_arguments(call, outer, source),
        LangId::Swift => swift::call_arguments(call, outer, source),
        LangId::Zig => {
            let function = call.child_by_field_name("function");
            let written = children(call).into_iter();
            counted(written.filter(|child| Some(*child) != function))
        }
        LangId::C | LangId::Go | LangId::Java | LangId::Rust => {
            let list = call.child_by_field_name("arguments");
            let written = list.map_or_else(Vec::new, children);
            // `convert(pair())` は、戻り値の数だけ引数を渡す。
            if lang == LangId::Go
                && let [only] = written.as_slice()
                && only.kind() == "call_expression"
            {
                return Arguments::unknown();
            }
            counted(written.into_iter())
        }
        LangId::Cpp | LangId::Bash | LangId::Xojo => Arguments::unknown(),
    }
}

/// 名前を付けずに並べた引数。
fn counted<'t>(written: impl Iterator<Item = Node<'t>>) -> Arguments {
    let mut found = Arguments::default();
    let written: Vec<_> = written
        .filter(|argument| argument.kind() != "attribute_item")
        .collect();
    for argument in &written {
        match argument.kind() {
            // `convert(rates...)`
            "variadic_argument" => found.more_positional = true,
            _ => found.push(None),
        }
    }
    found
}
