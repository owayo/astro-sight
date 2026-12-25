//! 旧新 AST の宣言を対応付け、意味や互換性を判定せず構文の差だけを記録する。

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use crate::language::{LangId, normalize_identifier};
use crate::models::change_evidence::{
    ChangeAnalysis, ChangeEvidence, ChangeUnknownReason, ChangedPart,
};
use crate::models::symbol::{Symbol, SymbolKind, symbol_kind_str};

use super::callable_contract::bound_function;
use super::tree_walk::{Children, Walk, walk_preorder};
use super::{parser, symbols};

type Parts = BTreeMap<ChangedPart, Vec<(String, String)>>;
pub(crate) const MAX_EVIDENCE_SOURCE_BYTES: usize = 1024 * 1024;

pub(crate) struct ChangeEvidenceIndex {
    entries: BTreeMap<(String, String), ChangeEvidence>,
    // 構文差の分類とは独立した、旧側に名前が無い新規宣言の証明。
    added_declarations: BTreeSet<(String, String)>,
    fallback: ChangeUnknownReason,
}

impl ChangeEvidenceIndex {
    pub(crate) fn unavailable() -> Self {
        Self {
            entries: BTreeMap::new(),
            added_declarations: BTreeSet::new(),
            fallback: ChangeUnknownReason::SourceUnavailable,
        }
    }

    pub(crate) fn from_diff(
        file_diff: &str,
        path: &str,
        new_root: Node<'_>,
        new: &[u8],
        lang: LangId,
    ) -> Self {
        if !supported(lang) {
            return Self {
                fallback: ChangeUnknownReason::UnsupportedLanguage,
                ..Self::unavailable()
            };
        }
        if new.len() > MAX_EVIDENCE_SOURCE_BYTES {
            return Self {
                fallback: ChangeUnknownReason::ResourceLimit,
                ..Self::unavailable()
            };
        }
        super::diff::reconstruct_old_source(file_diff, path, new)
            .map(|old| Self::with_new_tree(&old.source, new_root, new, lang))
            .unwrap_or_else(Self::unavailable)
    }

    pub(crate) fn from_sources(old: &[u8], new: &[u8], lang: LangId) -> Self {
        if old.len() > MAX_EVIDENCE_SOURCE_BYTES || new.len() > MAX_EVIDENCE_SOURCE_BYTES {
            return Self {
                fallback: ChangeUnknownReason::ResourceLimit,
                ..Self::unavailable()
            };
        }
        if !supported(lang) {
            return Self {
                fallback: ChangeUnknownReason::UnsupportedLanguage,
                ..Self::unavailable()
            };
        }
        let Ok(new_tree) = parser::parse_source(new, lang) else {
            return Self {
                fallback: ChangeUnknownReason::ParseError,
                ..Self::unavailable()
            };
        };
        Self::with_new_tree(old, new_tree.root_node(), new, lang)
    }

    pub(crate) fn with_new_tree(old: &[u8], new_root: Node<'_>, new: &[u8], lang: LangId) -> Self {
        if old.len() > MAX_EVIDENCE_SOURCE_BYTES || new.len() > MAX_EVIDENCE_SOURCE_BYTES {
            return Self {
                fallback: ChangeUnknownReason::ResourceLimit,
                ..Self::unavailable()
            };
        }
        if !supported(lang) {
            return Self {
                fallback: ChangeUnknownReason::UnsupportedLanguage,
                ..Self::unavailable()
            };
        }
        let Ok(old_tree) = parser::parse_source(old, lang) else {
            return Self {
                fallback: ChangeUnknownReason::ParseError,
                ..Self::unavailable()
            };
        };
        let old_root = old_tree.root_node();
        if old_root.has_error()
            || new_root.has_error()
            || std::str::from_utf8(old).is_err()
            || std::str::from_utf8(new).is_err()
        {
            return Self {
                fallback: ChangeUnknownReason::ParseError,
                ..Self::unavailable()
            };
        }
        let old_parts = declarations(old_root, old, lang);
        let new_parts = declarations(new_root, new, lang);
        let added_declarations =
            proven_added_declarations(old_root, old, new_root, new, lang, &new_parts);
        let mut entries = BTreeMap::new();
        for (key, current) in new_parts {
            let previous = old_parts.get(&key).map(Vec::as_slice).unwrap_or_default();
            let evidence = match (previous, current.as_slice()) {
                (previous, current) if previous.len() > 1 || current.len() > 1 => {
                    ChangeEvidence::unknown(ChangeUnknownReason::DeclarationPairingAmbiguous)
                }
                _ if !supported_declaration_kind(&key.1) => {
                    ChangeEvidence::unknown(ChangeUnknownReason::UnsupportedDeclarationKind)
                }
                ([Some(old)], [Some(new)]) => compare(old, new, lang),
                ([_], [_]) => ChangeEvidence::unknown(ChangeUnknownReason::UnsupportedSyntax),
                _ => ChangeEvidence::unknown(ChangeUnknownReason::DeclarationPairingUnavailable),
            };
            entries.insert(key, evidence);
        }
        Self {
            entries,
            added_declarations,
            fallback: ChangeUnknownReason::DeclarationPairingUnavailable,
        }
    }

    pub(crate) fn proves_added(&self, name: &str, kind: &str, lang: LangId) -> bool {
        self.added_declarations.contains(&(
            normalize_identifier(lang, name).into_owned(),
            kind.to_owned(),
        ))
    }

    pub(crate) fn get(&self, name: &str, kind: &str, lang: LangId) -> ChangeEvidence {
        let name = normalize_identifier(lang, name).into_owned();
        self.entries
            .get(&(name.clone(), kind.to_owned()))
            // API 抽出は JS/TS の const を constant、symbols は variable と呼ぶ。
            .or_else(|| {
                if kind == "constant" {
                    self.entries.get(&(name, "variable".to_owned()))
                } else {
                    None
                }
            })
            .cloned()
            .unwrap_or_else(|| {
                let reason = if self.fallback == ChangeUnknownReason::DeclarationPairingUnavailable
                    && !supported_declaration_kind(kind)
                {
                    ChangeUnknownReason::UnsupportedDeclarationKind
                } else {
                    self.fallback
                };
                ChangeEvidence::unknown(reason)
            })
    }
}

pub(crate) fn has_js_unicode_escape(source: &[u8]) -> bool {
    source.windows(2).any(|bytes| bytes == b"\\u")
}

