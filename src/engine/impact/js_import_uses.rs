//! import した名前が変えた宣言の名前と違うときも、その利用を集める。
//!
//! 既定の公開 (`import toYen from "./rates"`)・改名した再公開・名前空間 (`import * as`・`export * as`) と、
//! `require` で受けたモジュール全体を通すと、利用する側に宣言の名前が現れないか、現れても、どのモジュールの
//! ものか分からない。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use tree_sitter::{Node, Point};

use super::ts_barrels::{Exported, TsBarrelIndex};
use super::ts_const_aliases::{Binding, module_imports, visit_scoped_bindings};
use crate::engine::js_require::{self, Required, property_name, required};
use crate::engine::js_string::quoted_contents;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

/// ファイルの中の、import と `require` で受けたものの使われ方。
pub(super) struct Uses<'tree, T> {
    /// 変えた宣言を読む所。
    pub(super) changed: Vec<(Node<'tree>, T)>,
    /// 取り込む先のファイルと、たどって着いた宣言のファイル。
    pub(super) reached: HashSet<String>,
    /// 何の属性か分からない `value.convert` の位置。
    pub(super) members: HashSet<Point>,
}

/// たどって着いた宣言。
pub(super) enum Found<T> {
    Changed(T),
    /// 変えた宣言だが、名前の走査で集まる。
    ByName,
    Unchanged,
}

enum Target<T> {
    Changed(T),
    Module(String),
    /// 変えた宣言ではないもの。
    Other,
}

/// `path` のファイルの、import を通した使われ方。
///
/// `find` は、宣言のファイルと名前、利用に書いた名前から、変えた宣言を返す。`is_wanted` は、変えた宣言の名前か。
pub(super) fn read<'tree, T: Copy>(
    root: Node<'tree>,
    source: &[u8],
    path: &str,
    modules: &TsBarrelIndex,
    find: impl FnMut(&str, &str, &str) -> Found<T>,
    is_wanted: impl Fn(&str) -> bool,
) -> Uses<'tree, T> {
    let mut reader = Reader {
        source,
        path,
        modules,
        find,
        uses: Uses {
            changed: Vec::new(),
            reached: HashSet::new(),
            members: HashSet::new(),
        },
    };
    let bindings = reader.root_bindings(root);
    reader.read_members(root, is_wanted);
    let mut uses = Vec::new();
    visit_scoped_bindings(
        root,
        source,
        &bindings,
        |declarator| reader.declared(declarator),
        |node, ancestors, _, target| {
            uses.push((
                node,
                ancestors.to_vec(),
                match target {
                    Target::Changed(changed) => Target::Changed(*changed),
                    Target::Module(file) => Target::Module(file.clone()),
                    Target::Other => Target::Other,
                },
            ));
        },
    );
    for (node, ancestors, target) in uses {
        match target {
            Target::Changed(changed) => reader.uses.changed.push((node, changed)),
            Target::Module(file) => reader.read_module(node, &ancestors, file),
            Target::Other => reader.forget_member(node, ancestors.last().copied()),
        }
    }
    reader.read_immediate_requires(root);
    reader.uses
}

struct Reader<'s, 'tree, T, F> {
    source: &'s [u8],
    path: &'s str,
    modules: &'s TsBarrelIndex,
    find: F,
    uses: Uses<'tree, T>,
}

impl<'s, 'tree, T: Copy, F: FnMut(&str, &str, &str) -> Found<T>> Reader<'s, 'tree, T, F> {
    /// 名前の走査で集まるものと、行き先の分からないものは `None`。
    fn target(&mut self, specifier: &str, name: Option<&str>, used: &str) -> Option<Target<T>> {
        match self.modules.imported(self.path, specifier, name) {
            Some(Exported::Declaration { file, name }) => match self.found(file, &name, used) {
                Found::Changed(changed) => Some(Target::Changed(changed)),
                Found::ByName => None,
                Found::Unchanged => Some(Target::Other),
            },
            Some(Exported::Module(file)) => {
                self.uses.reached.insert(file.clone());
                Some(Target::Module(file))
            }
            // 別のパッケージの、モジュール全体。
            None => name.is_none().then_some(Target::Other),
        }
    }

    fn found(&mut self, file: String, name: &str, used: &str) -> Found<T> {
        let found = (self.find)(&file, name, used);
        self.uses.reached.insert(file);
        found
    }

