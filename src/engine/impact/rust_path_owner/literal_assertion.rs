use std::collections::BTreeMap;
use std::path::Path;

use tree_sitter::Node;

use super::{RustPathOwnerProjectProof, format_owner};
use crate::engine::impact::rust_owner_alias::items_with_attributes;
use crate::engine::parser;
use crate::language::LangId;

// 関数の直下の文だけを対応付ける。引数追加で後ろにずれるバイト位置は鍵にしない。
type Sites = BTreeMap<(String, usize), [usize; 2]>;

fn digits(call: Node<'_>, source: &[u8]) -> Option<[usize; 2]> {
    let name = call.child_by_field_name("macro")?;
    if name.kind() != "identifier" || name.utf8_text(source).ok()? != "assert_eq" {
        return None;
    }
    let body = call.named_child(1)?;
    if body.kind() != "token_tree" || body.child_count() != 5 {
        return None;
    }
    if body.children(&mut body.walk()).map(|node| node.kind()).ne([
        "(",
        "integer_literal",
        ",",
        "integer_literal",
        ")",
    ]) {
        return None;
    }
    let (left, right) = (body.child(1)?, body.child(3)?);
    let [digit] = &source[left.byte_range()] else {
        return None;
    };
    (digit.is_ascii_digit() && source[right.byte_range()] == [*digit])
        .then_some([left.start_byte(), right.start_byte()])
}

fn sites(source: &[u8]) -> Option<Sites> {
    let tree = parser::parse_source(source, LangId::Rust).ok()?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    let mut sites = Sites::new();
    for (function, attributed) in items_with_attributes(root.named_children(&mut root.walk())) {
        if attributed || function.kind() != "function_item" {
            continue;
        }
        let name = function
            .child_by_field_name("name")?
            .utf8_text(source)
            .ok()?;
        let body = function.child_by_field_name("body")?;
        let eligible_body = std::cell::OnceCell::new();
        for (index, (statement, attributed)) in
            items_with_attributes(body.named_children(&mut body.walk())).enumerate()
        {
            if attributed || statement.kind() != "expression_statement" {
                continue;
            }
            let Some(call) = statement
                .named_child(0)
                .filter(|node| node.kind() == "macro_invocation")
            else {
                continue;
            };
            let Some(offsets) = digits(call, source) else {
                continue;
            };
            if !eligible_body.get_or_init(|| {
                !format_owner::has_parent_glob(body)
                    && format_owner::environment(body, source, None, true)
                        .is_some_and(|env| env.plain("assert_eq"))
            }) || sites.insert((name.to_owned(), index), offsets).is_some()
            {
                return None;
            }
        }
    }
    Some(sites)
}

/// 同じ名前の自由関数の同じ文にある、標準 assert_eq! の等しい一桁の整数だけを旧側へ戻す。
/// 実際のソースの長さ・位置を保ち、ほかの字句と項目は通常の骨組み比較に渡す。
pub(in crate::engine::impact) fn restore_equal_literals(
    project: &RustPathOwnerProjectProof,
    path: &str,
    old: &[u8],
    new: &[u8],
) -> Option<Vec<u8>> {
    if [old, new]
        .into_iter()
        .any(|source| memchr::memmem::find(source, b"assert_eq").is_none())
    {
        return None;
    }
    let before = sites(old)?;
    let after = sites(new)?;
    if before.is_empty() || before.keys().ne(after.keys()) {
        return None;
    }
    let mut restored = new.to_vec();
    for (key, offsets) in after {
        for (previous, current) in before[&key].into_iter().zip(offsets) {
            restored[current] = old[previous];
        }
    }
    if restored == new
        || !project.macro_free()
        || !project.previous_receiver_layout_known()
        || !project
            .std_project
            .allows(project.root.join(path).to_str()?)
        || !project.allows_static_source_path(Path::new(path))
    {
        return None;
    }
    let relocated = project.static_layout(false)?;
    for (previous, source) in [(true, old), (false, new)] {
        let (scope, root_visible) = format_owner::stock_module_environment(
            source,
            &project.root,
            path,
            project,
            relocated,
            previous,
        )?;
        if root_visible || !scope.plain_block("assert_eq") {
            return None;
        }
    }
    Some(restored)
}
