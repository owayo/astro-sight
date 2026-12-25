//! JavaScript・TypeScript: CommonJS の公開名は、`require("./rates")` で受けたものの属性として指す。
//!
//! 公開名を消すか変えると、残った `rates.round(1)` や `const { round } = require("./rates")` は `undefined` になる。
//! ES Modules の宣言の削除は `api.rm` に出る。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use tree_sitter::Node;

use super::{
    Declaration, Found, Read, Removals, Side, Site, SourceFile, Tracked, Versions, directory,
};
use crate::engine::impact::ts_const_aliases::{Binding, module_imports, visit_scoped_bindings};
use crate::engine::js_require::{self, Required, property_name, required};
use crate::engine::parser;
use crate::engine::symbols::js_module_exports::{Exported, ModuleExports};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

/// CommonJS の公開名。
pub(super) fn declarations(root: Node<'_>, source: &[u8]) -> Vec<Declaration> {
    let exports = ModuleExports::collect(root, source);
    exports
        .keys
        .into_iter()
        .map(|(name, at)| Declaration::named(name, at, "variable"))
        .collect()
}

/// 参照のあるファイル。
pub(super) struct File {
    is_broken: bool,
    uses: Vec<Use>,
}

struct Use {
    name: String,
    site: Site,
    /// 取り込む先。
    specifier: String,
}

impl File {
    pub(super) fn sites(&mut self) -> Vec<&mut Site> {
        self.uses.iter_mut().map(|one| &mut one.site).collect()
    }
}

pub(super) fn read(file: &SourceFile<'_, '_>, is_wanted: &dyn Fn(&str) -> bool) -> File {
    let mut reader = Reader {
        file,
        is_wanted,
        uses: Vec::new(),
    };
    let modules = reader.root_modules();
    let mut reads = Vec::new();
    visit_scoped_bindings(
        file.root,
        file.source,
        &modules,
        |declarator| {
            let names = reader.required_names(declarator);
            let names = names.into_iter();
            names
                .map(|(name, target)| {
                    let type_only = false;
                    (name, Binding { target, type_only })
                })
                .collect()
        },
        |node, ancestors, _, specifier: &String| {
            reads.push((node, ancestors.last().copied(), specifier.clone()));
        },
    );
    for (node, parent, specifier) in reads {
        reader.read_member(node, parent, &specifier);
    }
    reader.read_immediate_requires();
    File {
        is_broken: file.root.has_error(),
        uses: reader.uses,
    }
}

struct Reader<'a, 'tree> {
    file: &'a SourceFile<'a, 'tree>,
    is_wanted: &'a dyn Fn(&str) -> bool,
    uses: Vec<Use>,
}

impl<'a, 'tree> Reader<'a, 'tree> {
    fn add(&mut self, name: &str, at: Node<'_>, specifier: &str) {
        if (self.is_wanted)(name) {
            self.uses.push(Use {
                name: name.to_owned(),
                site: Site::of(at),
                specifier: specifier.to_owned(),
            });
        }
    }

    /// ファイル直下で受けたモジュール全体の名前。名前を書いて受けたものは、その場で利用に数える。
    fn root_modules(&mut self) -> HashMap<std::borrow::Cow<'a, str>, Binding<String>> {
        let SourceFile { root, source, .. } = *self.file;
        let mut modules = HashMap::new();
        module_imports(root, source, |module, local, exported, _, _| {
            // CommonJS のモジュールを既定の公開で受けると、モジュール全体になる。
            if exported.is_none_or(|name| name == "default") {
                let target = module.to_owned();
                let type_only = false;
                modules.insert(local, Binding { target, type_only });
            }
        });
        let mut cursor = root.walk();
        for statement in root.named_children(&mut cursor) {
            match statement.kind() {
                "import_statement" => self.read_import(statement),
                "lexical_declaration" | "variable_declaration" => {
                    let mut cursor = statement.walk();
                    for declarator in statement.named_children(&mut cursor) {
                        for (name, target) in self.required_names(declarator) {
                            let type_only = false;
                            modules.insert(name.into(), Binding { target, type_only });
                        }
                    }
                }
                _ => {}
            }
        }
        modules
    }

    /// `import { round } from "./rates.cjs"`。
    fn read_import(&mut self, statement: Node<'tree>) {
        let Some(module) = statement
            .child_by_field_name("source")
            .and_then(|module| js_require::property_name(module, self.file.source))
        else {
            return;
        };
        let _: ControlFlow<()> = walk_preorder(statement, Children::Named, |node, _| {
            if node.kind() == "import_specifier"
                && let Some(name) = node.child_by_field_name("name")
            {
                let text = self.file.text(name).to_owned();
                self.add(&text, name, &module);
            }
            ControlFlow::Continue(Walk::Descend)
        });
    }

    /// 宣言子が `require` で受けた、モジュール全体の名前。
    fn required_names(&mut self, declarator: Node<'tree>) -> Vec<(String, String)> {
        let source = self.file.source;
        let field = |name| declarator.child_by_field_name(name);
        let value = field("value").and_then(|value| required(value, source));
        let (Some(target), Some(value)) = (field("name"), value) else {
            return Vec::new();
        };
        let mut modules = Vec::new();
        for (local, from) in js_require::bindings(target, &value, source) {
            match from.name {
                Some(name) if value.name.is_none() => self.add(&name, local, &from.specifier),
                // `require("./rates").round` は、属性として読む。
                Some(_) => {}
                None => modules.push((self.file.text(local).to_owned(), from.specifier)),
            }
        }
        modules
    }

    /// `rates.round` と `const { round } = rates`。
    fn read_member(&mut self, object: Node<'tree>, parent: Option<Node<'tree>>, specifier: &str) {
        let Some(parent) = parent else {
            return;
        };
        let source = self.file.source;
        let field = |name| parent.child_by_field_name(name);
        let is_object = |name| field(name).is_some_and(|part| part.id() == object.id());
        let member = match parent.kind() {
            "member_expression" if is_object("object") => field("property"),
            "subscript_expression" if is_object("object") => field("index"),
            "variable_declarator" if is_object("value") => {
                let whole = Required {
                    specifier: specifier.to_owned(),
                    name: None,
                };
                let target = field("name").filter(|target| target.kind() == "object_pattern");
                let names = target.map(|target| js_require::bindings(target, &whole, source));
                for (local, from) in names.into_iter().flatten() {
                    if let Some(name) = from.name {
                        self.add(&name, local, specifier);
                    }
                }
                return;
            }
            _ => return,
        };
        if let Some(member) = member
            && let Some(name) = property_name(member, source)
        {
            self.add(&name, member, specifier);
        }
    }

    /// `require("./rates").round(1)`。
    fn read_immediate_requires(&mut self) {
        let SourceFile { root, source, .. } = *self.file;
        let mut ancestors: Vec<Node<'tree>> = Vec::new();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
            ancestors.truncate(depth);
            let parent = ancestors.last().copied();
            if node.kind() == "call_expression"
                && let Some(module) = required(node, source)
                && parent.is_some_and(|parent| parent.kind() != "variable_declarator")
            {
                self.read_member(node, parent, &module.specifier);
            }
            ancestors.push(node);
            ControlFlow::Continue(Walk::Descend)
        });
    }
}