fn proven_added_declarations(
    old_root: Node<'_>,
    old: &[u8],
    new_root: Node<'_>,
    new: &[u8],
    lang: LangId,
    new_parts: &BTreeMap<(String, String), Vec<Option<Parts>>>,
) -> BTreeSet<(String, String)> {
    if lang == LangId::Python {
        return proven_python_class_additions(old_root, old, new_root, new);
    }
    if !matches!(lang, LangId::Javascript | LangId::Typescript | LangId::Tsx)
        // JS の Unicode escape は normalize_identifier で同一視できない。
        || has_js_unicode_escape(old)
        || has_js_unicode_escape(new)
    {
        return BTreeSet::new();
    }
    let Ok(new_symbols) = symbols::extract_symbols_without_complexity(new_root, new, lang) else {
        return BTreeSet::new();
    };
    let mut new_counts = BTreeMap::<_, usize>::new();
    for symbol in new_symbols {
        *new_counts
            .entry(normalize_identifier(lang, &symbol.name).into_owned())
            .or_default() += 1;
    }
    // 旧側の宣言抽出に依存せず、同名の名前付き葉があれば保留する。
    let mut old_names = BTreeSet::new();
    let _: ControlFlow<()> = walk_preorder(old_root, Children::Named, |node, _| {
        if node.named_child_count() == 0 {
            if let Ok(text) = node.utf8_text(old) {
                old_names.insert(normalize_identifier(lang, text).into_owned());
            }
            return ControlFlow::Continue(Walk::Skip);
        }
        ControlFlow::Continue(Walk::Descend)
    });
    // 名前の無い `module.exports = function () {}` の名前は、葉に現れない。
    let exported = symbols::js_module_exports::ModuleExports::collect(old_root, old).functions;
    old_names.extend(exported.into_iter().map(|function| function.name));
    new_parts
        .iter()
        .filter(|((name, _), parts)| {
            matches!(parts.as_slice(), [Some(_)])
                && new_counts.get(name) == Some(&1)
                && !old_names.contains(name)
        })
        .map(|(key, _)| key.clone())
        .collect()
}

fn proven_python_class_additions(
    old_root: Node<'_>,
    old: &[u8],
    new_root: Node<'_>,
    new: &[u8],
) -> BTreeSet<(String, String)> {
    let Some(old_names) = python_static_names(old_root, old) else {
        return BTreeSet::new();
    };
    if python_static_names(new_root, new).is_none() {
        return BTreeSet::new();
    }
    let mut class_counts = BTreeMap::<String, usize>::new();
    let _: ControlFlow<()> = walk_preorder(new_root, Children::Named, |node, _| {
        if node.kind() == "class_definition"
            && let Some(name) = node.child_by_field_name("name")
            && let Ok(name) = name.utf8_text(new)
        {
            *class_counts.entry(name.to_owned()).or_default() += 1;
        }
        ControlFlow::Continue(Walk::Descend)
    });
    let mut result = BTreeSet::new();
    let mut cursor = new_root.walk();
    for class in new_root.named_children(&mut cursor) {
        if class.kind() != "class_definition" {
            continue;
        }
        let Some(name) = class
            .child_by_field_name("name")
            .and_then(|name| name.utf8_text(new).ok())
        else {
            continue;
        };
        if old_names.contains(name) || class_counts.get(name) != Some(&1) {
            continue;
        }
        result.insert((name.to_owned(), "class".to_owned()));
        let Some(body) = class.child_by_field_name("body") else {
            continue;
        };
        let mut methods = BTreeMap::<String, usize>::new();
        let mut body_cursor = body.walk();
        for statement in body.named_children(&mut body_cursor) {
            if statement.kind() == "function_definition"
                && let Some(method) = statement
                    .child_by_field_name("name")
                    .and_then(|method| method.utf8_text(new).ok())
            {
                *methods.entry(method.to_owned()).or_default() += 1;
            }
        }
        for (method, count) in methods {
            if count == 1 {
                result.insert((format!("{name}.{method}"), "function".to_owned()));
            }
        }
    }
    result
}

// import / 代入を含む旧側の名前をすべて調べ、動的な束縛があれば追加と断定しない。
fn python_static_names(root: Node<'_>, source: &[u8]) -> Option<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let result = walk_preorder(root, Children::Named, |node, _| {
        if node.is_missing()
            || matches!(
                node.kind(),
                "wildcard_import"
                    | "named_expression"
                    | "match_statement"
                    | "type_alias_statement"
                    | "type_parameter"
            )
        {
            return ControlFlow::Break(());
        }
        if node.kind() == "identifier" {
            let Ok(name) = node.utf8_text(source) else {
                return ControlFlow::Break(());
            };
            // Python は識別子を NFKC 正規化する。未正規化の綴りを同一視できない場合は保留する。
            if !name.is_ascii()
                || matches!(
                    name,
                    "__path__"
                        | "__package__"
                        | "__getattr__"
                        | "__dict__"
                        | "__setattr__"
                        | "f_globals"
                        | "__globals__"
                        | "f_locals"
                        | "modules"
                        | "__class__"
                        | "__getattribute__"
                        | "__spec__"
                        | "exec"
                        | "eval"
                        | "globals"
                        | "locals"
                        | "vars"
                        | "setattr"
                        | "__import__"
                        | "__builtins__"
                        | "getattr"
                        | "delattr"
                )
            {
                return ControlFlow::Break(());
            }
            names.insert(name.to_owned());
        }
        ControlFlow::Continue(Walk::Descend)
    });
    matches!(result, ControlFlow::Continue(())).then_some(names)
}

fn supported(lang: LangId) -> bool {
    match lang {
        LangId::Python
        | LangId::Javascript
        | LangId::Typescript
        | LangId::Tsx
        | LangId::Rust
        | LangId::Swift => true,
        LangId::C
        | LangId::Cpp
        | LangId::Go
        | LangId::Php
        | LangId::Java
        | LangId::Kotlin
        | LangId::CSharp
        | LangId::Bash
        | LangId::Ruby
        | LangId::Zig
        | LangId::Xojo => false,
    }
}

