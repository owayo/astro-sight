//! 注釈・属性の付け外しが、既存の呼び出しに与える影響。
//!
//! 知らない注釈は、関数を差し替えたり、引数の名前を外の契約に使ったりしうるので、契約に含める。
//! 警告を出すもの (`@Deprecated` や `[[nodiscard]]`) も、警告をエラーにするビルドでは呼び出しを通らなく
//! するので、契約に含める。

use std::ops::ControlFlow;

use tree_sitter::Node;

use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

use super::header::{is_comment, is_literal};

/// 標準の注釈が、呼び出す側に与えるもの。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Effect {
    /// 何も変えない。
    Harmless,
    /// 警告を止める。足しても害は無いが、外すと警告が出る。
    Quiets,
    /// 警告を出すか、引数しだいで呼び出しを通らなくする。
    Warns,
}

/// 注釈 1 つの、名前と引数の字句。
struct Annotation<'a> {
    name: String,
    arguments: Vec<&'a str>,
}

impl<'a> Annotation<'a> {
    fn read(node: Node<'_>, source: &'a [u8]) -> Option<Self> {
        let mut words: Vec<&'a str> = Vec::new();
        let result = walk_preorder(node, Children::All, |node, _| {
            if is_comment(node) {
                return ControlFlow::Continue(Walk::Skip);
            }
            if node.child_count() > 0 && !is_literal(node.kind()) {
                return ControlFlow::Continue(Walk::Descend);
            }
            match node.utf8_text(source) {
                Ok(word) => words.push(word),
                Err(_) => return ControlFlow::Break(()),
            }
            ControlFlow::Continue(Walk::Skip)
        });
        if result.is_break() {
            return None;
        }
        let end = words
            .iter()
            .position(|word| *word == "(")
            .unwrap_or(words.len());
        let name = words[..end].concat();
        let arguments = match words.get(end..) {
            Some(["(", arguments @ .., ")"]) => arguments.to_vec(),
            Some([]) => Vec::new(),
            _ => return None,
        };
        Some(Self {
            name: name.trim_start_matches('@').to_owned(),
            arguments,
        })
    }
}

/// 注釈・属性の並びに書いた 1 つずつ。並び全体に掛かる指定 (`[return: …]`) があれば分けない。
pub(super) fn items(list: Node<'_>) -> Vec<Node<'_>> {
    if !matches!(list.kind(), "attribute_list" | "attribute_declaration") {
        return vec![list];
    }
    let mut items = Vec::new();
    let mut pending = vec![list];
    while let Some(node) = pending.pop() {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "attribute" => items.push(child),
                "attribute_group" => pending.push(child),
                _ if is_comment(child) => {}
                _ => return vec![list],
            }
        }
    }
    items.sort_by_key(|item| item.start_byte());
    items
}

