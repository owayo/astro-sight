//! 構文エラーのために、名前の役割を読み違えているかもしれない範囲。
//!
//! 関数の中のエラーは、その関数の中だけを疑う。関数の外のエラーは、ファイルの全体を疑う。
//!
//! C と C++ は、展開しないマクロがエラーになる。波括弧を読み違えたエラーだけが、関数の全体を疑わせる。ほかの
//! エラーは、その中と、その中に現れる名前の変数だけを疑わせる ([`Errors::may_hide`])。

use std::collections::HashMap;
use std::ops::{ControlFlow, Range};

use tree_sitter::{Node, Point};

use crate::engine::impact::stale_calls::syntax::is_function_scope;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

pub(super) struct Errors {
    /// いちばん外側の関数の本体と、エラーを含むか。
    functions: Vec<(Range<Point>, bool)>,
    /// ほかの所のエラー。
    others: Vec<Range<Point>>,
    /// C と C++ の、エラーの中に現れる名前と、エラーの位置。
    names: HashMap<String, Vec<Point>>,
    is_c: bool,
}

impl Errors {
    /// エラーの無いファイルでは `None`。
    pub(super) fn read(lang: LangId, root: Node<'_>, source: &[u8]) -> Option<Self> {
        if !root.has_error() {
            return None;
        }
        let is_c = matches!(lang, LangId::C | LangId::Cpp);
        let is_function = |node: Node<'_>| match is_c {
            true => node.kind() == "compound_statement",
            false => is_function_scope(lang, node.kind()),
        };
        let range = |node: Node<'_>| node.start_position()..node.end_position();
        let mut found = Self {
            functions: Vec::new(),
            others: Vec::new(),
            names: HashMap::new(),
            is_c,
        };
        let mut function: Option<usize> = None;
        let _: ControlFlow<()> = walk_preorder(root, Children::All, |node, depth| {
            function = function.filter(|at| depth > *at);
            if node.is_error() || node.is_missing() {
                let text = &source[node.byte_range()];
                let is_brace = |byte: &u8| matches!(byte, b'{' | b'}');
                let is_wide =
                    !is_c || text.iter().any(is_brace) || matches!(node.kind(), "{" | "}");
                let own = found.functions.last_mut().filter(|_| function.is_some());
                match own.filter(|_| is_wide) {
                    Some((_, is_broken)) => *is_broken = true,
                    None => found.others.push(range(node)),
                }
                if is_c && function.is_some() {
                    let is_part = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_';
                    for word in text.split(|byte| !is_part(byte)) {
                        if let Ok(word) = std::str::from_utf8(word) {
                            let same = found.names.entry(word.to_owned()).or_default();
                            same.push(node.start_position());
                        }
                    }
                }
            }
            if function.is_none() && is_function(node) {
                function = Some(depth);
                found.functions.push((range(node), false));
            }
            // エラーの無い関数の中は、見なくてよい。
            ControlFlow::Continue(if node.has_error() || function.is_none() {
                Walk::Descend
            } else {
                Walk::Skip
            })
        });
        Some(found)
    }

    pub(super) fn contain(&self, at: Point) -> bool {
        let mut functions = self.functions.iter();
        let mut others = self.others.iter();
        match functions.find(|(range, _)| range.contains(&at)) {
            Some((_, true)) => true,
            // エラーの節の中に入った関数も、それだけで読める。
            Some((function, false)) => {
                others.any(|range| function.contains(&range.start) && range.contains(&at))
            }
            None if self.is_c => others.any(|range| range.contains(&at)),
            None => !self.others.is_empty(),
        }
    }

    /// 関数 `function` の中のエラーが、変数 `name` の別の宣言を隠しているかもしれないか。
    pub(super) fn may_hide(&self, name: &str, function: Node<'_>) -> bool {
        let range = function.start_position()..function.end_position();
        let at = self.names.get(name);
        at.is_some_and(|at| at.iter().any(|at| range.contains(at)))
    }
}
