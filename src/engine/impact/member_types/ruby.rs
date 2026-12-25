//! Ruby: 受け手を書かない呼び出しと、名前を渡すコールバック。

use tree_sitter::Node;

use crate::engine::symbols::ruby_visibility::{RubyVisibility, of_method};
use crate::language::LangId;

/// ブロックの中の `self` を変えないメソッド。ほかのメソッドは、ブロックを別のオブジェクトで実行しうる。
const PLAIN_BLOCKS: &[&str] = &[
    "all?",
    "any?",
    "catch",
    "collect",
    "count",
    "delete_if",
    "detect",
    "downto",
    "drop_while",
    "each",
    "each_char",
    "each_cons",
    "each_index",
    "each_key",
    "each_line",
    "each_pair",
    "each_slice",
    "each_value",
    "each_with_index",
    "each_with_object",
    "fetch",
    "filter",
    "filter_map",
    "find",
    "find_all",
    "find_index",
    "flat_map",
    "group_by",
    "index",
    "inject",
    "keep_if",
    "loop",
    "map",
    "max_by",
    "min_by",
    "none?",
    "one?",
    "partition",
    "reduce",
    "reject",
    "reverse_each",
    "select",
    "sort",
    "sort_by",
    "step",
    "sum",
    "synchronize",
    "take_while",
    "tap",
    "then",
    "times",
    "to_h",
    "transform_keys",
    "transform_values",
    "uniq",
    "upto",
    "yield_self",
    "zip",
];

fn text<'s>(node: Node<'_>, source: &'s [u8]) -> &'s str {
    node.utf8_text(source).unwrap_or_default()
}

/// `node` が、中の `self` を変えうるブロックか。
pub(super) fn may_change_self(node: Node<'_>, call: Option<Node<'_>>, source: &[u8]) -> bool {
    if !matches!(node.kind(), "block" | "do_block") {
        return false;
    }
    let method = call.and_then(|call| call.child_by_field_name("method"));
    method.is_none_or(|method| !PLAIN_BLOCKS.contains(&text(method, source)))
}

/// クラスの本体で、そのクラス自身のメソッドの名前を受け取るメソッドか。
fn takes_own_methods(method: &str) -> bool {
    let is_callback = [
        "after_",
        "around_",
        "before_",
        "skip_after_",
        "skip_before_",
    ]
    .iter()
    .any(|prefix| method.starts_with(prefix));
    is_callback
        || matches!(
            method,
            "alias_method"
                | "helper_method"
                | "module_function"
                | "private"
                | "private_class_method"
                | "protected"
                | "public"
                | "public_class_method"
        )
}

/// `before_action :load` の `load`。
pub(super) fn own_method_symbol<'s>(
    lang: LangId,
    node: Node<'_>,
    ancestors: &[Node<'_>],
    source: &'s [u8],
) -> Option<&'s str> {
    if lang != LangId::Ruby || node.kind() != "simple_symbol" {
        return None;
    }
    let mut outer = ancestors.iter().rev();
    let call = outer.find(|outer| !matches!(outer.kind(), "argument_list" | "array" | "pair"))?;
    let is_bare = call.kind() == "call" && call.child_by_field_name("receiver").is_none();
    let method = call.child_by_field_name("method").filter(|_| is_bare)?;
    takes_own_methods(text(method, source)).then(|| text(node, source).trim_start_matches(':'))
}

pub(super) fn is_private(lang: LangId, method: Node<'_>, source: &[u8]) -> bool {
    lang == LangId::Ruby && of_method(method, source) == RubyVisibility::Private
}
