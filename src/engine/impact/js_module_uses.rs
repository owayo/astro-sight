//! JavaScript・TypeScript のファイルが、別のモジュールから取り込む所。
//!
//! `import`・`export … from`・`require("./rates")`・`import("./rates")` と、モジュール全体を受けた名前の属性
//! (`rates.round`) を読む。取り込む先は解決せず、書いてあるとおりの経路を返す。

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::ts_const_aliases::{Binding, import_name, module_imports, visit_scoped_bindings};
use crate::engine::js_require::{self, Required, property_name, required};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

/// 取り込む所 1 つ。
#[derive(Debug)]
pub(crate) struct ModuleUse<'t> {
    pub(crate) specifier: String,
    /// 取り込む公開名。モジュール全体なら `None`。
    pub(crate) name: Option<String>,
    pub(crate) at: Node<'t>,
    /// 既定の公開で受けたものの属性。CommonJS のモジュールなら公開名で、ES Modules なら違う。
    pub(crate) is_of_default: bool,
    /// 取り込めなくてもよい所 (`try` の中の `require` と、`catch` の付いた `import()`)。
    pub(crate) is_optional: bool,
}

pub(crate) fn module_uses<'t>(root: Node<'t>, source: &[u8]) -> Vec<ModuleUse<'t>> {
    let mut reader = Reader {
        source,
        uses: Vec::new(),
    };
    let modules = reader.read_statements(root);
    let mut reads = Vec::new();
    visit_scoped_bindings(
        root,
        source,
        &modules,
        |declarator| {
            let modules = whole_modules(declarator, source).into_iter();
            modules
                .map(|(name, specifier)| (name, whole(specifier, false)))
                .collect()
        },
        |node, ancestors, _, module: &Whole| {
            reads.push((node, ancestors.last().copied(), module.clone()));
        },
    );
    for (node, parent, module) in reads {
        reader.read_member(node, parent, &module);
    }
    reader.read_calls(root);
    reader.uses
}

/// モジュール全体を受けた名前。
#[derive(Clone)]
struct Whole {
    specifier: String,
    is_default: bool,
}

fn whole(specifier: String, is_default: bool) -> Binding<Whole> {
    Binding {
        target: Whole {
            specifier,
            is_default,
        },
        type_only: false,
    }
}

/// 宣言子が `require` で受けた、モジュール全体の名前。
fn whole_modules(declarator: Node<'_>, source: &[u8]) -> Vec<(String, String)> {
    let field = |name| declarator.child_by_field_name(name);
    let value = field("value").and_then(|value| required(value, source));
    let Some((target, value)) = field("name").zip(value) else {
        return Vec::new();
    };
    js_require::bindings(target, &value, source)
        .into_iter()
        .filter(|(_, from)| from.name.is_none())
        .filter_map(|(local, from)| {
            let local = local.utf8_text(source).ok()?.to_owned();
            Some((local, from.specifier))
        })
        .collect()
}

struct Reader<'s, 't> {
    source: &'s [u8],
    uses: Vec<ModuleUse<'t>>,
}

impl<'s, 't> Reader<'s, 't> {
    fn add(&mut self, specifier: &str, name: Option<String>, at: Node<'t>) {
        self.uses.push(ModuleUse {
            specifier: specifier.to_owned(),
            name,
            at,
            is_of_default: false,
            is_optional: false,
        });
    }