/// `importer` に書いた相対の `specifier` が読みうるファイル。Node.js が探す順に並ぶ。
fn candidates(importer: &str, specifier: &str) -> Vec<String> {
    if !specifier.starts_with('.') {
        return Vec::new();
    }
    let mut parts: Vec<&str> = directory(importer).split('/').collect();
    parts.retain(|part| !part.is_empty());
    for part in specifier.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Vec::new();
                }
            }
            part => parts.push(part),
        }
    }
    let base = parts.join("/");
    const EXTENSIONS: [&str; 8] = ["js", "json", "cjs", "mjs", "ts", "tsx", "cts", "jsx"];
    let index = match base.is_empty() {
        true => "index".to_owned(),
        false => format!("{base}/index"),
    };
    let named = EXTENSIONS.map(|extension| format!("{base}.{extension}"));
    let indexed = EXTENSIONS.map(|extension| format!("{index}.{extension}"));
    std::iter::once(base).chain(named).chain(indexed).collect()
}

/// 変更後のモジュールが、名前を渡すか。決まらなければ `None`。
fn provides(path: &str, name: &str, versions: &Versions<'_>) -> Option<bool> {
    let mut visited = HashSet::new();
    let mut pending = vec![path.to_owned()];
    let mut is_certain = true;
    while let Some(path) = pending.pop() {
        if !visited.insert(path.clone()) {
            continue;
        }
        let lang = LangId::from_path(camino::Utf8Path::new(&path)).ok();
        let source = versions.read(Side::New, &path);
        let Some((lang, source)) = lang.zip(source) else {
            is_certain = false;
            continue;
        };
        let Ok(tree) = parser::parse_source(&source, lang) else {
            return None;
        };
        let root = tree.root_node();
        let exports = ModuleExports::collect(root, &source);
        if exports.names.contains_key(name) {
            return Some(true);
        }
        // ES Modules の公開名は、ここでは読まない。
        is_certain &= !exports.is_open && !root.has_error();
        let mut cursor = root.walk();
        is_certain &= root
            .named_children(&mut cursor)
            .all(|statement| statement.kind() != "export_statement");
        let whole = match exports.whole {
            Some(Exported::Required(whole)) if whole.name.is_none() => Some(whole.specifier),
            Some(Exported::Required(_)) => {
                is_certain = false;
                None
            }
            _ => None,
        };
        for specifier in exports.spreads.iter().chain(&whole) {
            match existing(&path, specifier, versions) {
                Some(next) => pending.push(next),
                None => is_certain = false,
            }
        }
    }
    is_certain.then_some(false)
}

fn existing(importer: &str, specifier: &str, versions: &Versions<'_>) -> Option<String> {
    candidates(importer, specifier)
        .into_iter()
        .find(|path| versions.read(Side::New, path).is_some())
}

pub(super) fn judge(
    removals: &Removals,
    files: &[Read<File>],
    versions: &Versions<'_>,
    found: &mut Found<'_>,
) {
    // (取り込む先のファイル, 名前) → 変更後も渡すか。
    let mut known: HashMap<(String, String), Option<bool>> = HashMap::new();
    for file in files {
        for one in &file.content.uses {
            let candidates = candidates(&file.path, &one.specifier);
            for (index, removal) in removals.named(Tracked::JavaScript, &one.name) {
                if !candidates.contains(&removal.old_path) {
                    continue;
                }
                let now = existing(&file.path, &one.specifier, versions);
                let is_kept = match now {
                    // 取り込む先そのものが無くなった。
                    None => Some(false),
                    Some(now) => *known
                        .entry((now.clone(), one.name.clone()))
                        .or_insert_with(|| provides(&now, &one.name, versions)),
                };
                if is_kept != Some(true) {
                    let is_certain = is_kept == Some(false) && !file.content.is_broken;
                    found.add(index, &file.path, &one.site, is_certain);
                }
            }
        }
    }
}
