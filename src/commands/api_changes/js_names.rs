//! JS/TS の構文木 1 つから作る、名前ごとの索引。
//!
//! 互換判定と閉包判定は、変わった宣言ごとに同じファイルから名前を探す。宣言ごとに構文木全体を
//! 走査すると、1 つのファイルで変えた宣言の数の 2 乗の時間がかかるので、全部の名前を 1 度の走査で
//! 集めておく。集める規則は、名前を 1 つだけ探す関数と同じ列挙を使う。

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use crate::engine::js_binding_pattern::visit_pattern_bindings;
use crate::engine::node_index::{NameNodes, NodeRef};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::engine::{js_occurrence, jsx};

/// 構文木と並べて持つ索引。どれも初めて使うときに 1 度だけ作る。ほかの木には使わない。
#[derive(Default)]
pub(super) struct JsNames {
    bindings: OnceCell<NameNodes>,
    updated: OnceCell<HashSet<Box<str>>>,
    identifiers: OnceCell<NameNodes>,
    provable: OnceCell<bool>,
    direct_functions: OnceCell<HashSet<Box<str>>>,
    exported_functions: OnceCell<NameNodes>,
    call_targets: OnceCell<NameNodes>,
    rebindings: OnceCell<NameNodes>,
    declarations: OnceCell<super::ts_class_api::NamedDeclarations>,
    top_level_values: OnceCell<NameNodes>,
    top_level_types: OnceCell<NameNodes>,
    type_declarations: OnceCell<NameNodes>,
    module_syntax: OnceCell<Option<super::ts_signature::ModuleSyntax>>,
    local_types: OnceCell<HashMap<String, LocalType>>,
    class_members: OnceCell<(NameNodes, NameNodes)>,
    jsx_pragma: OnceCell<bool>,
}

/// [`super::ts_signature::local_type_values`] の値。
struct LocalType {
    value: NodeRef,
    interface: bool,
}

/// 構文木とソースと、その木の索引。
#[derive(Clone, Copy)]
pub(super) struct JsTree<'a> {
    pub(super) root: Node<'a>,
    pub(super) source: &'a [u8],
    names: &'a JsNames,
}

impl<'a> JsTree<'a> {
    /// `names` は `root` の木にだけ使う索引。
    pub(super) fn new(root: Node<'a>, source: &'a [u8], names: &'a JsNames) -> Self {
        Self {
            root,
            source,
            names,
        }
    }