    /// ファイル直下の文。モジュール全体を受けた名前を返す。
    fn read_statements(&mut self, root: Node<'t>) -> HashMap<Cow<'s, str>, Binding<Whole>> {
        let mut modules = HashMap::new();
        module_imports(root, self.source, |module, local, exported, _, _| {
            if exported.as_deref().is_none_or(|name| name == "default") {
                modules.insert(local, whole(module.to_owned(), exported.is_some()));
            }
        });
        let mut cursor = root.walk();
        for statement in root.named_children(&mut cursor) {
            match statement.kind() {
                "import_statement" | "export_statement" => {
                    let mut cursor = statement.walk();
                    let clause = statement
                        .named_children(&mut cursor)
                        .find(|child| child.kind() == "import_require_clause");
                    let holder = clause.unwrap_or(statement);
                    let module = holder.child_by_field_name("source");
                    let text = module.and_then(|module| import_name(module, self.source));
                    let Some((module, text)) = module.zip(text) else {
                        continue;
                    };
                    // `import rates = require("./rates")`。
                    let local = clause.and_then(|clause| clause.named_child(0));
                    let local = local.and_then(|local| import_name(local, self.source));
                    if let Some(local) = local {
                        modules.insert(local, whole(text.clone().into_owned(), false));
                    }
                    self.read_names(statement, module, &text);
                }
                "lexical_declaration" | "variable_declaration" => {
                    let mut cursor = statement.walk();
                    for declarator in statement.named_children(&mut cursor) {
                        for (name, specifier) in whole_modules(declarator, self.source) {
                            modules.insert(name.into(), whole(specifier, false));
                        }
                    }
                }
                _ => {}
            }
        }
        modules
    }

    /// `import`・`export` の文に書いた名前。名前を書かない部分は、モジュール全体とする。
    fn read_names(&mut self, statement: Node<'t>, module: Node<'t>, specifier: &str) {
        let before = self.uses.len();
        let _: ControlFlow<()> = walk_preorder(statement, Children::Named, |node, _| {
            match node.kind() {
                "import_specifier" | "export_specifier" => {
                    if let Some(name) = node.child_by_field_name("name") {
                        let text = match name.kind() {
                            "default" => Some("default".to_owned()),
                            _ => import_name(name, self.source).map(Cow::into_owned),
                        };
                        if text.is_some() {
                            self.add(specifier, text, name);
                        }
                    }
                }
                "import_clause" => {
                    let mut cursor = node.walk();
                    let local = node
                        .named_children(&mut cursor)
                        .find(|child| child.kind() == "identifier");
                    if let Some(local) = local {
                        self.add(specifier, Some("default".to_owned()), local);
                    }
                }
                "namespace_import" => self.add(specifier, None, module),
                _ => {}
            }
            ControlFlow::Continue(Walk::Descend)
        });
        if self.uses.len() == before {
            self.add(specifier, None, module);
        }
    }

    /// モジュール全体を指す `object` の直後の属性。`rates.round`・`const { round } = rates`。
    fn read_member(&mut self, object: Node<'t>, parent: Option<Node<'t>>, module: &Whole) {
        let Some(parent) = parent else {
            return;
        };
        let source = self.source;
        let field = |name| parent.child_by_field_name(name);
        let is_object = |name| field(name).is_some_and(|part| part.id() == object.id());
        let found = match parent.kind() {
            "member_expression" if is_object("object") => field("property"),
            "subscript_expression" if is_object("object") => field("index"),
            "nested_type_identifier" if is_object("module") => field("name"),
            "variable_declarator" if is_object("value") => {
                let from = Required {
                    specifier: module.specifier.clone(),
                    name: None,
                };
                let target = field("name").filter(|target| target.kind() == "object_pattern");
                let names = target.map(|target| js_require::bindings(target, &from, source));
                for (local, from) in names.into_iter().flatten() {
                    if from.name.is_some() {
                        self.add(&module.specifier, from.name, local);
                        self.mark_default(module);
                    }
                }
                return;
            }
            _ => return,
        };
        if let Some(member) = found
            && let Some(name) = property_name(member, source)
        {
            self.add(&module.specifier, Some(name), member);
            self.mark_default(module);
        }
    }

    fn mark_default(&mut self, module: &Whole) {
        if let Some(last) = self.uses.last_mut() {
            last.is_of_default = module.is_default;
        }
    }

    /// `require("./rates")` と `import("./rates")`、その直後に書いた名前。
    fn read_calls(&mut self, root: Node<'t>) {
        if memchr::memmem::find(self.source, b"require").is_none()
            && memchr::memmem::find(self.source, b"import").is_none()
        {
            return;
        }
        let mut ancestors: Vec<Node<'t>> = Vec::new();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
            ancestors.truncate(depth);
            if node.kind() == "call_expression"
                && let Some(module) = required(node, self.source)
            {
                let before = self.uses.len();
                self.add(&module.specifier, None, node);
                self.read_received(node, &ancestors, &module);
                let is_optional = self.is_optional(node, &ancestors);
                for one in &mut self.uses[before..] {
                    one.is_optional = is_optional;
                }
            }
            ancestors.push(node);
            ControlFlow::Continue(Walk::Descend)
        });
    }

    /// `const { round } = require("./rates")` と `(await import("./rates")).round`。
    fn read_received(&mut self, call: Node<'t>, ancestors: &[Node<'t>], module: &Required) {
        let mut value = call;
        for &outer in ancestors.iter().rev() {
            if matches!(
                outer.kind(),
                "await_expression" | "parenthesized_expression"
            ) {
                value = outer;
                continue;
            }
            let module = Whole {
                specifier: module.specifier.clone(),
                is_default: false,
            };
            self.read_member(value, Some(outer), &module);
            return;
        }
    }

    fn is_optional(&self, call: Node<'t>, ancestors: &[Node<'t>]) -> bool {
        let is_part = |outer: Node<'_>, name: &str, inner: Node<'_>| {
            outer
                .child_by_field_name(name)
                .is_some_and(|part| part.id() == inner.id())
        };
        let mut inner = call;
        let mut is_chain = true;
        for &outer in ancestors.iter().rev() {
            let is_caught = || outer.child_by_field_name("handler").is_some();
            if outer.kind() == "try_statement" && is_part(outer, "body", inner) && is_caught() {
                return true;
            }
            // `import("./rates").then(use).catch(() => {})`。
            is_chain &= match outer.kind() {
                "member_expression" => is_part(outer, "object", inner),
                "call_expression" => is_part(outer, "function", inner),
                _ => false,
            };
            let property = outer.child_by_field_name("property").filter(|_| is_chain);
            let property = property.and_then(|name| name.utf8_text(self.source).ok());
            if property == Some("catch") {
                return true;
            }
            inner = outer;
        }
        false
    }
}