/// 標準の注釈なら、その名前 (修飾を除く) と、呼び出す側に与えるものを返す。
///
/// 同じ名前の別の注釈を取り込んだファイルでは意味が変わるので、呼び出す側がファイルの import を確かめる。
/// `namespaced` は、名前空間の中に書いてあるか (PHP の `#[Deprecated]` は `Lib\Deprecated` になる)。
pub(super) fn standard_effect(
    lang: LangId,
    annotation: Node<'_>,
    source: &[u8],
    namespaced: bool,
) -> Option<(&'static str, Effect)> {
    use Effect::{Harmless, Quiets, Warns};
    let annotation = Annotation::read(annotation, source)?;
    let known = |prefix: &str, names: &[(&'static str, Effect)]| {
        let name = annotation.name.as_str();
        let name = name.strip_prefix(prefix).unwrap_or(name);
        names.iter().copied().find(|(known, _)| *known == name)
    };
    match lang {
        LangId::Java => known(
            "java.lang.",
            &[
                ("SuppressWarnings", Harmless),
                ("Override", Harmless),
                ("SafeVarargs", Quiets),
                ("Deprecated", Warns),
            ],
        ),
        LangId::Kotlin => known("kotlin.", &[("Suppress", Harmless), ("Deprecated", Warns)]),
        LangId::Swift => known(
            "",
            &[
                ("inlinable", Harmless),
                ("inline", Harmless),
                ("discardableResult", Quiets),
                ("available", Warns),
            ],
        ),
        LangId::CSharp => csharp_effect(&annotation),
        LangId::Php => {
            let names = [
                ("Override", Harmless),
                ("ReturnTypeWillChange", Harmless),
                ("SensitiveParameter", Harmless),
                ("Deprecated", Warns),
            ];
            known("\\", &names).filter(|_| annotation.name.starts_with('\\') || !namespaced)
        }
        LangId::C | LangId::Cpp => known(
            "",
            &[
                ("maybe_unused", Harmless),
                ("nodiscard", Warns),
                ("deprecated", Warns),
            ],
        ),
        LangId::Rust
        | LangId::Python
        | LangId::Javascript
        | LangId::Typescript
        | LangId::Tsx
        | LangId::Go
        | LangId::Bash
        | LangId::Ruby
        | LangId::Zig
        | LangId::Xojo => None,
    }
}

/// 型の宣言に付けた注釈 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TypeAnnotation {
    spelling: String,
    /// 足しても外しても、型を使う側には見えない。
    pub(crate) is_harmless: bool,
    /// 足すだけなら、型を使う側を壊さない。
    pub(crate) is_addable: bool,
}

/// 型の宣言に付けた注釈の、節と影響。関数の注釈と違って、宣言を別のものに差し替えることは無い。
pub(crate) fn type_annotations<'t>(
    lang: LangId,
    node: Node<'t>,
    source: &[u8],
) -> Vec<(Node<'t>, TypeAnnotation)> {
    let read = |item: Node<'t>| {
        let effect = standard_effect(lang, item, source, false).map(|(_, effect)| effect);
        let spelling = item.utf8_text(source).unwrap_or_default();
        // Java の型の見出しは、注釈を含めずに比べてきた。
        let is_harmless = lang == LangId::Java || effect == Some(Effect::Harmless);
        // Swift の属性 (`@available`・`@MainActor`) は、足すと使える所が狭まる。
        let is_generated = matches!(lang, LangId::CSharp | LangId::Kotlin | LangId::Php);
        TypeAnnotation {
            spelling: spelling.split_whitespace().collect(),
            is_harmless,
            is_addable: is_harmless || is_generated && effect != Some(Effect::Warns),
        }
    };
    let items = items(node).into_iter();
    items.map(|item| (item, read(item))).collect()
}

fn csharp_effect(annotation: &Annotation<'_>) -> Option<(&'static str, Effect)> {
    let name = annotation.name.strip_prefix("global::");
    let name = name.unwrap_or(&annotation.name);
    let name = name.strip_suffix("Attribute").unwrap_or(name);
    let known = |namespace: &str, names: &[&'static str]| {
        let name = name.strip_prefix(namespace).unwrap_or(name);
        names.iter().copied().find(|known| *known == name)
    };
    if let Some(name) = known("System.", &["Obsolete"]) {
        return Some((name, Effect::Warns));
    }
    if let Some(name) = known("System.Runtime.CompilerServices.", &["MethodImpl"]) {
        const HINTS: &[&str] = &[
            "System",
            "Runtime",
            "CompilerServices",
            ".",
            "|",
            "MethodImplOptions",
            "AggressiveInlining",
            "AggressiveOptimization",
            "NoInlining",
            "NoOptimization",
            "Synchronized",
        ];
        let only_hints = annotation.arguments.iter().all(|word| HINTS.contains(word));
        return only_hints.then_some((name, Effect::Harmless));
    }
    known(
        "System.Diagnostics.CodeAnalysis.",
        &["ExcludeFromCodeCoverage", "SuppressMessage"],
    )
    .or_else(|| {
        known(
            "System.Diagnostics.",
            &[
                "DebuggerHidden",
                "DebuggerNonUserCode",
                "DebuggerStepThrough",
            ],
        )
    })
    .map(|name| (name, Effect::Harmless))
}
