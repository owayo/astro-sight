//! enum に列挙子を足した後の、網羅しなくなった場合分け。
//!
//! Kotlin の `when`、Swift と Zig の `switch`、値を返す Java の `switch` は、残りをまとめて受ける枝が無ければ、
//! 列挙子を全部書かないとコンパイルできない。足す前の列挙子をちょうど全部並べた場合分けは、足した後は通らない。
//! ほかの言語は、足りない場合分けをエラーにしないので探さない。

use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::path::Path;

use aho_corasick::AhoCorasick;
use tree_sitter::{Node, Point};

use super::super::{Change, children};
use super::{Delta, Grown, Rows, Sources, is_word, parse, visit, zig};
use crate::engine::calls::EnclosingCallers;
use crate::engine::impact::member_types::{Group, TypeIndex, WrittenTypes};
use crate::engine::impact::test_context::{TestRegions, is_test_file_path};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

/// 足りない場合分けをエラーにする言語か。
pub(super) fn is_checked(lang: LangId) -> bool {
    matches!(
        lang,
        LangId::Java | LangId::Kotlin | LangId::Swift | LangId::Zig
    )
}

/// 足した列挙子の枝の無い、網羅していた場合分けを探す。
pub(super) fn find(
    sources: &Sources<'_>,
    types: &mut TypeIndex,
    group: Group,
    deltas: &[&Delta],
    rows: &mut Rows,
) {
    let grown: Vec<(&str, &Grown)> = deltas
        .iter()
        .flat_map(|delta| delta.grown.iter().map(|one| (delta.path.as_str(), one)))
        .collect();
    let Ok(matcher) = AhoCorasick::new(grown.iter().map(|(_, one)| &one.owner)) else {
        return;
    };
    if grown.is_empty() {
        return;
    }
    let read = |at: &Path, _| {
        let (path, source) = sources.read(at)?;
        let mut found = matcher.find_overlapping_iter(&source);
        let is_mentioned = found.any(|one| is_word(&source, one.start(), one.end()));
        if !is_mentioned || is_test_file_path(&path) || !may_switch(&source) {
            return None;
        }
        let (tree, lang) = parse(at, &source)?;
        let root = tree.root_node();
        if root.has_error() {
            return None;
        }
        let tests = TestRegions::in_tree(&path, root, &source, lang);
        let callers = EnclosingCallers::collect(root, &source, lang);
        let mut found = Vec::new();
        for switch in switches(lang, root, &source) {
            let index = grown.iter().position(|(from, one)| {
                *from != path && switch.ty.as_ref() == Some(&one.owner) && switch.names == one.names
            });
            if let Some(index) = index.filter(|_| !tests.contains(switch.at)) {
                let caller = callers.at(switch.at.row, switch.at.column);
                found.push((index, switch.at, caller.map(str::to_owned)));
            }
        }
        Some((path, found))
    };
    let mut files = visit(types, sources.dir, group, read).unwrap_or_default();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, found) in files {
        for (index, at, caller) in found {
            let (from, one) = grown[index];
            rows.add((from, &one.added, Change::Added), (&path, at, caller), true);
        }
    }
}

/// 場合分けがあるかもしれないソースか。
fn may_switch(source: &[u8]) -> bool {
    let words: [&[u8]; 2] = [b"switch", b"when"];
    let mut words = words.into_iter();
    words.any(|word| memchr::memmem::find(source, word).is_some())
}

/// 残りをまとめて受ける枝の無い場合分け。
struct Switch {
    at: Point,
    /// 並べた列挙子の名前。
    names: BTreeSet<String>,
    /// 分ける値の型。分からなければ `None`。
    ty: Option<String>,
}

/// 枝 1 つに書いた名前。
struct Label {
    name: String,
    /// `Color.RED` の `Color`。
    owner: Option<String>,
}

fn switches(lang: LangId, root: Node<'_>, source: &[u8]) -> Vec<Switch> {
    let mut found = Vec::new();
    let mut types: Option<WrittenTypes> = None;
    let mut parents: Vec<Node<'_>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        parents.truncate(depth);
        let parent = parents.last().copied();
        parents.push(node);
        let Some((value, labels)) = read(lang, node, parent, source) else {
            return ControlFlow::Continue(Walk::Descend);
        };
        let mut owners = labels.iter().map(|label| label.owner.clone());
        let written = owners.next().flatten();
        let ty = match written {
            Some(owner) => owners
                .all(|other| other.is_none_or(|other| other == owner))
                .then_some(owner),
            None if lang == LangId::Zig => {
                value.and_then(|value| zig::type_of(root, source, value, &parents))
            }
            None => value.and_then(|value| {
                let types = types.get_or_insert_with(|| WrittenTypes::read(root, source, lang));
                types.of(value, source)
            }),
        };
        found.push(Switch {
            at: node.start_position(),
            names: labels.into_iter().map(|label| label.name).collect(),
            ty,
        });
        ControlFlow::Continue(Walk::Descend)
    });
    found
}

