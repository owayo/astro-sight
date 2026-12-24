//! 名前で引く式の受け手のうち、`self`・`cls` と `sys.modules[__name__]` を見分けるための束縛。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::{first_argument, leaf_name};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

/// ファイルの中の束縛し直しを調べた結果。
#[derive(Default)]
pub(super) struct ReceiverBindings {
    /// クラスの本体に直接書いたメソッドの、最初の引数を読む識別子。メソッドの中のどこかで同じ名前を
    /// 束縛し直していれば含めない。
    instances: HashSet<usize>,
    /// `__name__` を束縛し直すので、`sys.modules[__name__]` がこのファイルのモジュールとは限らない。
    pub(super) rebinds_module_name: bool,
}

/// 走査中のメソッド。
struct Method<'a> {
    end: usize,
    receiver: &'a str,
    reads: Vec<usize>,
    rebound: bool,
}

/// ノードの子のうち、名前を束縛する位置にあるもの。
enum Targets {
    None,
    Child(usize),
    All,
}

impl Targets {
    /// `bound` は、`node` 自身が束縛する位置にあるか。
    fn of(node: Node<'_>, bound: bool) -> Self {
        let field = match node.kind() {
            "assignment"
            | "augmented_assignment"
            | "for_statement"
            | "for_in_clause"
            | "type_alias_statement" => "left",
            "named_expression"
            | "function_definition"
            | "class_definition"
            | "default_parameter"
            | "typed_default_parameter" => "name",
            "aliased_import" => "alias",
            // `match` のパターンの `as` は、名前がフィールドに入らない。
            "as_pattern" if !bound => "alias",
            "typed_parameter" => {
                return node
                    .named_child(0)
                    .map_or(Self::None, |target| Self::Child(target.id()));
            }
            "parameters"
            | "lambda_parameters"
            | "case_pattern"
            | "delete_statement"
            | "global_statement"
            | "nonlocal_statement"
            | "import_statement"
            | "import_from_statement" => return Self::All,
            // `self.x = 1` や `self[key] = 1` は、`self` を束縛し直さない。
            "attribute" | "subscript" => return Self::None,
            _ if bound => return Self::All,
            _ => return Self::None,
        };
        node.child_by_field_name(field)
            .map_or(Self::None, |target| Self::Child(target.id()))
    }
}

impl ReceiverBindings {
    pub(super) fn collect(root: Node<'_>, source: &[u8]) -> Self {
        let mut found = Self::default();
        // メソッドの本体の id と、最初の引数の名前。
        let mut bodies: HashMap<usize, &str> = HashMap::new();
        let mut open: Vec<Method<'_>> = Vec::new();
        let mut targets: Vec<Targets> = Vec::new();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
            while let Some(method) = open.pop_if(|method| method.end <= node.start_byte()) {
                found.close(method);
            }
            targets.truncate(depth);
            let bound = match targets.last() {
                Some(Targets::All) => true,
                Some(Targets::Child(id)) => *id == node.id(),
                Some(Targets::None) | None => false,
            };
            match node.kind() {
                "class_definition" => bodies.extend(methods(node, source)),
                "block" => {
                    if let Some(receiver) = bodies.remove(&node.id()) {
                        open.push(Method {
                            end: node.end_byte(),
                            receiver,
                            reads: Vec::new(),
                            rebound: false,
                        });
                    }
                }
                "identifier" => {
                    let name = node.utf8_text(source).unwrap_or_default();
                    if bound {
                        found.rebinds_module_name |= name == "__name__";
                        for method in open.iter_mut().filter(|method| method.receiver == name) {
                            method.rebound = true;
                        }
                    } else if let Some(method) =
                        open.iter_mut().rfind(|method| method.receiver == name)
                    {
                        method.reads.push(node.id());
                    }
                }
                _ => {}
            }
            targets.push(Targets::of(node, bound));
            ControlFlow::Continue(Walk::Descend)
        });
        for method in open {
            found.close(method);
        }
        found
    }

    fn close(&mut self, method: Method<'_>) {
        if !method.rebound {
            self.instances.extend(method.reads);
        }
    }

    /// `node` は、メソッドを呼び出したインスタンスかクラスを読む識別子か。
    pub(super) fn is_instance(&self, node: Node<'_>) -> bool {
        self.instances.contains(&node.id())
    }
}

