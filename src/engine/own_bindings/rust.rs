//! Rust のマクロと属性の引数に書いた `default`・`gen`・`union`。
//!
//! 引数は展開するまで読めないので、同梱の文法は 3 語をふつうの名前と同じ `identifier` にする。キーワードや属性の
//! 項目の名前と分かる所を外す。ほかの名前は、Rust のスコープの判定で決める。

use tree_sitter::Node;

use super::Reader;

const WORDS: &[&str] = &["default", "gen", "union"];

pub(super) fn is_weak_keyword(name: &str) -> bool {
    WORDS.contains(&name)
}

pub(super) fn is_any_wanted(is_wanted: &dyn Fn(&str) -> bool) -> bool {
    WORDS.iter().any(|word| is_wanted(word))
}

pub(super) fn visit(reader: &mut Reader<'_, '_>, node: Node<'_>, ancestors: &[Node<'_>]) {
    let Some(parent) = ancestors.last().filter(|_| node.kind() == "identifier") else {
        return;
    };
    let word = reader.text(node);
    if !is_weak_keyword(word) {
        return;
    }
    match parent.kind() {
        // `macro_rules!` の規則の左辺。マクロを呼ぶ側に書かせる字句になる。
        "token_tree_pattern" | "token_repetition_pattern" => reader.not_callable(node),
        "token_tree" | "token_repetition" => {
            let (previous, next) = (node.prev_sibling(), node.next_sibling());
            if is_arm(next)
                || is_syntax(word, next, reader.source)
                || is_attribute_item(previous, next, ancestors)
            {
                reader.not_callable(node);
            } else if kind(previous) == "." {
                // `left.union(right)`
                reader.not_free(node);
            }
        }
        _ => {}
    }
}

fn kind<'t>(node: Option<Node<'t>>) -> &'t str {
    node.map_or("", |node| node.kind())
}

/// `select!` の `default => …`・`default(…) => …` や、`match` のパターン。
fn is_arm(next: Option<Node<'_>>) -> bool {
    let arguments = next.filter(|next| next.kind() == "token_tree");
    kind(arguments.map_or(next, |arguments| arguments.next_sibling())) == "=>"
}

/// `default impl`・`default fn`、`gen { … }`・`gen move { … }`・`gen fn`、`union Name { … }`。
fn is_syntax(word: &str, next: Option<Node<'_>>, source: &[u8]) -> bool {
    let next_kind = kind(next);
    match word {
        "default" => matches!(
            next_kind,
            "async" | "const" | "fn" | "impl" | "type" | "unsafe"
        ),
        "union" => matches!(next_kind, "identifier" | "metavariable"),
        _ => next.is_some_and(|next| {
            let text = &source[next.byte_range()];
            next_kind == "fn" || text == b"move" || text.starts_with(b"{")
        }),
    }
}

/// `#[serde(default)]`・`#[clap(default = 1)]` のような、属性の引数の項目の名前。
fn is_attribute_item(
    previous: Option<Node<'_>>,
    next: Option<Node<'_>>,
    ancestors: &[Node<'_>],
) -> bool {
    let mut outer = ancestors.iter().rev();
    matches!(kind(previous), "(" | "[" | "{" | ",")
        && kind(next) != "::"
        && outer
            .find(|outer| outer.kind() != "token_tree")
            .is_some_and(|outer| outer.kind() == "attribute")
}