    /// `value.convert` の `convert` を覚える。`exports.convert` は、このファイルの公開名。
    fn read_members(&mut self, root: Node<'tree>, is_wanted: impl Fn(&str) -> bool) {
        let _: std::ops::ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
            if node.kind() == "member_expression"
                && let Some(property) = node.child_by_field_name("property")
                && is_wanted(self.text(property))
                && let Some(object) = node.child_by_field_name("object")
                && !matches!(self.text(object), "exports" | "module.exports")
            {
                self.uses.members.insert(property.start_position());
            }
            std::ops::ControlFlow::Continue(Walk::Descend)
        });
    }

    /// 変えた宣言ではないと分かった `object` の属性を忘れる。
    fn forget_member(&mut self, object: Node<'tree>, parent: Option<Node<'tree>>) {
        let field = |name| parent.and_then(|parent| parent.child_by_field_name(name));
        if field("object").is_some_and(|part| part.id() == object.id())
            && let Some(property) = field("property")
        {
            self.uses.members.remove(&property.start_position());
        }
    }

    /// ファイル直下の import と `require` で受けた名前。
    fn root_bindings(&mut self, root: Node<'tree>) -> HashMap<Cow<'s, str>, Binding<Target<T>>> {
        let mut found = Vec::new();
        module_imports(
            root,
            self.source,
            |module, local, exported, type_only, _| {
                let name = exported.map(Cow::into_owned);
                found.push((local, module.to_owned(), name, type_only));
            },
        );
        let mut cursor = root.walk();
        for statement in root.named_children(&mut cursor) {
            match statement.kind() {
                "import_statement" => {
                    // `import toYen = require("./rates")`。
                    let mut cursor = statement.walk();
                    let clause = statement
                        .named_children(&mut cursor)
                        .find(|child| child.kind() == "import_require_clause");
                    let module = clause.and_then(|clause| clause.child_by_field_name("source"));
                    let name = clause.and_then(|clause| clause.named_child(0));
                    if let Some((module, name)) = module.zip(name)
                        && let Some(module) = quoted_contents(self.text(module))
                    {
                        found.push((self.text(name).into(), module.to_owned(), None, false));
                    }
                }
                "lexical_declaration" | "variable_declaration" => {
                    let mut cursor = statement.walk();
                    for declarator in statement.named_children(&mut cursor) {
                        for (local, from) in required_names(declarator, self.source) {
                            found.push((self.text(local).into(), from.specifier, from.name, false));
                        }
                    }
                }
                // `let toYen; toYen = require("./rates");`
                "expression_statement" => {
                    let assignment = statement
                        .named_child(0)
                        .filter(|node| node.kind() == "assignment_expression");
                    let field = |name| assignment.and_then(|node| node.child_by_field_name(name));
                    let left = field("left").filter(|left| left.kind() == "identifier");
                    let from = field("right").and_then(|right| required(right, self.source));
                    if let Some((left, from)) = left.zip(from) {
                        found.push((self.text(left).into(), from.specifier, from.name, false));
                    }
                }
                _ => {}
            }
        }
        let mut bindings = HashMap::new();
        let mut names = HashSet::new();
        for (local, module, name, type_only) in found {
            if !names.insert(local.clone()) {
                bindings.remove(&local);
                continue;
            }
            if let Some(target) = self.target(&module, name.as_deref(), &local) {
                bindings.insert(local, Binding { target, type_only });
            }
        }
        bindings
    }

    /// 関数の中などの宣言子が、`require` で受けた名前。
    fn declared(&mut self, declarator: Node<'tree>) -> Vec<(String, Binding<Target<T>>)> {
        required_names(declarator, self.source)
            .into_iter()
            .filter_map(|(local, from)| {
                let local = self.text(local).to_owned();
                let target = self.target(&from.specifier, from.name.as_deref(), &local)?;
                Some((
                    local,
                    Binding {
                        target,
                        type_only: false,
                    },
                ))
            })
            .collect()
    }

    /// 名前に受けずに使う `require("./rates").convert(1)`。
    fn read_immediate_requires(&mut self, root: Node<'tree>) {
        if memchr::memmem::find(self.source, b"require").is_none()
            && memchr::memmem::find(self.source, b"import(").is_none()
        {
            return;
        }
        let mut ancestors: Vec<Node<'tree>> = Vec::new();
        let _: std::ops::ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
            ancestors.truncate(depth);
            if node.kind() == "call_expression"
                && let Some(Required {
                    specifier,
                    name: None,
                }) = required(node, self.source)
                && let Some(Exported::Module(file)) =
                    self.modules.imported(self.path, &specifier, None)
            {
                self.read_module(node, &ancestors, file);
            }
            ancestors.push(node);
            std::ops::ControlFlow::Continue(Walk::Descend)
        });
    }

    fn text(&self, node: Node<'_>) -> &'s str {
        node.utf8_text(self.source).unwrap_or_default()
    }

    /// `file` のモジュール全体を指す式 `node` の使われ方。
    fn read_module(&mut self, node: Node<'tree>, ancestors: &[Node<'tree>], file: String) {
        let mut file = file;
        let mut object = node;
        for &outer in ancestors.iter().rev() {
            let field = |name| outer.child_by_field_name(name);
            let is_object = |name| field(name).is_some_and(|part| part.id() == object.id());
            let member = match outer.kind() {
                // `(await import("./rates")).convert`。
                "await_expression" | "parenthesized_expression" => {
                    object = outer;
                    continue;
                }
                "member_expression" if is_object("object") => field("property"),
                "subscript_expression" if is_object("object") => field("index"),
                "nested_type_identifier" if is_object("module") => field("name"),
                "variable_declarator" if is_object("value") => {
                    // `require` をそのまま受けた名前は、別に読む。
                    if object.kind() != "call_expression" && object.kind() != "await_expression" {
                        self.read_pattern(field("name"), &file);
                    }
                    return;
                }
                // 読み込むだけの所と、受ける名前。公開し直すだけの所は、参照をまとめるときに情報扱いにする。
                "expression_statement" => return,
                "assignment_expression" if is_object("left") => return,
                _ => {
                    self.read_whole(object, &file);
                    return;
                }
            };
            let Some((member, name)) =
                member.and_then(|member| Some((member, property_name(member, self.source)?)))
            else {
                return;
            };
            match self.modules.exported(&file, &name) {
                Some(Exported::Declaration { file, name: origin }) => {
                    // `rates["convert"]` の名前は、名前の走査では見つからない。
                    let used = if member.kind() == "string" { "" } else { &name };
                    match self.found(file, &origin, used) {
                        Found::Changed(changed) => self.uses.changed.push((member, changed)),
                        Found::ByName => {}
                        Found::Unchanged => {
                            self.uses.members.remove(&member.start_position());
                        }
                    }
                    return;
                }
                Some(Exported::Module(inner)) => {
                    self.uses.reached.insert(inner.clone());
                    file = inner;
                    object = outer;
                }
                None => return,
            }
        }
    }

    /// `const { convert } = rates` の `convert`。
    fn read_pattern(&mut self, pattern: Option<Node<'tree>>, file: &str) {
        let whole = Required {
            specifier: String::new(),
            name: None,
        };
        let pattern = pattern.filter(|pattern| pattern.kind() == "object_pattern");
        for (local, member) in pattern
            .into_iter()
            .flat_map(|pattern| js_require::bindings(pattern, &whole, self.source))
        {
            let Some(name) = member.name else {
                continue;
            };
            if let Some(Exported::Declaration { file, name: origin }) =
                self.modules.exported(file, &name)
                && let Found::Changed(changed) = self.found(file, &origin, &name)
            {
                self.uses.changed.push((local, changed));
            }
        }
    }

    /// `module.exports = convert` を受けた値を、そのまま使う所。
    fn read_whole(&mut self, node: Node<'tree>, file: &str) {
        if let Some(Exported::Declaration { file, name }) = self.modules.whole(file) {
            let used = match node.kind() {
                "identifier" => self.text(node),
                _ => "",
            };
            if let Found::Changed(changed) = self.found(file, &name, used) {
                self.uses.changed.push((node, changed));
            }
        }
    }
}

/// 宣言子が、`require` で受けた名前。
fn required_names<'t>(declarator: Node<'t>, source: &[u8]) -> Vec<(Node<'t>, Required)> {
    let field = |name| declarator.child_by_field_name(name);
    let value = field("value").and_then(|value| required(value, source));
    let (Some(target), Some(value)) = (field("name"), value) else {
        return Vec::new();
    };
    js_require::bindings(target, &value, source)
}
