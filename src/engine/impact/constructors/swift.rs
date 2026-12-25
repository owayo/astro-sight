//! Swift の `init` と、型を呼び出す式。

use std::collections::{BTreeSet, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::contract::{
    Argument, Arguments, Contract, Kind, MAX_PARAMETERS, Order, Parameter, Rules,
};
use super::{
    Call, CallerFile, Change, Class, Constructor, Index, MAX_INHERITANCE, Meaning, Otherwise,
    Scope, children, compact, enclosing, has_token, lookup, name_of, name_parts, text,
};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

const RULES: Rules = Rules {
    order: Order::Labeled,
    ..Rules::STRICT
};

/// 宣言した型と、その中の型の名前。`extension` は、拡張する型の名前。
fn type_path(outer: &[String], declaration: Node<'_>, source: &[u8]) -> Vec<String> {
    let name = declaration.child_by_field_name("name");
    let parts = name.and_then(|name| name_parts(text(name, source)));
    [outer, &parts.unwrap_or_default()].concat()
}

pub(super) fn classes(root: Node<'_>, source: &[u8]) -> Vec<Class> {
    let mut found = Vec::new();
    let mut open: Vec<(usize, Vec<String>)> = Vec::new();
    let _ = walk_preorder(root, Children::Named, |node, depth| {
        while open.last().is_some_and(|(start, _)| *start >= depth) {
            open.pop();
        }
        match node.kind() {
            "class_declaration" => {
                let outer = open.last().map_or(&[][..], |(_, path)| path);
                let path = type_path(outer, node, source);
                let mut class = Class::new(path.clone(), 0, node);
                class.constructors = initializers(node)
                    .into_iter()
                    .map(|init| constructor(init, source))
                    .collect();
                // 本体に `init` を書かない構造体は、`extension` に書いても、プロパティから作られる。
                if class.constructors.is_empty() && has_token(node, "struct") {
                    class.is_generated = true;
                    let generated = memberwise(node, source).map(Constructor::provided);
                    class.constructors.extend(generated);
                }
                class.otherwise = otherwise(node, source);
                open.push((depth, path));
                found.push(class);
            }
            "function_body" | "computed_property" | "lambda_literal" => {
                return ControlFlow::Continue(Walk::Skip);
            }
            _ => {}
        }
        ControlFlow::<(), _>::Continue(Walk::Descend)
    });
    found
}

fn initializers(declaration: Node<'_>) -> Vec<Node<'_>> {
    let body = declaration.child_by_field_name("body");
    let members = body.map_or_else(Vec::new, children).into_iter();
    members
        .filter(|member| member.kind() == "init_declaration")
        .collect()
}

/// 継承する型か、適合するプロトコル。
fn bases_of(declaration: Node<'_>, source: &[u8]) -> Vec<Option<Vec<String>>> {
    children(declaration)
        .into_iter()
        .filter(|child| child.kind() == "inheritance_specifier")
        .map(|base| name_parts(text(base, source)))
        .collect()
}

fn otherwise(declaration: Node<'_>, source: &[u8]) -> Otherwise {
    if !has_token(declaration, "class") && !has_token(declaration, "actor") {
        return Otherwise::Unknown;
    }
    let bases = bases_of(declaration, source);
    if bases.is_empty() {
        Otherwise::Provided(Contract::empty(RULES))
    } else {
        Otherwise::Inherited(bases)
    }
}

/// 構造体のプロパティから作られる `init`。属性や公開の範囲で変わるものは `None`。
fn memberwise(declaration: Node<'_>, source: &[u8]) -> Option<Contract> {
    let mut parameters = Vec::new();
    let body = declaration.child_by_field_name("body")?;
    let properties = children(body)
        .into_iter()
        .filter(|member| member.kind() == "property_declaration");
    for property in properties {
        let modifiers: String = children(property)
            .iter()
            .filter(|child| child.kind() == "modifiers")
            .map(|modifiers| text(*modifiers, source))
            .collect();
        let has = |word: &str| modifiers.contains(word);
        if has("static") || has("lazy") || property.child_by_field_name("computed_value").is_some()
        {
            continue;
        }
        if has("@") || has("private") {
            return None;
        }
        let has_value = property.child_by_field_name("value").is_some();
        let part = |kind: &str| children(property).into_iter().find(|c| c.kind() == kind);
        let is_constant = part("value_binding_pattern").is_some_and(|p| text(p, source) == "let");
        if is_constant && has_value {
            continue;
        }
        let ty = part("type_annotation").map(|ty| compact(ty, source));
        let ty = ty.unwrap_or_default().trim_start_matches(':').to_owned();
        let mut cursor = property.walk();
        for name in property.children_by_field_name("name", &mut cursor) {
            // 省略できる値の変数は、書かなければ nil になる。
            let is_optional = has_value || !is_constant && ty.ends_with('?');
            parameters.push(
                Parameter::new(Kind::Either, Some(text(name, source)))
                    .typed(Some(ty.clone()))
                    .optional(is_optional),
            );
        }
    }
    Some(Contract {
        rules: RULES,
        parameters,
    })
}

fn constructor(init: Node<'_>, source: &[u8]) -> Constructor {
    let mut parameters: Vec<Parameter> = Vec::new();
    let mut spelling = String::new();
    let mut has_error = false;
    // 引数の無い `init()` でも、同じ行の変更は見る。
    let mut last_row = init.start_position().row;
    let mut cursor = init.walk();
    let mut has_next = cursor.goto_first_child();
    while has_next && cursor.field_name() != Some("body") {
        let node = cursor.node();
        has_error |= node.has_error();
        if node.kind() == "parameter" {
            parameters.push(parameter(node, source));
            spelling.push_str(&compact(node, source));
        } else if cursor.field_name() == Some("default_value")
            && let Some(parameter) = parameters.last_mut()
        {
            // 既定値は、引数の次の兄弟になる。
            parameter.optional = true;
        }
        last_row = node.end_position().row;
        has_next = cursor.goto_next_sibling();
    }
    let modifiers: String = children(init)
        .iter()
        .filter(|child| child.kind() == "modifiers")
        .map(|modifiers| text(*modifiers, source))
        .collect();
    Constructor {
        contract: (!has_error && parameters.len() <= MAX_PARAMETERS).then_some(Contract {
            rules: RULES,
            parameters,
        }),
        spelling,
        // `private` と `fileprivate`。
        scope: if modifiers.contains("private") {
            Scope::Inside
        } else {
            Scope::Outside
        },
        rows: init.start_position().row..=last_row,
        in_header: false,
    }
}

/// 関数 `function` の引数の並び。読み取れなければ `None`。
pub(in crate::engine::impact) fn parameters(function: Node<'_>, source: &[u8]) -> Option<Contract> {
    constructor(function, source).contract
}

/// 関数の呼び出し `call` に書いた引数。`outer` は、`call` を囲む節。
pub(in crate::engine::impact) fn call_arguments(
    call: Node<'_>,
    outer: Option<Node<'_>>,
    source: &[u8],
) -> Arguments {
    let parts = children(call);
    let Some(suffix) = parts.get(1) else {
        return Arguments::unknown();
    };
    let mut found = arguments(*suffix, source);
    found.items.extend(following_closures(call, outer));
    found
}

/// `Rates(1) { ... }` は、`Rates(1)` の結果を呼ぶ形に読まれる。
fn following_closures(call: Node<'_>, outer: Option<Node<'_>>) -> Vec<Argument> {
    let outer = outer.filter(|outer| outer.kind() == "call_expression");
    match outer.map(children).as_deref() {
        Some([inner, closure, ..]) if *inner == call => closures(*closure),
        _ => Vec::new(),
    }
}

fn parameter(node: Node<'_>, source: &[u8]) -> Parameter {
    let field = |name| node.child_by_field_name(name).map(|n| text(n, source));
    let name = field("name");
    let label = field("external_name")
        .or(name)
        .filter(|label| *label != "_");
    let spelling = compact(node, source);
    let ty = spelling.split_once(':').map_or("", |(_, ty)| ty);
    let element = ty.strip_suffix("...");
    let kind = if element.is_some() {
        Kind::Rest
    } else {
        Kind::Either
    };
    let mut parameter = Parameter::new(kind, name).typed(Some(element.unwrap_or(ty).to_owned()));
    parameter.label = label.map(str::to_owned);
    parameter
}

struct LocalType {
    path: Vec<String>,
    bases: Vec<Option<Vec<String>>>,
    has_initializer: bool,
}

pub(super) fn calls(index: &Index, file: &CallerFile<'_>) -> Vec<Call> {
    let source = file.source;
    let mut types: Vec<LocalType> = Vec::new();
    // 開いている型の、深さと番号。
    let mut open: Vec<(usize, usize)> = Vec::new();
    let mut written: Vec<(Callee, Arguments, Node<'_>, Option<usize>)> = Vec::new();
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _ = walk_preorder(file.root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        while open.last().is_some_and(|&(start, _)| start >= depth) {
            open.pop();
        }
        let own = open.last().map(|&(_, class)| class);
        match node.kind() {
            "class_declaration" => {
                let outer = own.map_or(&[][..], |own| &types[own].path);
                let path = type_path(outer, node, source);
                open.push((depth, types.len()));
                types.push(LocalType {
                    path,
                    bases: bases_of(node, source),
                    has_initializer: !initializers(node).is_empty(),
                });
            }
            "call_expression" => {
                if let Some((callee, arguments)) = called(node, &ancestors, source) {
                    written.push((callee, arguments, node, own));
                }
            }
            "constructor_expression" => {
                let ty = node.child_by_field_name("constructed_type");
                let suffix = children(node).last().copied();
                if let (Some(parts), Some(suffix)) =
                    (ty.and_then(|ty| name_parts(text(ty, source))), suffix)
                {
                    let arguments = arguments(suffix, source);
                    written.push((Callee::Type(parts), arguments, node, own));
                }
            }
            // `amounts.map(Rates.init)`。
            "navigation_expression" => {
                let is_called = ancestors.last().is_some_and(|parent| {
                    parent.kind() == "call_expression" && children(*parent).first() == Some(&node)
                });
                if !is_called
                    && text(node, source).ends_with(".init")
                    && let Some(callee @ Callee::Type(_)) = callee(node, source)
                {
                    written.push((callee, Arguments::unknown(), node, own));
                }
            }
            _ => {}
        }
        ancestors.push(node);
        ControlFlow::<(), _>::Continue(Walk::Descend)
    });
    let mut found = Vec::new();
    for (callee, arguments, at, own) in written {
        let own = own.map(|own| &types[own]);
        let (names, reach) = match callee {
            Callee::Type(parts) => (vec![parts], Scope::Outside),
            Callee::Own => (
                own.map(|own| own.path.clone()).into_iter().collect(),
                Scope::Inside,
            ),
            Callee::Base => {
                let bases = own.map_or(&[][..], |own| &own.bases);
                (bases.iter().flatten().cloned().collect(), Scope::Derived)
            }
        };
        let scope = own.map_or(&[][..], |own| &own.path);
        for name in names {
            for change in targets(index, file, &types, scope, name) {
                found.push(Call::new(change, arguments.clone(), reach, at));
            }
        }
    }
    found
}

/// `Rates(1)`・`Rates.init(1)` の呼び出す型と引数。
fn called(call: Node<'_>, ancestors: &[Node<'_>], source: &[u8]) -> Option<(Callee, Arguments)> {
    let parts = children(call);
    let [callee, suffix, ..] = parts.as_slice() else {
        return None;
    };
    let is_implicit = callee.kind() == "prefix_expression" && text(*callee, source) == ".init";
    let ty = if is_implicit {
        Callee::Type(expected_type(ancestors, source)?)
    } else {
        self::callee(*callee, source)?
    };
    let mut arguments = arguments(*suffix, source);
    let closures = following_closures(call, ancestors.last().copied());
    arguments.items.extend(closures);
    Some((ty, arguments))
}

enum Callee {
    Type(Vec<String>),
    /// `self.init` と `Self`。
    Own,
    /// `super.init`。
    Base,
}

/// 呼び出す式の型。値のメソッドの呼び出しも、名前だけでは区別できないので型の経路として返す。
fn callee(node: Node<'_>, source: &[u8]) -> Option<Callee> {
    if !matches!(node.kind(), "simple_identifier" | "navigation_expression") {
        return None;
    }
    let mut parts = name_of(node, source)?;
    let is_initializer = parts.last().is_some_and(|last| last == "init");
    if is_initializer {
        parts.pop();
    }
    match parts.as_slice() {
        [] => None,
        [only] if only == "super" => is_initializer.then_some(Callee::Base),
        [only] if only == "self" => is_initializer.then_some(Callee::Own),
        [only] if only == "Self" => Some(Callee::Own),
        _ => Some(Callee::Type(parts)),
    }
}

/// `let rates: Rates = .init(1)` の、宣言した型。
fn expected_type(ancestors: &[Node<'_>], source: &[u8]) -> Option<Vec<String>> {
    let declaration = ancestors
        .last()
        .filter(|parent| parent.kind() == "property_declaration")?;
    let annotation = children(*declaration)
        .into_iter()
        .find(|child| child.kind() == "type_annotation")?;
    name_parts(text(annotation, source).trim_end_matches(['?', '!']))
}

fn closures(suffix: Node<'_>) -> Vec<Argument> {
    let closures = children(suffix).into_iter();
    closures
        .filter(|child| child.kind() == "lambda_literal")
        .map(|_| Argument::Trailing)
        .collect()
}

/// `suffix` に書いた引数。`Rates.init(_:label:)` のように、ラベルだけを並べたものは読み取れない。
fn arguments(suffix: Node<'_>, source: &[u8]) -> Arguments {
    let mut found = Arguments::default();
    let list = children(suffix)
        .into_iter()
        .find(|child| child.kind() == "value_arguments");
    for argument in list.into_iter().flat_map(children) {
        if argument
            .child_by_field_name("reference_specifier")
            .is_some()
        {
            return Arguments::unknown();
        }
        let label = argument.child_by_field_name("name");
        found.push(label.map(|label| text(label, source)));
    }
    found.items.extend(closures(suffix));
    found
}

/// 型の入れ子 `scope` に書いた `name` を作るときに使う、変更したクラス。
fn targets(
    index: &Index,
    file: &CallerFile<'_>,
    types: &[LocalType],
    scope: &[String],
    name: Vec<String>,
) -> BTreeSet<usize> {
    let mut found = BTreeSet::new();
    let mut seen = HashSet::new();
    let mut pending = vec![name];
    while let Some(parts) = pending.pop() {
        if seen.len() >= MAX_INHERITANCE || !seen.insert(parts.clone()) {
            continue;
        }
        let Some(last) = parts.last() else {
            continue;
        };
        let before = found.len();
        let matched = index
            .named(file, last)
            .filter(|(_, change)| refers_to(index, file, types, scope, &parts, change));
        found.extend(matched.map(|(change, _)| change));
        if found.len() > before {
            continue;
        }
        // このファイルの、自分では `init` を書いていない派生クラス。
        let class = types.iter().find(|ty| ty.path.ends_with(&parts));
        if let Some(class) = class.filter(|class| !class.has_initializer) {
            pending.extend(class.bases.iter().flatten().cloned());
        }
    }
    found
}

fn refers_to(
    index: &Index,
    file: &CallerFile<'_>,
    types: &[LocalType],
    scope: &[String],
    parts: &[String],
    change: &Change,
) -> bool {
    let target = &change.product.path;
    // 別のモジュールの同じ名前の型より、自分のモジュールの型を先に見る。
    let own_module = module_root(file.path);
    let hides = own_module.is_some() && own_module != module_root(&change.file) && {
        let mut files = index.namesakes(file.lang, target).iter();
        files.any(|file| module_root(file) == own_module)
    };
    let is_other = |path: &[String]| types.iter().any(|ty| ty.path == path);
    match lookup(enclosing(scope), parts, target, is_other) {
        Some(meaning) => meaning == Meaning::Target && !hides,
        // `Shop.Rates` の `Shop` は、モジュールの名前のことがある。モジュールは、同じ名前のフォルダに置く。
        None => {
            parts[1..] == **target
                && change
                    .file
                    .split('/')
                    .any(|folder| folder == parts[0].as_str())
        }
    }
}

/// Swift Package Manager のモジュールのフォルダ (`Sources/Shop`)。
fn module_root(path: &str) -> Option<&str> {
    let start = if path.starts_with("Sources/") {
        0
    } else {
        path.find("/Sources/")? + 1
    };
    let name = start + "Sources/".len();
    let end = path[name..].find('/')?;
    Some(&path[..name + end])
}
