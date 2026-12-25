//! Python の構文木 1 つから作る、名前ごとの索引。
//!
//! JS/TS の [`super::js_names`] と同じく、変わった宣言ごとに構文木全体を走査し直さないために、
//! 名前を 1 つだけ探す関数と同じ規則で、全部の名前を 1 度の走査で集めておく。

use std::cell::OnceCell;
use std::collections::HashSet;
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::python_optional_removal::ProofFacts;
use super::python_protocol_arg::{ModuleBindings, WrittenAttributes};
use crate::engine::node_index::NameNodes;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

/// 構文木と並べて持つ索引。どれも初めて使うときに 1 度だけ作る。ほかの木には使わない。
#[derive(Default)]
pub(super) struct PythonNames {
    functions: OnceCell<NameNodes>,
    rebindings: OnceCell<super::python_call_arity::Rebindings>,
    identifiers: OnceCell<NameNodes>,
    proof_facts: OnceCell<Option<ProofFacts>>,
    module_bindings: OnceCell<Option<ModuleBindings>>,
    written_attributes: OnceCell<Option<WrittenAttributes>>,
    aliased_imports: OnceCell<Option<HashSet<String>>>,
}

/// 構文木とソースと、その木の索引。
#[derive(Clone, Copy)]
pub(super) struct PythonTree<'a> {
    pub(super) root: Node<'a>,
    pub(super) source: &'a [u8],
    names: &'a PythonNames,
}

impl<'a> PythonTree<'a> {
    /// `names` は `root` の木にだけ使う索引。
    pub(super) fn new(root: Node<'a>, source: &'a [u8], names: &'a PythonNames) -> Self {
        Self {
            root,
            source,
            names,
        }
    }

    /// 直下の関数 `name` か、直下のクラスのメソッド `Class.name` の定義。1 つに決まらなければ None
    /// ([`super::python_signature::index_python_functions`])。
    pub(super) fn function_named(self, name: &str) -> Option<Node<'a>> {
        let functions = self.names.functions.get_or_init(|| {
            super::python_signature::index_python_functions(self.root, self.source)
        });
        match functions.refs(name) {
            [function] => function.resolve(self.root),
            _ => None,
        }
    }

    /// 名前を束縛するノード ([`super::python_call_arity::Rebindings`])。
    pub(super) fn rebindings(self) -> &'a super::python_call_arity::Rebindings {
        self.names
            .rebindings
            .get_or_init(|| super::python_call_arity::Rebindings::collect(self.root, self.source))
    }

    /// 綴りが `name` の識別子 (前順)。綴りがソースに無ければ索引を作らない (証明は、名前を書いて
    /// いないファイルも在庫として調べる)。
    pub(super) fn identifiers_named(self, name: &str) -> Vec<Node<'a>> {
        let index = &self.names.identifiers;
        if index.get().is_none() && memchr::memmem::find(self.source, name.as_bytes()).is_none() {
            return Vec::new();
        }
        index
            .get_or_init(|| {
                let mut names = NameNodes::default();
                let _: ControlFlow<()> = walk_preorder(self.root, Children::Named, |node, _| {
                    if node.kind() == "identifier"
                        && let Ok(text) = node.utf8_text(self.source)
                    {
                        names.insert(text, node);
                    }
                    ControlFlow::Continue(Walk::Descend)
                });
                names
            })
            .nodes(self.root, name)
    }

    /// 省略可能引数の削除の証明が、名前に依らずに調べる事実。名前の照合で証明できない構文木なら None。
    pub(super) fn proof_facts(self) -> Option<&'a ProofFacts> {
        self.names
            .proof_facts
            .get_or_init(|| ProofFacts::collect(self.root, self.source))
            .as_ref()
    }

    /// モジュール直下の束縛。読み切れない文があれば None。
    pub(super) fn module_bindings(self) -> Option<&'a ModuleBindings> {
        self.names
            .module_bindings
            .get_or_init(|| ModuleBindings::collect(self.root, self.source))
            .as_ref()
    }

    /// 代入・削除する属性の名前。動的に書き換え得るか、読み切れなければ None。
    pub(super) fn written_attributes(self) -> Option<&'a WrittenAttributes> {
        self.names
            .written_attributes
            .get_or_init(|| WrittenAttributes::collect(self.root, self.source))
            .as_ref()
    }

    /// 別名を付けて import した元の名前。読み切れなければ None。
    pub(super) fn aliased_imports(self) -> Option<&'a HashSet<String>> {
        self.names
            .aliased_imports
            .get_or_init(|| {
                super::python_protocol_arg::aliased_import_names(self.root, self.source)
            })
            .as_ref()
    }
}