fn declarations(
    root: Node<'_>,
    source: &[u8],
    lang: LangId,
) -> BTreeMap<(String, String), Vec<Option<Parts>>> {
    let mut result: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for symbol in
        symbols::extract_symbols_without_complexity(root, source, lang).unwrap_or_default()
    {
        let kind = symbol_kind_str(symbol.kind);
        let parts = supported_declaration_kind(kind)
            .then(|| partition(root, source, &symbol, lang))
            .flatten();
        let name = normalize_identifier(lang, &symbol.name).into_owned();
        // Python のメソッドは所有するクラスの名前を付けたキーだけで対応付ける。名前だけのキーに
        // 入れると、別のクラスへ移したメソッドや、同じ名前のファイル直下の関数と対応付けてしまう。
        if lang != LangId::Python || symbol.container.is_none() {
            result
                .entry((name.clone(), kind.to_owned()))
                .or_default()
                .push(parts.clone());
        }
        if let Some(container) = &symbol.container {
            result
                .entry((format!("{container}.{name}"), kind.to_owned()))
                .or_default()
                .push(parts);
        }
    }
    result
}

fn supported_declaration_kind(kind: &str) -> bool {
    matches!(
        kind,
        "function" | "method" | "variable" | "constant" | "field"
    )
}

fn declaration_kinds(lang: LangId) -> &'static [&'static str] {
    match lang {
        LangId::Swift => &["function_declaration"],
        LangId::Python => &["function_definition", "assignment"],
        LangId::Javascript | LangId::Typescript | LangId::Tsx => &[
            "function_declaration",
            "generator_function_declaration",
            "variable_declarator",
            "assignment_expression",
            "export_statement",
        ],
        LangId::Rust => &[
            "function_item",
            "function_signature_item",
            "const_item",
            "static_item",
        ],
        LangId::C
        | LangId::Cpp
        | LangId::Go
        | LangId::Php
        | LangId::Java
        | LangId::Kotlin
        | LangId::CSharp
        | LangId::Bash
        | LangId::Ruby
        | LangId::Zig
        | LangId::Xojo => &[],
    }
}

fn partition(root: Node<'_>, source: &[u8], symbol: &Symbol, lang: LangId) -> Option<Parts> {
    let mut declaration = root.descendant_for_point_range(
        tree_sitter::Point {
            row: symbol.range.start.line,
            column: symbol.range.start.column,
        },
        tree_sitter::Point {
            row: symbol.range.end.line,
            column: symbol.range.end.column,
        },
    )?;
    if declaration.kind() == "decorated_definition" {
        declaration = declaration.child_by_field_name("definition")?;
    }
    if !declaration_kinds(lang).contains(&declaration.kind()) {
        return None;
    }
    if lang == LangId::Swift {
        let header = super::swift_signature::header(declaration, source)?;
        let mut parts = Parts::new();
        for (part, kind, text) in header.tokens {
            parts
                .entry(part)
                .or_default()
                .push((kind.to_owned(), text.to_owned()));
        }
        for value in header.defaults {
            parts
                .entry(ChangedPart::DefaultValue)
                .or_default()
                .push(("default_value".to_owned(), value.to_owned()));
        }
        let body = declaration.child_by_field_name("body")?;
        append_tokens(
            body,
            source,
            &[(body.start_byte(), body.end_byte(), ChangedPart::Body)],
            false,
            &mut parts,
        );
        return Some(parts);
    }
    let mut span = declaration;
    if let Some(parent) = declaration.parent() {
        if matches!(
            parent.kind(),
            "decorated_definition" | "export_statement" | "expression_statement"
        ) {
            span = parent;
        } else if matches!(
            parent.kind(),
            "lexical_declaration" | "variable_declaration"
        ) {
            let mut cursor = parent.walk();
            if parent
                .named_children(&mut cursor)
                .filter(|node| node.kind() == "variable_declarator")
                .count()
                != 1
            {
                return None;
            }
            span = parent;
            if let Some(export) = parent
                .parent()
                .filter(|node| node.kind() == "export_statement")
            {
                span = export;
            }
        }
    }
    if span.parent().is_none_or(|parent| parent.id() != root.id())
        && !(lang == LangId::Python && python_class_method(declaration, span, root))
    {
        return None;
    }
    let is_function = matches!(symbol.kind, SymbolKind::Function | SymbolKind::Method);
    let binds_value = matches!(
        declaration.kind(),
        "variable_declarator" | "assignment_expression" | "export_statement"
    );
    let function = if is_function && binds_value {
        bound_function(declaration, lang)?
    } else {
        declaration
    };
    let mut ranges = Vec::new();
    let mut parameter_slots = Vec::new();
    if is_function {
        if let Some(body) = function.child_by_field_name("body") {
            ranges.push((body.start_byte(), body.end_byte(), ChangedPart::Body));
        }
        let parameters = function
            .child_by_field_name("parameters")
            .or_else(|| function.child_by_field_name("parameter"))?;
        ranges.push((
            parameters.start_byte(),
            parameters.end_byte(),
            ChangedPart::Params,
        ));
        let mut cursor = parameters.walk();
        for (slot, parameter) in parameters
            .named_children(&mut cursor)
            .filter(|node| !node.is_extra())
            .enumerate()
        {
            if let Some(ty) = parameter.child_by_field_name("type") {
                ranges.push(annotation_range(ty, ChangedPart::ParamAnnotation));
                parameter_slots.push((ChangedPart::ParamAnnotation, slot));
            }
            if let Some(value) = parameter.child_by_field_name("value") {
                ranges.push(annotation_range(value, ChangedPart::DefaultValue));
                parameter_slots.push((ChangedPart::DefaultValue, slot));
            }
        }
        if let Some(ty) = function.child_by_field_name("return_type") {
            ranges.push(annotation_range(ty, ChangedPart::ReturnAnnotation));
        }
    } else {
        if let Some(value) = declaration
            .child_by_field_name("value")
            .or_else(|| declaration.child_by_field_name("right"))
        {
            ranges.push((
                value.start_byte(),
                value.end_byte(),
                ChangedPart::Initializer,
            ));
        }
        if let Some(ty) = declaration.child_by_field_name("type") {
            ranges.push(annotation_range(ty, ChangedPart::ReferencedType));
        }
    }
    let mut cursor = span.walk();
    for child in span.named_children(&mut cursor) {
        if child.kind() == "decorator" {
            ranges.push((child.start_byte(), child.end_byte(), ChangedPart::Decorator));
        }
    }
    let mut cursor = declaration.walk();
    for child in declaration.named_children(&mut cursor) {
        if child.kind() == "visibility_modifier" {
            ranges.push((
                child.start_byte(),
                child.end_byte(),
                ChangedPart::Visibility,
            ));
        }
    }
    let mut parts = Parts::new();
    for (part, slot) in parameter_slots {
        parts
            .entry(part)
            .or_default()
            .push(("parameter_slot".to_owned(), slot.to_string()));
    }
    append_tokens(span, source, &ranges, lang == LangId::Python, &mut parts);
    // Rust の属性は宣言の兄弟。直前の属性も比較し、注釈だけという誤った証明を防ぐ。
    if lang == LangId::Rust {
        let mut previous = declaration.prev_named_sibling();
        while let Some(node) = previous {
            if node.kind() == "attribute_item" {
                let mut tokens = Parts::new();
                append_tokens(
                    node,
                    source,
                    &[(node.start_byte(), node.end_byte(), ChangedPart::Decorator)],
                    false,
                    &mut tokens,
                );
                let mut attributes: Vec<_> = tokens.into_values().flatten().collect();
                attributes.append(parts.entry(ChangedPart::Decorator).or_default());
                parts.insert(ChangedPart::Decorator, attributes);
            } else if !node.is_extra() {
                break;
            }
            previous = node.prev_named_sibling();
        }
    }
    Some(parts)
}