/// 場合分けの、分ける値と枝。残りをまとめて受ける枝か、列挙子の名前でない枝があれば `None`。
fn read<'t>(
    lang: LangId,
    node: Node<'t>,
    parent: Option<Node<'t>>,
    source: &[u8],
) -> Option<(Option<Node<'t>>, Vec<Label>)> {
    let field = |name| node.child_by_field_name(name);
    let mut labels = Vec::new();
    let value = match (lang, node.kind()) {
        (LangId::Kotlin, "when_expression") => {
            let parts = children(node);
            let subject = parts.iter().find(|part| part.kind() == "when_subject")?;
            for entry in parts.iter().filter(|part| part.kind() == "when_entry") {
                let conditions = children(*entry).into_iter();
                let conditions: Vec<_> = conditions
                    .filter(|part| part.kind() == "when_condition")
                    .collect();
                // `else ->`
                if conditions.is_empty() {
                    return None;
                }
                for condition in conditions {
                    labels.push(label(*children(condition).first()?, source)?);
                }
            }
            children(*subject).last().copied()
        }
        (LangId::Swift, "switch_statement") => {
            for entry in children(node) {
                if entry.kind() != "switch_entry" {
                    continue;
                }
                let patterns = children(entry).into_iter();
                let patterns: Vec<_> = patterns
                    .filter(|part| part.kind() == "switch_pattern")
                    .collect();
                // `default:` と、条件を付けた枝。
                let mut cursor = entry.walk();
                let is_plain = !entry
                    .children(&mut cursor)
                    .any(|part| matches!(part.kind(), "default_keyword" | "where_keyword"));
                if patterns.is_empty() || !is_plain {
                    return None;
                }
                for pattern in patterns {
                    labels.push(swift_label(pattern, source)?);
                }
            }
            field("expr")
        }
        (LangId::Java, "switch_expression") => {
            // 値を返さない `switch` は、足りなくてもよい。
            if parent.is_none_or(|parent| matches!(parent.kind(), "block" | "expression_statement"))
            {
                return None;
            }
            for group in children(field("body")?) {
                for part in children(group) {
                    if part.kind() != "switch_label" {
                        continue;
                    }
                    let names = children(part);
                    if names.is_empty() {
                        return None;
                    }
                    for name in names {
                        labels.push(label(name, source)?);
                    }
                }
            }
            field("condition")
        }
        (LangId::Zig, "switch_expression") => {
            let parts = children(node);
            for case in parts.iter().filter(|part| part.kind() == "switch_case") {
                let mut items = children(*case);
                // 最後は、枝の値。`else` の枝には、値しか無い。
                items.pop();
                items.retain(|item| item.kind() != "payload");
                if items.is_empty() {
                    return None;
                }
                for item in items {
                    labels.push(label(item, source)?);
                }
            }
            parts.first().copied()
        }
        _ => return None,
    };
    (!labels.is_empty()).then_some((value, labels))
}

fn text(node: Node<'_>, source: &[u8]) -> String {
    let text = node.utf8_text(source).unwrap_or_default();
    text.trim_matches('`').to_owned()
}

/// `RED`・`Color.RED`・`.red`。
fn label(node: Node<'_>, source: &[u8]) -> Option<Label> {
    let parts = children(node);
    match node.kind() {
        "identifier" | "simple_identifier" => Some(Label {
            name: text(node, source),
            owner: None,
        }),
        "navigation_expression" => {
            let [object, suffix] = parts[..] else {
                return None;
            };
            Some(Label {
                name: text(*children(suffix).last()?, source),
                owner: Some(last_name(object, source)),
            })
        }
        "field_access" => Some(Label {
            name: text(node.child_by_field_name("field")?, source),
            owner: node
                .child_by_field_name("object")
                .map(|object| last_name(object, source)),
        }),
        "field_expression" => Some(Label {
            name: text(node.child_by_field_name("member")?, source),
            owner: node
                .child_by_field_name("object")
                .map(|object| last_name(object, source)),
        }),
        _ => None,
    }
}

/// `shop.Color` の `Color`。
fn last_name(node: Node<'_>, source: &[u8]) -> String {
    let text = text(node, source);
    text.rsplit('.').next().unwrap_or(&text).to_owned()
}

/// `case .tax(let n):` の `tax`。関連値を選り分ける枝は、全部を受けるとは限らない。
fn swift_label(pattern: Node<'_>, source: &[u8]) -> Option<Label> {
    let inner = *children(pattern).first()?;
    let parts: Vec<_> = children(inner)
        .into_iter()
        .filter(|part| part.kind() != "value_binding_pattern")
        .collect();
    let (name, rest) = parts.split_first()?;
    let takes_all = rest.iter().all(|part| {
        let mut nodes = vec![*part];
        while let Some(node) = nodes.pop() {
            let is_binding = matches!(
                node.kind(),
                "pattern" | "simple_identifier" | "value_binding_pattern" | "wildcard_pattern"
            );
            let follows_dot =
                node.start_byte() > 0 && source.get(node.start_byte() - 1) == Some(&b'.');
            if !is_binding || follows_dot {
                return false;
            }
            nodes.extend(children(node));
        }
        true
    });
    label(*name, source).filter(|_| takes_all)
}