    /// ソースの字面を名前にする索引 `index` から `name` を引く。字面がソースに無ければ索引を作らない
    /// (証明は、名前を書いていないファイルも在庫として調べる)。
    fn spelled(
        self,
        index: &OnceCell<NameNodes>,
        name: &str,
        build: impl FnOnce() -> NameNodes,
    ) -> Vec<Node<'a>> {
        if index.get().is_none() && memchr::memmem::find(self.source, name.as_bytes()).is_none() {
            return Vec::new();
        }
        index.get_or_init(build).nodes(self.root, name)
    }

    /// `name` を束縛する構文 ([`super::ts_const_arg::collect_bindings_named`] と同じ列)。
    pub(super) fn bindings_named(self, name: &str) -> Vec<Node<'a>> {
        self.spelled(&self.names.bindings, name, || {
            super::ts_const_arg::index_bindings(self.root, self.source)
        })
    }

    /// `name++` のように `name` を書き換える更新式があるか。
    pub(super) fn updates(self, name: &str) -> bool {
        self.names
            .updated
            .get_or_init(|| {
                let mut names = HashSet::new();
                self.visit_named(|node| {
                    if node.kind() == "update_expression"
                        && let Some(argument) = node.child_by_field_name("argument")
                    {
                        let _ = visit_pattern_bindings(argument, &mut |binding| {
                            names.extend(binding.utf8_text(self.source).ok().map(Box::from));
                            ControlFlow::Continue(())
                        });
                    }
                });
                names
            })
            .contains(name)
    }

    /// 名前付きノードを前順で訪れる。
    fn visit_named(self, mut visit: impl FnMut(Node<'a>)) {
        let _: ControlFlow<()> = walk_preorder(self.root, Children::Named, |node, _| {
            visit(node);
            ControlFlow::Continue(Walk::Descend)
        });
    }

    /// 綴りが `name` の識別子 (種類の名前が `identifier` を含む名前付きノード。前順)。
    pub(super) fn identifiers_named(self, name: &str) -> Vec<Node<'a>> {
        self.spelled(&self.names.identifiers, name, || {
            let mut names = NameNodes::default();
            self.visit_named(|node| {
                if node.kind().contains("identifier")
                    && let Ok(text) = node.utf8_text(self.source)
                {
                    names.insert(text, node);
                }
            });
            names
        })
    }

    /// [`super::ts_signature::proof_source`] の値。
    pub(super) fn provable(self) -> bool {
        *self
            .names
            .provable
            .get_or_init(|| super::ts_signature::proof_source(self.root, self.source))
    }

    /// [`js_occurrence::unique_direct_function`] の値。
    pub(super) fn has_unique_direct_function(self, name: &str) -> bool {
        self.names
            .direct_functions
            .get_or_init(|| {
                js_occurrence::unique_direct_functions(self.root, self.source, |_| true)
                    .map(Box::from)
                    .collect()
            })
            .contains(name)
    }

    /// トップレベルの関数・メソッドの宣言 `name` のうち最初のもの。
    pub(super) fn top_level_function(self, name: &str) -> Option<Node<'a>> {
        self.names
            .exported_functions
            .get_or_init(|| super::ts_signature::index_top_level_functions(self.root, self.source))
            .refs(name)
            .first()
            .and_then(|function| function.resolve(self.root))
    }

    /// 直下の関数宣言 `name` ([`super::js_ts_call_arity::index_call_targets`])。オーバーロードの
    /// 宣言があるか、同名の宣言が 2 つ以上あれば None。
    pub(super) fn call_target(self, name: &str) -> Option<Node<'a>> {
        let targets = self
            .names
            .call_targets
            .get_or_init(|| super::js_ts_call_arity::index_call_targets(self.root, self.source))
            .nodes(self.root, name);
        match targets.as_slice() {
            [target] if target.kind() != "function_signature" => Some(*target),
            [target] if target.parent()?.kind() == "ambient_declaration" => Some(*target),
            _ => None,
        }
    }

    /// 関数宣言 `function` のほかに、`name` を束縛し直すか同じ名前で公開する構文があるか。
    pub(super) fn rebinds(self, function: Node<'_>, name: &str) -> bool {
        self.names
            .rebindings
            .get_or_init(|| super::js_ts_call_arity::index_rebindings(self.root, self.source))
            .refs(name)
            .iter()
            .any(|binding| binding.id() != function.id())
    }

    /// 関数・クラスの宣言と、オーバーロードの宣言の名前。
    pub(super) fn declarations(self) -> &'a super::ts_class_api::NamedDeclarations {
        self.names
            .declarations
            .get_or_init(|| super::ts_class_api::NamedDeclarations::collect(self.root, self.source))
    }

    /// トップレベルの関数・変数の宣言 ([`super::ts_signature::index_top_level_values`])。
    pub(super) fn top_level_values(self, name: &str) -> Vec<Node<'a>> {
        self.names
            .top_level_values
            .get_or_init(|| super::ts_signature::index_top_level_values(self.root, self.source))
            .nodes(self.root, name)
    }

    /// トップレベルのクラス `class` の本体の、名前が `member` の要素。同名のクラスが 2 つ以上あれば空
    /// ([`super::ts_signature::index_top_level_class_members`])。
    pub(super) fn class_members(self, class: &str, member: &str) -> Vec<Node<'a>> {
        let (classes, members) = self.names.class_members.get_or_init(|| {
            super::ts_signature::index_top_level_class_members(self.root, self.source)
        });
        if classes.refs(class).len() != 1 {
            return Vec::new();
        }
        members.nodes(self.root, &format!("{class}.{member}"))
    }

    /// [`super::ts_signature::local_type_values`] の `name` の値。
    pub(super) fn local_type_value(self, name: &str, include_interfaces: bool) -> Option<Node<'a>> {
        self.names
            .local_types
            .get_or_init(|| {
                super::ts_signature::local_type_values(self.root, self.source, true)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(name, value)| {
                        let local = LocalType {
                            value: NodeRef::new(value),
                            interface: value
                                .parent()
                                .is_some_and(|owner| owner.kind() == "interface_declaration"),
                        };
                        (name, local)
                    })
                    .collect()
            })
            .get(name)
            .filter(|local| include_interfaces || !local.interface)
            .and_then(|local| local.value.resolve(self.root))
    }

    /// [`jsx::has_jsx_pragma`] の値。
    pub(super) fn has_jsx_pragma(self) -> bool {
        *self
            .names
            .jsx_pragma
            .get_or_init(|| jsx::has_jsx_pragma(self.root, self.source))
    }

    /// 入れ子の中も含む、interface と type alias の宣言。
    pub(super) fn type_declarations(self, name: &str) -> Vec<Node<'a>> {
        self.spelled(&self.names.type_declarations, name, || {
            let mut names = NameNodes::default();
            self.visit_named(|node| {
                if matches!(
                    node.kind(),
                    "type_alias_declaration" | "interface_declaration"
                ) && let Some(Ok(name)) = node
                    .child_by_field_name("name")
                    .map(|name| name.utf8_text(self.source))
                {
                    names.insert(name, node);
                }
            });
            names
        })
    }

    /// 型とその値の利用の証明が、名前に依らずに調べる構文。上限の内で読み切れなければ None。
    pub(super) fn module_syntax(self) -> Option<&'a super::ts_signature::ModuleSyntax> {
        self.names
            .module_syntax
            .get_or_init(|| super::ts_signature::ModuleSyntax::collect(self.root, self.source))
            .as_ref()
    }

    /// トップレベルの interface と type alias の宣言
    /// ([`super::ts_signature::index_top_level_types`])。
    pub(super) fn top_level_types(self, name: &str) -> Vec<Node<'a>> {
        self.names
            .top_level_types
            .get_or_init(|| super::ts_signature::index_top_level_types(self.root, self.source))
            .nodes(self.root, name)
    }
}