/// Python のファイル直下のクラス (decorator 付きを含む) の本体に直接書いたメソッドか。
/// 別のクラス・関数・条件の中のクラスのメソッドは含めない。
fn python_class_method(declaration: Node<'_>, span: Node<'_>, root: Node<'_>) -> bool {
    if declaration.kind() != "function_definition" {
        return false;
    }
    let Some(class) = span
        .parent()
        .filter(|body| body.kind() == "block")
        .and_then(|body| body.parent())
        .filter(|class| class.kind() == "class_definition")
    else {
        return false;
    };
    let outer = class
        .parent()
        .filter(|parent| parent.kind() == "decorated_definition")
        .unwrap_or(class);
    outer
        .parent()
        .is_some_and(|parent| parent.id() == root.id())
}

fn annotation_range(node: Node<'_>, part: ChangedPart) -> (usize, usize, ChangedPart) {
    let mut previous = node.prev_sibling();
    while previous.is_some_and(|node| node.is_extra()) {
        previous = previous.and_then(|node| node.prev_sibling());
    }
    let start = previous
        .filter(|previous| matches!(previous.kind(), ":" | "->" | "="))
        .map_or(node.start_byte(), |previous| previous.start_byte());
    (start, node.end_byte(), part)
}

/// 宣言の葉の字句を、それを含む最も狭い範囲の区分へ順に積む。
///
/// `blocks` (Python) では、字下げが作るブロックの入れ子と文の区切りも印の字句として積む。
/// 葉の並びが同じでも、`run()` を `if` の外へ戻す変更や、文の区切りの移動 (`a` と `(b)(c)` を
/// `a(b)` と `(c)` にする) は実行する内容を変えるため。文字列の中身 (`string_content`) は
/// エスケープの子を持つと地の文字が葉に現れないので、範囲全体を 1 つの字句にする。
fn append_tokens(
    root: Node<'_>,
    source: &[u8],
    ranges: &[(usize, usize, ChangedPart)],
    blocks: bool,
    parts: &mut Parts,
) {
    let mut ordered_ranges = ranges.to_vec();
    ordered_ranges
        .sort_unstable_by_key(|&(start, end, part)| (start, std::cmp::Reverse(end), part));
    let enclosing = |start: usize, end: usize| {
        ranges
            .iter()
            .filter(|(from, to, _)| *from <= start && end <= *to)
            .min_by_key(|(from, to, _)| to - from)
            .map_or(ChangedPart::OtherDeclaration, |(_, _, part)| *part)
    };
    let mut next_range = 0;
    let mut active_ranges = Vec::new();
    // 開いているブロックの深さと区分。後から訪れたノードの深さで閉じる。
    let mut open_blocks: Vec<(usize, ChangedPart)> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::All, |node, depth| {
        while let Some(&(open, part)) = open_blocks.last()
            && open >= depth
        {
            open_blocks.pop();
            parts
                .entry(part)
                .or_default()
                .push(("block".to_owned(), "}".to_owned()));
        }
        if node.is_extra() {
            return ControlFlow::Continue(Walk::Skip);
        }
        if blocks {
            if node.is_named()
                && open_blocks
                    .last()
                    .is_some_and(|&(open, _)| open + 1 == depth)
            {
                parts
                    .entry(enclosing(node.start_byte(), node.end_byte()))
                    .or_default()
                    .push(("statement".to_owned(), String::new()));
            }
            if node.kind() == "block" {
                let part = enclosing(node.start_byte(), node.end_byte());
                parts
                    .entry(part)
                    .or_default()
                    .push(("block".to_owned(), "{".to_owned()));
                open_blocks.push((depth, part));
            }
        }
        let atomic = node.kind() == "string_content";
        if node.child_count() == 0 || atomic {
            while let Some(&(start, end, part)) = ordered_ranges.get(next_range)
                && start <= node.start_byte()
            {
                active_ranges.push((start, end, part));
                next_range += 1;
            }
            active_ranges.retain(|&(_, end, _)| end >= node.end_byte());
            let part = active_ranges
                .iter()
                .filter(|(start, end, _)| *start <= node.start_byte() && node.end_byte() <= *end)
                .min_by_key(|(start, end, _)| end - start)
                .map_or_else(
                    || match node.kind() {
                        "export"
                        | "default"
                        | "visibility_modifier"
                        | "public"
                        | "private"
                        | "protected" => ChangedPart::Visibility,
                        _ => ChangedPart::OtherDeclaration,
                    },
                    |(_, _, part)| *part,
                );
            if let Ok(text) = node.utf8_text(source) {
                parts
                    .entry(part)
                    .or_default()
                    .push((node.kind().to_owned(), text.to_owned()));
            }
            if atomic {
                return ControlFlow::Continue(Walk::Skip);
            }
        }
        ControlFlow::Continue(Walk::Descend)
    });
    for (_, part) in open_blocks.into_iter().rev() {
        parts
            .entry(part)
            .or_default()
            .push(("block".to_owned(), "}".to_owned()));
    }
}

