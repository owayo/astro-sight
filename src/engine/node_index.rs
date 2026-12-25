//! 構文木のノードを名前で引く索引。
//!
//! 1 つのファイルの多くの宣言を続けて調べるときに、宣言ごとに構文木全体から名前を探すと、宣言の
//! 数の 2 乗の時間がかかる。名前の一覧を構文木ごとに 1 度だけ作り、宣言ごとには引くだけにする。

use std::collections::HashMap;
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::tree_walk::{Children, Walk, walk_preorder};

/// 構文木の中のノードの場所。`Node` は構文木を借りるので、木と並べて持つ索引にはこれを入れる。
///
/// id は木の節の番地なので、索引を作った木か、それを複製した木 (節を共有する) の上でだけ引ける。
/// 根の id は複製ごとに変わるので、根は入れない。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NodeRef {
    id: usize,
    start: usize,
}

impl NodeRef {
    pub(crate) fn new(node: Node<'_>) -> Self {
        Self {
            id: node.id(),
            start: node.start_byte(),
        }
    }

    pub(crate) fn id(self) -> usize {
        self.id
    }

    /// 根 `root` の木から、このノードを引く。
    pub(crate) fn resolve<'tree>(self, root: Node<'tree>) -> Option<Node<'tree>> {
        let mut cursor = root.walk();
        while cursor.goto_first_child_for_byte(self.start).is_some() {
            let node = cursor.node();
            if node.id() == self.id {
                return Some(node);
            }
            if node.start_byte() > self.start {
                break;
            }
        }
        // 幅の無いノードには、位置だけでは降りられない。
        match walk_preorder(root, Children::All, |node, _| {
            if node.id() == self.id {
                ControlFlow::Break(node)
            } else {
                ControlFlow::Continue(Walk::Descend)
            }
        }) {
            ControlFlow::Break(node) => Some(node),
            ControlFlow::Continue(()) => None,
        }
    }
}

/// 名前 → その名前で入れたノード (入れた順)。
#[derive(Debug, Default)]
pub(crate) struct NameNodes(HashMap<Box<str>, Vec<NodeRef>>);

impl NameNodes {
    /// 1 つのノードを、続けて同じ名前で入れても 1 件と数える。
    pub(crate) fn insert(&mut self, name: &str, node: Node<'_>) {
        let entry = NodeRef::new(node);
        match self.0.get_mut(name) {
            Some(nodes) if nodes.last() == Some(&entry) => {}
            Some(nodes) => nodes.push(entry),
            None => {
                self.0.insert(name.into(), vec![entry]);
            }
        }
    }

    pub(crate) fn refs(&self, name: &str) -> &[NodeRef] {
        self.0.get(name).map_or(&[], Vec::as_slice)
    }

    /// `name` で入れたノードを、索引を作った木の根 `root` から引く。
    pub(crate) fn nodes<'tree>(&self, root: Node<'tree>, name: &str) -> Vec<Node<'tree>> {
        self.refs(name)
            .iter()
            .map(|entry| entry.resolve(root).expect("index belongs to this tree"))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;
    use crate::language::LangId;

    /// 索引は、入れたノードそのものを、同じ節を共有する複製の木からも引ける。幅の無いノードと、
    /// 同じ範囲の親子も取り違えない。
    #[test]
    fn every_node_is_resolved_from_the_tree_and_its_copies() {
        for (source, lang) in [
            (
                "def total(a, b=1):\n    return a\n\n\nclass Rates:\n    def one(self):\n        pass\n\n\ntotal(1)\n",
                LangId::Python,
            ),
            (
                "export function total(a: number, { b }: P) { return <T,>(x: T) => a; }\ntotal(1, {b: 2});\n",
                LangId::Typescript,
            ),
            ("function f( { return ; }\nconst = 1;\n", LangId::Javascript),
            ("", LangId::Typescript),
        ] {
            let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
            let copy = tree.clone();
            let mut expected = Vec::new();
            let _: ControlFlow<()> = walk_preorder(tree.root_node(), Children::All, |node, _| {
                expected.push(node);
                ControlFlow::Continue(Walk::Descend)
            });
            for node in expected.into_iter().skip(1) {
                for root in [tree.root_node(), copy.root_node()] {
                    let found = NodeRef::new(node).resolve(root).expect("node");
                    assert_eq!(
                        (found.id(), found.kind(), found.byte_range()),
                        (node.id(), node.kind(), node.byte_range()),
                        "{source}"
                    );
                }
            }
        }
    }

    #[test]
    fn names_keep_insertion_order_and_count_a_node_once() {
        let source = "a(b, a);\n";
        let tree = parser::parse_source(source.as_bytes(), LangId::Javascript).unwrap();
        let root = tree.root_node();
        let mut names = NameNodes::default();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
            if node.kind() == "identifier" {
                let name = node.utf8_text(source.as_bytes()).unwrap();
                names.insert(name, node);
                names.insert(name, node);
            }
            ControlFlow::Continue(Walk::Descend)
        });
        let starts: Vec<_> = names
            .nodes(root, "a")
            .iter()
            .map(|node| node.start_byte())
            .collect();
        assert_eq!(starts, [0, 5]);
        assert_eq!(names.refs("b").len(), 1);
        assert!(names.refs("c").is_empty());
    }
}