/// `class` の本体に直接書いたメソッドの、本体の id と最初の位置引数の名前。
fn methods<'a>(class: Node<'_>, source: &'a [u8]) -> Vec<(usize, &'a str)> {
    let Some(body) = class.child_by_field_name("body") else {
        return Vec::new();
    };
    let mut cursor = body.walk();
    body.named_children(&mut cursor)
        .filter_map(|statement| {
            let mut cursor = statement.walk();
            let is_static = statement
                .named_children(&mut cursor)
                .filter(|child| child.kind() == "decorator")
                .filter_map(first_argument)
                .filter_map(|decorator| leaf_name(decorator, source))
                .any(|name| matches!(name, "staticmethod" | "abstractstaticmethod"));
            let method = statement
                .child_by_field_name("definition")
                .unwrap_or(statement);
            if is_static || method.kind() != "function_definition" {
                return None;
            }
            let first = first_argument(method.child_by_field_name("parameters")?)?;
            let receiver = match first.kind() {
                "typed_parameter" => first.named_child(0)?,
                _ => first,
            };
            let body = method.child_by_field_name("body")?;
            (receiver.kind() == "identifier")
                .then(|| Some((body.id(), receiver.utf8_text(source).ok()?)))
                .flatten()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;
    use crate::engine::tree_walk::any_node;
    use crate::language::LangId;

    /// `getattr` の最初の引数が、束縛し直さない `self`・`cls` か。
    fn reads_instance(source: &str) -> bool {
        let tree = parser::parse_source(source.as_bytes(), LangId::Python).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error(), "{source}");
        let bindings = ReceiverBindings::collect(root, source.as_bytes());
        any_node(root, Children::Named, |node| {
            node.kind() == "call"
                && node
                    .child_by_field_name("function")
                    .and_then(|function| leaf_name(function, source.as_bytes()))
                    == Some("getattr")
                && node
                    .child_by_field_name("arguments")
                    .and_then(first_argument)
                    .is_some_and(|receiver| bindings.is_instance(receiver))
        })
    }

    #[test]
    fn method_receivers_are_read_through_nested_scopes() {
        for source in [
            "class A:\n    def run(self, n):\n        return getattr(self, n)\n",
            "class A:\n    def run(self: 'A', n, /): return getattr(self, n)\n",
            "class A:\n    @classmethod\n    async def run(cls, n):\n        return getattr(cls, n)\n",
            "class A:\n    @app.route('/x')\n    # note\n    @cache\n    def run(self, n):\n        return getattr(self, n)\n",
            "class M(type):\n    def __new__(mcs, n):\n        return getattr(mcs, n)\n",
            "def make():\n    class A:\n        def run(self, n):\n            return getattr(self, n)\n    return A\n",
            // 内包表記・lambda・入れ子の関数とクラスから読んでも、同じインスタンスになる。
            "class A:\n    def run(self, names):\n        return [getattr(self, n) for n in names]\n",
            "class A:\n    def run(self):\n        return lambda n: getattr(self, n)\n",
            "class A:\n    def run(self):\n        def inner(n, other=self):\n            return getattr(self, n)\n        return inner\n",
            "class A:\n    def run(self, n):\n        class B:\n            value = getattr(self, n)\n        return B\n",
            // 属性や要素への代入と、同じ綴りの属性名・キーワードは、束縛し直しではない。
            "class A:\n    def run(self, n):\n        self.n = self[n] = n\n        del self.n, self[n]\n        with open(n) as self.f:\n            pass\n        n.self = dict(self=n)\n        return getattr(self, n)\n",
            // 別のメソッドの束縛し直しは関係しない。
            "class A:\n    def reset(self):\n        self = None\n    def run(self, n):\n        return getattr(self, n)\n",
        ] {
            assert!(reads_instance(source), "{source}");
        }
    }

    #[test]
    fn names_that_may_hold_another_object_are_not_instances() {
        for source in [
            "def run(self, n):\n    return getattr(self, n)\n",
            "class A:\n    value = getattr(self, n)\n",
            "class A:\n    def run(self, n):\n        return getattr(n, 'x')\n",
            "class A:\n    def run(self, n):\n        return getattr(self.target, n)\n",
            "class A:\n    def run(*self):\n        return getattr(self, 'x')\n",
            "class A:\n    def run(*, self):\n        return getattr(self, 'x')\n",
            "class A:\n    def run(self=None):\n        return getattr(self, 'x')\n",
            "class A:\n    @staticmethod\n    def run(self, n):\n        return getattr(self, n)\n",
            "class A:\n    @cache\n    @builtins.staticmethod\n    def run(self, n):\n        return getattr(self, n)\n",
            "class A:\n    @abc.abstractstaticmethod\n    def run(self, n):\n        return getattr(self, n)\n",
            // 既定値とデコレータは、メソッドの外で評価される。
            "class A:\n    def run(self, n=getattr(self, 'x')):\n        pass\n",
            "class A:\n    @getattr(self, 'x')\n    def run(self):\n        pass\n",
        ] {
            assert!(!reads_instance(source), "{source}");
        }
    }

    /// メソッドの中のどこかで束縛し直していれば、読む位置の前後によらずインスタンスとはみなさない。
    #[test]
    fn rebinding_the_receiver_anywhere_in_the_method_disables_the_proof() {
        for rebinding in [
            "self = n",
            "self: int = n",
            "self += n",
            "(self, x), y = n",
            "[*self] = n",
            "x = self = n",
            "for x, (self, y) in n: pass",
            "with n as self: pass",
            "with n as (x, self): pass",
            "try: pass\n        except E as self: pass",
            "import n as self",
            "import self",
            "from n import self",
            "from n import x as self",
            "print(self := n)",
            "del self",
            "del x, (self)",
            "[x for self in n]",
            "lambda self: 0",
            "lambda *self: 0",
            "def inner(self): pass",
            "def inner(x, *self): pass",
            "def inner(**self: int): pass",
            "def inner(self=n): pass",
            "def inner(self: int = n): pass",
            "def inner(): nonlocal self",
            "def self(): pass",
            "class self: pass",
            "class B:\n            def run(self): pass",
            "match n:\n            case self: pass",
            "match n:\n            case [x, *self]: pass",
            "match n:\n            case {'x': self}: pass",
            "match n:\n            case {**self}: pass",
            "match n:\n            case B(x=self): pass",
            "match n:\n            case B() as self: pass",
            "match n:\n            case (1 | 2) as self: pass",
            "type self = int",
        ] {
            for body in [
                format!("{rebinding}\n        getattr(self, n)"),
                format!("getattr(self, n)\n        {rebinding}"),
            ] {
                let source = format!("class A:\n    def run(self, n):\n        {body}\n");
                assert!(!reads_instance(&source), "{source}");
            }
        }
    }

    #[test]
    fn rebinding_the_module_name_is_found() {
        for (source, expected) in [
            (
                "print(__name__)\nf.__name__ = 'x'\nf(__name__='x')\n",
                false,
            ),
            ("sys.modules[__name__] = other\n", false),
            ("__name__ = 'x'\n", true),
            ("def f(__name__): pass\n", true),
            ("def f():\n    global __name__\n", true),
        ] {
            let tree = parser::parse_source(source.as_bytes(), LangId::Python).unwrap();
            let bindings = ReceiverBindings::collect(tree.root_node(), source.as_bytes());
            assert_eq!(bindings.rebinds_module_name, expected, "{source}");
        }
    }
}