fn compare(old: &Parts, new: &Parts, lang: LangId) -> ChangeEvidence {
    let changed_parts: Vec<_> = old
        .keys()
        .chain(new.keys())
        .copied()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .filter(|part| old.get(part) != new.get(part))
        .collect();
    let annotation_only = !changed_parts.is_empty()
        && changed_parts.iter().all(|part| {
            matches!(
                part,
                ChangedPart::ReturnAnnotation
                    | ChangedPart::ParamAnnotation
                    | ChangedPart::ReferencedType
            )
        });
    let call_shape_unchanged = if !old.contains_key(&ChangedPart::Params)
        || !new.contains_key(&ChangedPart::Params)
        || old.contains_key(&ChangedPart::Decorator)
        || new.contains_key(&ChangedPart::Decorator)
        || changed_parts.contains(&ChangedPart::OtherDeclaration)
    {
        None
    } else {
        // Swift は既定値の有無と位置を Params の = で比較済み。
        Some(
            !changed_parts.contains(&ChangedPart::Params)
                && (lang == LangId::Swift || !changed_parts.contains(&ChangedPart::DefaultValue)),
        )
    };
    ChangeEvidence {
        analysis: ChangeAnalysis::Known,
        changed_parts,
        annotation_only: Some(annotation_only),
        call_shape_unchanged,
        unknown_reason: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evidence_python_added_classes_keep_method_owners_distinct() {
        let old = "class _Trail:\n    def join(self, part):\n        return part\n";
        let new = "class _Trail:\n    def join(self, part, origin):\n        return origin + part\n\nclass _Bundle:\n    def join(self, part, origin):\n        return origin + part\n";
        let proof =
            ChangeEvidenceIndex::from_sources(old.as_bytes(), new.as_bytes(), LangId::Python);
        assert!(proof.proves_added("_Bundle", "class", LangId::Python));
        assert!(proof.proves_added("_Bundle.join", "function", LangId::Python));
        assert!(!proof.proves_added("_Trail", "class", LangId::Python));
        assert!(!proof.proves_added("_Trail.join", "function", LangId::Python));
        assert!(!proof.proves_added("join", "function", LangId::Python));
    }

    #[test]
    fn evidence_python_added_class_requires_absent_static_old_binding() {
        let class = "\nclass Counter:\n    def count(self):\n        return 0\n";
        for old in [
            "from collections import Counter\n",
            "from collections import Counter as Counter\n",
            "Counter = other\n",
            "Counter: object\n",
            "class Counter:\n    pass\n",
            "def Counter():\n    return other\n",
            "if flag:\n    Counter = other\n",
            "Ｃｏｕｎｔｅｒ = other\n",
        ] {
            let new = format!("{old}{class}");
            let proof =
                ChangeEvidenceIndex::from_sources(old.as_bytes(), new.as_bytes(), LangId::Python);
            assert!(
                !proof.proves_added("Counter", "class", LangId::Python),
                "{old}"
            );
            assert!(
                !proof.proves_added("Counter.count", "function", LangId::Python),
                "{old}"
            );
        }
        for hazard in [
            "from library import *\n",
            "exec(code)\n",
            "eval(code)\n",
            "globals().update(values)\n",
            "locals().update(values)\n",
            "vars().update(values)\n",
            "setattr(module, name, value)\n",
            "value.__dict__.update(values)\n",
            "def __getattr__(name):\n    return other\n",
            "value.__globals__.update(values)\n",
            "value.f_globals.update(values)\n",
            "__builtins__[\"exec\"](\"class Counter: pass\")\n",
            "getattr(__builtins__, \"exec\")(\"class Counter: pass\")\n",
        ] {
            for (old_hazard, new_hazard) in [(true, false), (false, true), (true, true)] {
                let old = if old_hazard { hazard } else { "value = 0\n" };
                let new = format!("{}{class}", if new_hazard { hazard } else { "value = 0\n" });
                let proof = ChangeEvidenceIndex::from_sources(
                    old.as_bytes(),
                    new.as_bytes(),
                    LangId::Python,
                );
                assert!(
                    !proof.proves_added("Counter", "class", LangId::Python),
                    "{old_hazard}: {hazard}"
                );
            }
        }
    }

    #[test]
    fn evidence_python_added_class_rejects_ambiguous_or_indirect_declarations() {
        for new in [
            "class Counter:\n    pass\nclass Counter:\n    pass\n",
            "class Counter:\n    pass\nclass Holder:\n    class Counter:\n        pass\n",
            "@decorate\nclass Counter:\n    pass\n",
            "if flag:\n    class Counter:\n        pass\n",
        ] {
            let proof = ChangeEvidenceIndex::from_sources(b"", new.as_bytes(), LangId::Python);
            assert!(
                !proof.proves_added("Counter", "class", LangId::Python),
                "{new}"
            );
        }
        let new = "class Counter:\n    def count(self):\n        return 0\n    def count(self, required):\n        return required\n";
        let proof = ChangeEvidenceIndex::from_sources(b"", new.as_bytes(), LangId::Python);
        assert!(proof.proves_added("Counter", "class", LangId::Python));
        assert!(!proof.proves_added("Counter.count", "function", LangId::Python));
    }

    #[test]
    fn evidence_python_added_class_keeps_unavailable_sources_unproven() {
        let new = b"class Counter:\n    def count(self):\n        return 0\n";
        let oversized = vec![b' '; MAX_EVIDENCE_SOURCE_BYTES + 1];
        for proof in [
            ChangeEvidenceIndex::unavailable(),
            ChangeEvidenceIndex::from_sources(b"class Broken(\n", new, LangId::Python),
            ChangeEvidenceIndex::from_sources(b"", b"class Counter(\n", LangId::Python),
            ChangeEvidenceIndex::from_sources(&oversized, new, LangId::Python),
            ChangeEvidenceIndex::from_sources(b"", &oversized, LangId::Python),
        ] {
            assert!(!proof.proves_added("Counter", "class", LangId::Python));
            assert!(!proof.proves_added("Counter.count", "function", LangId::Python));
        }
    }

    #[test]
    fn evidence_python_added_class_node_kinds_exist() {
        let language = LangId::Python.ts_language();
        for kind in [
            "class_definition",
            "function_definition",
            "identifier",
            "wildcard_import",
            "named_expression",
            "match_statement",
            "type_alias_statement",
            "type_parameter",
        ] {
            assert!(
                (0..language.node_kind_count())
                    .any(|id| language.node_kind_for_id(id as u16) == Some(kind)),
                "{kind}"
            );
        }
    }

    fn evidence(lang: LangId, old: &str, new: &str, name: &str, kind: &str) -> ChangeEvidence {
        ChangeEvidenceIndex::from_sources(old.as_bytes(), new.as_bytes(), lang)
            .get(name, kind, lang)
    }

    #[test]
    fn evidence_python_return_annotation_and_mixed_body() {
        let old = "def enabled(value):\n    return bool(value)\n";
        let annotation = "def enabled(value) -> bool:\n    return bool(value)\n";
        let proof = evidence(LangId::Python, old, annotation, "enabled", "function");
        assert_eq!(proof.changed_parts, [ChangedPart::ReturnAnnotation]);
        assert_eq!(proof.annotation_only, Some(true));
        assert_eq!(proof.call_shape_unchanged, Some(true));
        let mixed = annotation.replace("bool(value)", "not value");
        let proof = evidence(LangId::Python, old, &mixed, "enabled", "function");
        assert_eq!(
            proof.changed_parts,
            [ChangedPart::ReturnAnnotation, ChangedPart::Body]
        );
        assert_eq!(proof.annotation_only, Some(false));
    }

    #[test]
    fn evidence_python_params_defaults_and_decorator_are_distinct() {
        let old = "def enabled(value):\n    return bool(value)\n";
        let typed = "def enabled(value: int):\n    return bool(value)\n";
        let proof = evidence(LangId::Python, old, typed, "enabled", "function");
        assert_eq!(proof.changed_parts, [ChangedPart::ParamAnnotation]);
        assert_eq!(proof.annotation_only, Some(true));
        let defaulted = "def enabled(value: int = 1):\n    return bool(value)\n";
        let proof = evidence(LangId::Python, typed, defaulted, "enabled", "function");
        assert_eq!(proof.changed_parts, [ChangedPart::DefaultValue]);
        assert_eq!(proof.call_shape_unchanged, Some(false));
        let decorated = format!("@wrapper\n{typed}");
        let proof = evidence(LangId::Python, old, &decorated, "enabled", "function");
        assert_eq!(
            proof.changed_parts,
            [ChangedPart::ParamAnnotation, ChangedPart::Decorator]
        );
        assert_eq!(proof.annotation_only, Some(false));
        assert_eq!(proof.call_shape_unchanged, None);
        let renamed = typed.replace("value", "input");
        assert!(
            evidence(LangId::Python, typed, &renamed, "enabled", "function")
                .changed_parts
                .contains(&ChangedPart::Params)
        );
        let proof = evidence(
            LangId::Python,
            "def enabled(x: int, y):\n    return x\n",
            "def enabled(x, y: int):\n    return x\n",
            "enabled",
            "function",
        );
        assert_eq!(proof.changed_parts, [ChangedPart::ParamAnnotation]);
        assert_eq!(proof.annotation_only, Some(true));
    }

    /// モジュール直下のクラスの本体に直接書いたメソッドは、関数と同じ区切りで比べる (Issue #730)。
    #[test]
    fn evidence_python_top_level_class_methods_are_compared() {
        let old =
            "class Meter:\n    def scale(self, value: str) -> str:\n        return value * 2\n";
        for (old, new) in [
            (old.to_owned(), old.replace("value: str", "value: int")),
            (
                old.replace("def scale", "async def scale"),
                old.replace("def scale", "async def scale")
                    .replace("value: str", "value: int"),
            ),
            (
                format!("@dataclass\n{old}"),
                format!("@dataclass\n{}", old.replace("value: str", "value: int")),
            ),
        ] {
            let proof = evidence(LangId::Python, &old, &new, "Meter.scale", "function");
            assert_eq!(proof.analysis, ChangeAnalysis::Known, "{new}");
            assert_eq!(proof.changed_parts, [ChangedPart::ParamAnnotation], "{new}");
            assert_eq!(proof.annotation_only, Some(true), "{new}");
            assert_eq!(proof.call_shape_unchanged, Some(true), "{new}");
        }
        let old = "class Meter:\n    def scale(self, value):\n        return value * 2\n";
        let proof = evidence(
            LangId::Python,
            old,
            &old.replace("value", "amount"),
            "Meter.scale",
            "function",
        );
        assert_eq!(
            proof.changed_parts,
            [ChangedPart::Params, ChangedPart::Body]
        );
        assert_eq!(proof.annotation_only, Some(false));
        assert_eq!(proof.call_shape_unchanged, Some(false));
        // decorator 付きのメソッドは呼び出しの形を断定しない。
        let old = "class Meter:\n    @staticmethod\n    def scale(value: str) -> str:\n        return value * 2\n";
        let proof = evidence(
            LangId::Python,
            old,
            &old.replace("value: str", "value: int"),
            "Meter.scale",
            "function",
        );
        assert_eq!(proof.changed_parts, [ChangedPart::ParamAnnotation]);
        assert_eq!(proof.call_shape_unchanged, None);
        // ほかの入れ子のメソッドは、従来どおり比べない。
        for nested in [
            "class Outer:\n    class Meter:\n        def scale(self, value: str) -> str:\n            return value\n",
            "def build():\n    class Meter:\n        def scale(self, value: str) -> str:\n            return value\n    return Meter\n",
            "if flag:\n    class Meter:\n        def scale(self, value: str) -> str:\n            return value\n",
        ] {
            let proof = evidence(
                LangId::Python,
                nested,
                &nested.replace("value: str", "value: int"),
                "Meter.scale",
                "function",
            );
            assert_eq!(
                proof.unknown_reason,
                Some(ChangeUnknownReason::UnsupportedSyntax),
                "{nested}"
            );
        }
    }

    /// Python のメソッドは所有するクラスごとに対応付ける。別のクラスに同じ名前のメソッドが
    /// あっても曖昧にせず、別のクラスへ移したメソッドを移す前のメソッドと比べない (Issue #730)。
    #[test]
    fn evidence_python_methods_pair_with_their_owner() {
        let method = "    def scale(self, value: str) -> str:\n        return value\n";
        let old = format!(
            "class Meter:\n{method}\n\nclass Gauge:\n{method}\n\ndef scale(value):\n    return value\n"
        );
        let new = old.replacen("value: str", "value: int", 1);
        let proof = evidence(LangId::Python, &old, &new, "Meter.scale", "function");
        assert_eq!(proof.changed_parts, [ChangedPart::ParamAnnotation]);
        assert_eq!(proof.annotation_only, Some(true));
        let proof = evidence(LangId::Python, &old, &new, "Gauge.scale", "function");
        assert_eq!(proof.analysis, ChangeAnalysis::Known);
        assert!(proof.changed_parts.is_empty());
        // ファイル直下の同じ名前の関数は、メソッドと対応付けない。
        let proof = evidence(LangId::Python, &old, &new, "scale", "function");
        assert_eq!(proof.analysis, ChangeAnalysis::Known);
        assert!(proof.changed_parts.is_empty());
        // `Meter.scale` を `Gauge` へ移して注釈も変えても、注釈だけの変更とはみなさない。
        let old = format!("class Meter:\n{method}\n\nclass Gauge:\n    pass\n");
        let new = format!(
            "class Meter:\n    pass\n\n\nclass Gauge:\n{}",
            method.replace("value: str", "value: int")
        );
        let proof = evidence(LangId::Python, &old, &new, "Gauge.scale", "function");
        assert_eq!(
            proof.unknown_reason,
            Some(ChangeUnknownReason::DeclarationPairingUnavailable)
        );
        assert_eq!(proof.annotation_only, None);
    }

    /// Python の文字列の中身と、字下げが作るブロックの入れ子・文の区切りも比べる (Issue #730)。
    #[test]
    fn evidence_python_compares_string_contents_and_block_structure() {
        for (name, old, new, expected) in [
            (
                "scale",
                "def scale(x: str = \"a\\n\"):\n    return x\n",
                "def scale(x: bytes = \"b\\n\"):\n    return x\n",
                [ChangedPart::ParamAnnotation, ChangedPart::DefaultValue],
            ),
            (
                "Meter.scale",
                "class Meter:\n    def scale(self, x: str = \"a\\n\"):\n        return x\n",
                "class Meter:\n    def scale(self, x: bytes = \"b\\n\"):\n        return x\n",
                [ChangedPart::ParamAnnotation, ChangedPart::DefaultValue],
            ),
            (
                "run",
                "def run(ready: bool):\n    if ready:\n        prepare()\n        go()\n",
                "def run(ready: int):\n    if ready:\n        prepare()\n    go()\n",
                [ChangedPart::ParamAnnotation, ChangedPart::Body],
            ),
            (
                "Meter.run",
                "class Meter:\n    def run(self, ready: bool):\n        if ready:\n            prepare()\n            go()\n",
                "class Meter:\n    def run(self, ready: int):\n        if ready:\n            prepare()\n        go()\n",
                [ChangedPart::ParamAnnotation, ChangedPart::Body],
            ),
            (
                "run",
                "def run(x: int):\n    a\n    (b)(c)\n",
                "def run(x: str):\n    a(b)\n    (c)\n",
                [ChangedPart::ParamAnnotation, ChangedPart::Body],
            ),
        ] {
            let proof = evidence(LangId::Python, old, new, name, "function");
            assert_eq!(proof.changed_parts, expected, "{new}");
            assert_eq!(proof.annotation_only, Some(false), "{new}");
        }
        // 字下げの幅とコメントだけの変更は、構文の差にしない。
        let proof = evidence(
            LangId::Python,
            "def run(ready: bool):\n    if ready:\n        go()\n",
            "def run(ready: int):\n  if ready:\n      # note\n      go()\n",
            "run",
            "function",
        );
        assert_eq!(proof.changed_parts, [ChangedPart::ParamAnnotation]);
        assert_eq!(proof.annotation_only, Some(true));
    }

    #[test]
    fn evidence_body_initializer_and_visibility() {
        let rust = "pub fn enabled(value: u32) -> bool { value > 0 }\n";
        let proof = evidence(
            LangId::Rust,
            rust,
            &rust.replace("u32", "u64"),
            "enabled",
            "function",
        );
        assert_eq!(proof.changed_parts, [ChangedPart::ParamAnnotation]);
        assert_eq!(proof.annotation_only, Some(true));
        assert_eq!(proof.call_shape_unchanged, Some(true));
        let old = "export function enabled(value: number): boolean { return value > 0; }\n";
        let new = old.replace("value > 0", "value >= 0");
        let proof = evidence(LangId::Typescript, old, &new, "enabled", "function");
        assert_eq!(proof.changed_parts, [ChangedPart::Body]);
        assert_eq!(proof.annotation_only, Some(false));
        assert_eq!(proof.call_shape_unchanged, Some(true));
        let old = "pub const FLAG: bool = true;\n";
        let new = "const FLAG: bool = false;\n";
        let proof = evidence(LangId::Rust, old, new, "FLAG", "constant");
        assert_eq!(
            proof.changed_parts,
            [ChangedPart::Visibility, ChangedPart::Initializer]
        );
        assert_eq!(proof.call_shape_unchanged, None);
        let old = "export const FLAG: boolean = true;\n";
        let proof = evidence(
            LangId::Typescript,
            old,
            &old.replace("true", "false"),
            "FLAG",
            "constant",
        );
        assert_eq!(proof.changed_parts, [ChangedPart::Initializer]);
        let old = "export function enabled(value) { return value > 0; }\n";
        let proof = evidence(
            LangId::Javascript,
            old,
            &old.replace("> 0", ">= 0"),
            "enabled",
            "function",
        );
        assert_eq!(proof.changed_parts, [ChangedPart::Body]);
    }

    #[test]
    fn evidence_unknown_is_explicit_and_attributes_do_not_prove_call_shape() {
        let old = "def enabled(value):\n    return value\n";
        let broken = "def enabled(value -> bool:\n    return value\n";
        let proof = evidence(LangId::Python, old, broken, "enabled", "function");
        assert_eq!(proof.analysis, ChangeAnalysis::Unknown);
        assert_eq!(proof.unknown_reason, Some(ChangeUnknownReason::ParseError));
        let json = serde_json::to_value(proof).unwrap();
        assert!(json.as_object().unwrap().contains_key("annotation_only"));
        assert!(
            json.as_object()
                .unwrap()
                .contains_key("call_shape_unchanged")
        );
        assert_eq!(json["annotation_only"], serde_json::Value::Null);
        assert_eq!(json["call_shape_unchanged"], serde_json::Value::Null);
        let rust = "#[inline]\npub fn enabled(value: u32) -> bool { value > 0 }\n";
        let proof = evidence(
            LangId::Rust,
            rust,
            &rust.replace("bool", "u8"),
            "enabled",
            "function",
        );
        assert_eq!(proof.changed_parts, [ChangedPart::ReturnAnnotation]);
        assert_eq!(proof.call_shape_unchanged, None);
        let duplicate = format!("{old}\n{old}");
        let proof = evidence(
            LangId::Python,
            &duplicate,
            &duplicate,
            "enabled",
            "function",
        );
        assert_eq!(
            proof.unknown_reason,
            Some(ChangeUnknownReason::DeclarationPairingAmbiguous)
        );
        let proof = evidence(
            LangId::Go,
            "package x\nfunc enabled() {}",
            "package x\nfunc enabled() { return }",
            "enabled",
            "function",
        );
        assert_eq!(
            proof.unknown_reason,
            Some(ChangeUnknownReason::UnsupportedLanguage)
        );
    }

    #[test]
    fn evidence_distinguishes_duplicate_and_unmatched_declarations() {
        let single = "export interface Shape { width: number; }";
        let duplicate =
            "export interface Shape { width: number; }\nexport interface Shape { height: number; }";
        for lang in [LangId::Typescript, LangId::Tsx] {
            for (old, new) in [(single, duplicate), (duplicate, single)] {
                let proof = evidence(lang, old, new, "Shape", "trait");
                assert_eq!(
                    proof.unknown_reason,
                    Some(ChangeUnknownReason::DeclarationPairingAmbiguous)
                );
            }
            let proof = evidence(
                lang,
                "export function count() { return 1; }",
                "export const count = 2;",
                "count",
                "variable",
            );
            assert_eq!(
                proof.unknown_reason,
                Some(ChangeUnknownReason::DeclarationPairingUnavailable)
            );
        }
    }

    #[test]
    fn evidence_node_kinds_exist_in_supported_grammars() {
        for &lang in LangId::ALL_TREE_SITTER {
            let grammar = lang.ts_language();
            for &kind in declaration_kinds(lang) {
                assert!(
                    (0..grammar.node_kind_count())
                        .any(|index| grammar.node_kind_for_id(index as u16) == Some(kind)),
                    "{lang}: {kind}"
                );
            }
        }
    }

    #[test]
    fn evidence_limits_and_literal_contents_are_preserved() {
        let oversized = vec![b' '; MAX_EVIDENCE_SOURCE_BYTES + 1];
        let proof = ChangeEvidenceIndex::from_sources(&oversized, b"", LangId::Python).get(
            "enabled",
            "function",
            LangId::Python,
        );
        assert_eq!(
            proof.unknown_reason,
            Some(ChangeUnknownReason::ResourceLimit)
        );
        assert_eq!(proof.annotation_only, None);
        let old = "def enabled(value):\n    return 'a b'\n";
        let formatted = "def enabled( value ):\n    # comment\n    return 'a b'\n";
        let proof = evidence(LangId::Python, old, formatted, "enabled", "function");
        assert!(proof.changed_parts.is_empty(), "{proof:?}");
        assert_eq!(proof.annotation_only, Some(false));
        let proof = evidence(
            LangId::Python,
            old,
            &old.replace("a b", "a  b"),
            "enabled",
            "function",
        );
        assert_eq!(proof.changed_parts, [ChangedPart::Body]);
    }

    #[test]
    fn evidence_added_declaration_requires_old_name_absence_and_unique_new_binding() {
        let new = b"let starts = 0;\nexport function attach() { starts += 1; }\n";
        for lang in [LangId::Javascript, LangId::Typescript, LangId::Tsx] {
            let index =
                ChangeEvidenceIndex::from_sources(b"export function attach() {}\n", new, lang);
            assert!(index.proves_added("starts", "variable", lang));
            assert!(!index.proves_added("attach", "function", lang));
        }
        for old in [
            "let starts = 1;\n",
            "let starts = 1;\nlet starts = 2;\n",
            "function starts() {}\n",
            "class starts {}\n",
            "import { starts } from './counter';\n",
            "const { starts } = counter;\n",
            "const [starts] = counter;\n",
            "declare let starts: number;\n",
            "function attach(starts: number) {}\n",
            "let \\u0073tarts = 1;\n",
        ] {
            let index = ChangeEvidenceIndex::from_sources(old.as_bytes(), new, LangId::Typescript);
            assert!(
                !index.proves_added("starts", "variable", LangId::Typescript),
                "{old}"
            );
        }
        for new in [
            "let starts = 0;\nlet starts = 1;\n",
            "let starts = 0;\nclass starts {}\n",
            "let starts = 0;\nfunction attach() { let starts = 1; }\n",
            "let starts = 0;\nconst { starts } = counter;\n",
            "let starts = 0;\nlet \\u0073tarts = 1;\n",
            "function attach() { let starts = 0; }\n",
        ] {
            let index = ChangeEvidenceIndex::from_sources(b"", new.as_bytes(), LangId::Typescript);
            assert!(
                !index.proves_added("starts", "variable", LangId::Typescript),
                "{new}"
            );
        }
    }

    #[test]
    fn evidence_added_declaration_keeps_unavailable_parse_error_and_resource_limit_unknown() {
        let new = b"let starts = 0;\n";
        let oversized = vec![b' '; MAX_EVIDENCE_SOURCE_BYTES + 1];
        for (index, reason) in [
            (
                ChangeEvidenceIndex::unavailable(),
                ChangeUnknownReason::SourceUnavailable,
            ),
            (
                ChangeEvidenceIndex::from_sources(b"let starts = (", new, LangId::Typescript),
                ChangeUnknownReason::ParseError,
            ),
            (
                ChangeEvidenceIndex::from_sources(b"", b"let starts = (", LangId::Typescript),
                ChangeUnknownReason::ParseError,
            ),
            (
                ChangeEvidenceIndex::from_sources(&oversized, new, LangId::Typescript),
                ChangeUnknownReason::ResourceLimit,
            ),
            (
                ChangeEvidenceIndex::from_sources(b"", &oversized, LangId::Typescript),
                ChangeUnknownReason::ResourceLimit,
            ),
        ] {
            assert!(!index.proves_added("starts", "variable", LangId::Typescript));
            assert_eq!(
                index
                    .get("starts", "variable", LangId::Typescript)
                    .unknown_reason,
                Some(reason)
            );
        }
        let new_tree = parser::parse_source(new, LangId::Typescript).unwrap();
        let index = ChangeEvidenceIndex::from_diff(
            "--- a/events.ts\n+++ b/events.ts\n@@ -1 +1 @@\n-old\n+different\n",
            "events.ts",
            new_tree.root_node(),
            new,
            LangId::Typescript,
        );
        assert!(!index.proves_added("starts", "variable", LangId::Typescript));
        assert_eq!(
            index
                .get("starts", "variable", LangId::Typescript)
                .unknown_reason,
            Some(ChangeUnknownReason::SourceUnavailable)
        );
    }
}