/// `source` を解析した木と空の索引で `check` を呼ぶ。
#[cfg(test)]
pub(super) fn with_js_tree<T>(
    source: &str,
    lang: crate::language::LangId,
    check: impl FnOnce(JsTree<'_>) -> T,
) -> T {
    let tree = crate::engine::parser::parse_source(source.as_bytes(), lang).unwrap();
    let names = JsNames::default();
    check(JsTree::new(tree.root_node(), source.as_bytes(), &names))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::api_changes::js_ts_shadow::pattern_binds_name;
    use crate::commands::api_changes::ts_const_arg::collect_bindings_named;
    use crate::language::LangId;

    /// 名前付きノードのうち `keep` に合うものの id (前順)。
    fn scan(tree: JsTree<'_>, mut keep: impl FnMut(Node<'_>) -> bool) -> Vec<usize> {
        let mut found = Vec::new();
        tree.visit_named(|node| {
            if keep(node) {
                found.push(node.id());
            }
        });
        found
    }

    fn ids(nodes: &[Node<'_>]) -> Vec<usize> {
        nodes.iter().map(Node::id).collect()
    }

    /// 索引から引いた結果は、名前ごとに構文木を走査した結果と、出現する全部の名前について一致する。
    #[test]
    fn indexes_match_searches_for_each_name() {
        let common = "import base, { load as fetch, save } from './io';\nimport * as rates from './rates';\n\
            export const total = 1, { left, right: [first, ...rest] } = source;\nlet count = 0;\n\
            function convert(value, { rate = count } = {}, ...others) { count++; --rate; return value; }\n\
            export default function render() { for (const item of rest) { convert(item); } }\n\
            class Client { convert(value) { try { save(value); } catch (error) { total = error; } } }\n\
            const arrow = value => value + total;\nexport { convert as change, total };\n\
            [first, count] = [count, first];\nfor (left in source) left++;\n";
        let typed = "interface Shape { size: number }\ntype Kind = Shape | string;\n\
            namespace Inner { export interface Shape { size?: string } export type Kind = Shape; }\n\
            export function area(shape: Shape, scale?: number): Kind { return shape.size; }\n\
            enum Mode { On, Off }\nabstract class Base<T> { abstract run(input: T): Kind; }\n\
            import legacy = Inner.Kind;\ndeclare const outer: Shape;\n";
        let markup =
            "export const View = ({ size }: Shape) => <Panel size={size}><b>{size}</b></Panel>;\n";
        let broken = "function convert(value { return ;\nconst total = = 1;\n";
        for (source, lang) in [
            (common.to_owned(), LangId::Javascript),
            (format!("{common}{typed}"), LangId::Typescript),
            (format!("{common}{typed}{markup}"), LangId::Tsx),
            (broken.to_owned(), LangId::Typescript),
        ] {
            with_js_tree(&source, lang, |tree| {
                let mut names = HashSet::from(["missing".to_owned()]);
                tree.visit_named(|node| {
                    if node.named_child_count() == 0 {
                        names.extend(node.utf8_text(tree.source).ok().map(str::to_owned));
                    }
                });
                let text = |node: Node<'_>| node.utf8_text(tree.source).map(str::to_owned).ok();
                for name in &names {
                    let label = format!("{lang:?} {name}");
                    assert_eq!(
                        ids(&tree.bindings_named(name)),
                        ids(&collect_bindings_named(tree.root, tree.source, name)),
                        "bindings: {label}"
                    );
                    assert_eq!(
                        ids(&tree.identifiers_named(name)),
                        scan(tree, |node| node.kind().contains("identifier")
                            && text(node).as_ref() == Some(name)),
                        "identifiers: {label}"
                    );
                    assert_eq!(
                        tree.updates(name),
                        !scan(tree, |node| node.kind() == "update_expression"
                            && node.child_by_field_name("argument").is_some_and(
                                |argument| pattern_binds_name(argument, tree.source, name)
                            ))
                        .is_empty(),
                        "updates: {label}"
                    );
                    assert_eq!(
                        ids(&tree.type_declarations(name)),
                        scan(tree, |node| matches!(
                            node.kind(),
                            "interface_declaration" | "type_alias_declaration"
                        ) && node
                            .child_by_field_name("name")
                            .and_then(text)
                            .as_ref()
                            == Some(name)),
                        "types: {label}"
                    );
                }
                for name in ["convert", "total", "count", "rate"] {
                    assert!(names.contains(name) || source == broken, "{lang:?} {name}");
                }
            });
        }
    }

    /// 索引を引くたびに同じノードを返し、同名のクラスが 2 つあればメンバーを決めない。
    #[test]
    fn class_members_need_a_unique_class() {
        let class = "class Client { size = 1; run() {} run(value) {} }\n";
        with_js_tree(class, LangId::Typescript, |tree| {
            assert_eq!(tree.class_members("Client", "size").len(), 1);
            assert_eq!(tree.class_members("Client", "run").len(), 2);
            assert_eq!(
                ids(&tree.class_members("Client", "run")),
                ids(&tree.class_members("Client", "run"))
            );
            assert!(tree.class_members("Client", "missing").is_empty());
            assert!(tree.class_members("Other", "run").is_empty());
        });
        with_js_tree(&class.repeat(2), LangId::Typescript, |tree| {
            assert!(tree.class_members("Client", "size").is_empty());
        });
    }
}
