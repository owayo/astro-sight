//! ファイル直下の宣言のうち、名前か明示した型・引数が変わり、ほかのファイルでまだ使っているもの。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::Path;

use aho_corasick::AhoCorasick;
use tree_sitter::Node;

use super::super::{Change, Declaration, children, directory, has_word, share_a_target};
use super::{Delta, Group, Rows, Sources, TypeIndex, c_family, is_word, parse, visit};
use crate::engine::calls::EnclosingCallers;
use crate::engine::go_scope::{GoFile, GoName};
use crate::engine::impact::BindingChange;
use crate::engine::impact::test_context::{TestRegions, is_test_file_path};
use crate::engine::symbols::file_scope::{self, Binding};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::engine::{own_bindings, swift_scope};
use crate::language::LangId;
use crate::models::symbol::{SymbolKind, symbol_kind_str};

pub(super) struct Changed {
    declaration: Declaration,
    package: String,
    signatures: Option<(String, String)>,
}

fn text<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    node.utf8_text(source).unwrap_or_default()
}

fn package(root: Node<'_>, source: &[u8]) -> String {
    let mut cursor = root.walk();
    let header = root.named_children(&mut cursor).find(|n| {
        matches!(
            n.kind(),
            "package_clause"
                | "package_declaration"
                | "package_header"
                | "file_scoped_namespace_declaration"
                | "namespace_definition"
                | "namespace_declaration"
        )
    });
    header
        .and_then(|node| {
            node.child_by_field_name("name")
                .or_else(|| node.named_child(0))
        })
        .map(|n| text(n, source).to_owned())
        .unwrap_or_default()
}

/// 文字列リテラルの中身と字句境界を保つ。引数が空のマクロと定数マクロも区別する。
fn tokens(binding: &Binding<'_>, source: &[u8]) -> String {
    let mut parts = Vec::new();
    for &node in &binding.contract {
        let mut optional = None;
        let _: ControlFlow<()> = walk_preorder(node, Children::All, |n, _| {
            if n.is_extra() || Some(n) == optional {
                return ControlFlow::Continue(Walk::Skip);
            }
            // TypeScript では共用体・交差型の先頭の記号だけを省ける。
            if binding.declaration.kind() == "type_alias_declaration"
                && matches!(n.kind(), "union_type" | "intersection_type")
            {
                optional = n.child(0).filter(|first| matches!(first.kind(), "|" | "&"));
            }
            if n.child_count() == 0 || n.kind().contains("string") {
                parts.push(text(n, source));
                return ControlFlow::Continue(Walk::Skip);
            }
            ControlFlow::Continue(Walk::Descend)
        });
    }
    parts.join(" ")
}

pub(super) fn compare(
    path: &str,
    lang: LangId,
    (old, before): (Node<'_>, &[u8]),
    after: Option<(Node<'_>, &[u8])>,
) -> Vec<Changed> {
    let previous = file_scope::read(old, before, lang);
    if previous.is_empty() {
        return Vec::new();
    }
    let now = after
        .map(|(root, source)| file_scope::read(root, source, lang))
        .unwrap_or_default();
    let source = after.map_or(&[][..], |(_, source)| source);
    let key = |one: &Binding<'_>, bytes: &[u8]| {
        (
            one.owner.map(|n| text(n, bytes).to_owned()),
            text(one.name, bytes).to_owned(),
        )
    };
    let mut current = HashMap::new();
    for binding in &now {
        current
            .entry(key(binding, source))
            .and_modify(|item| *item = None)
            .or_insert(Some(binding));
    }
    let scope = package(old, before);
    let mut seen = HashSet::new();
    let mut changes = Vec::new();
    for binding in &previous {
        if !binding.public {
            continue;
        }
        if c_family::is_unit(lang, path)
            && !children(binding.declaration)
                .into_iter()
                .any(|n| matches!(text(n, before), "extern" | "inline"))
        {
            continue;
        }
        let name = key(binding, before);
        if !seen.insert(name.clone()) {
            continue;
        }
        let signatures = match current.get(&name) {
            Some(Some(other)) if other.public => {
                if binding.kind != SymbolKind::Macro
                    && (binding.contract.is_empty() || other.contract.is_empty())
                {
                    continue;
                }
                let old = tokens(binding, before);
                let new = tokens(other, source);
                if old == new {
                    continue;
                }
                Some((old, new))
            }
            Some(None) => continue,
            _ => {
                if after.is_some_and(|(root, _)| root.has_error()) && has_word(source, &name.1) {
                    continue;
                }
                // 注釈型ごと消した場合は型の削除で報告する。
                if lang == LangId::Java
                    && let Some(owner) = &name.0
                    && !current.contains_key(&(None, owner.clone()))
                {
                    continue;
                }
                None
            }
        };
        let declaration = Declaration::named(name.1, binding.name, symbol_kind_str(binding.kind))
            .owned_by(name.0);
        changes.push(Changed {
            declaration,
            package: scope.clone(),
            signatures,
        });
    }
    changes
}

pub(super) fn find(
    sources: &Sources<'_>,
    types: &mut TypeIndex,
    group: Group,
    deltas: &[&Delta],
    rows: &mut Rows,
    api: &mut Vec<BindingChange>,
) {
    let items: Vec<_> = deltas
        .iter()
        .flat_map(|delta| {
            delta
                .bindings
                .iter()
                .map(move |item| (delta.path.as_str(), item))
        })
        .collect();
    if items.is_empty() {
        return;
    }
    let mut wanted: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, (_, item)) in items.iter().enumerate() {
        wanted
            .entry(&item.declaration.name)
            .or_default()
            .push(index);
    }
    let matcher = AhoCorasick::new(wanted.keys()).ok();
    let read = |path: &Path, _| {
        let (path, source) = sources.read(path)?;
        if is_test_file_path(&path)
            || matcher.as_ref().is_some_and(|m| {
                !m.find_overlapping_iter(&source)
                    .any(|one| is_word(&source, one.start(), one.end()))
            })
        {
            return None;
        }
        let (tree, lang) = parse(Path::new(&path), &source)?;
        let root = tree.root_node();
        let own: HashSet<_> = file_scope::read(root, &source, lang)
            .iter()
            .map(|one| text(one.name, &source))
            .collect();
        let scope = package(root, &source);
        let tests = TestRegions::in_tree(&path, root, &source, lang);
        let callers = EnclosingCallers::collect(root, &source, lang);
        let mut found = Vec::new();
        let mut parents = Vec::new();
        let mut links = Links::default();
        links.read(root, lang, &source);
        let selected = |name: &str| wanted.contains_key(name);
        let go = (lang == LangId::Go).then(|| GoFile::read(root, &source, selected));
        let swift = (lang == LangId::Swift).then(|| swift_scope::names(root, &source, selected));
        let locals = matches!(lang, LangId::C | LangId::Cpp)
            .then(|| own_bindings::read(root, &source, lang, &selected));
        let mut hidden_until: HashMap<&str, usize> = HashMap::new();
        let mut targets = HashMap::new();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |n, depth| {
            parents.truncate(depth);
            parents.push(n);
            if lang == LangId::Kotlin
                && matches!(n.kind(), "parameter" | "variable_declaration")
                && let Some(id) = n
                    .named_child(0)
                    .filter(|id| id.kind() == "simple_identifier")
                && let Some(scope) = parents.iter().rev().find(|node| {
                    matches!(
                        node.kind(),
                        "statements" | "function_declaration" | "lambda_literal"
                    )
                })
            {
                let end = hidden_until.entry(text(id, &source)).or_default();
                *end = (*end).max(scope.end_byte());
            }
            if !matches!(
                n.kind(),
                "identifier"
                    | "type_identifier"
                    | "simple_identifier"
                    | "name"
                    | "constant"
                    | "field_identifier"
            ) {
                return ControlFlow::Continue(Walk::Descend);
            }
            let name = text(n, &source);
            let at = n.start_position();
            if let Some(indices) = wanted.get(name)
                && !own.contains(name)
                && !tests.contains(at)
                && !hidden_until
                    .get(name)
                    .is_some_and(|&end| n.start_byte() < end)
                && !go.as_ref().is_some_and(|file| {
                    matches!(
                        file.name_at(at),
                        Some(GoName::Unrelated | GoName::InterfaceMethod)
                    )
                })
                && !swift.as_ref().is_some_and(|names| {
                    names.non_functions.contains(&at) || names.members.contains(&at)
                })
                && !locals.as_ref().is_some_and(|bindings| {
                    bindings.excludes(
                        own_bindings::ChangedFunction {
                            name,
                            is_free: true,
                            place: None,
                        },
                        at,
                    )
                })
            {
                for &i in indices {
                    let (from, item) = items[i];
                    if path == from {
                        continue;
                    }
                    let linked = targets
                        .entry(i)
                        .or_insert_with(|| links.reaches(lang, &path, &scope, from, item));
                    if *linked && links.used_here(lang, from, item, &parents, &source) {
                        found.push((i, at, callers.at(at.row, at.column).map(str::to_owned)));
                    }
                }
            }
            ControlFlow::Continue(Walk::Descend)
        });
        Some((path, found))
    };
    let mut files = visit(types, sources.dir, group, read).unwrap_or_default();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut reported = HashSet::new();
    for (path, found) in files {
        for (index, at, caller) in found {
            let (from, item) = items[index];
            let change = if item.signatures.is_some() {
                Change::Modified
            } else {
                Change::Removed
            };
            let decl = &item.declaration;
            rows.add((from, decl, change), (&path, at, caller), true);
            if reported.insert(index) {
                api.push(BindingChange {
                    path: from.to_owned(),
                    name: decl.owner.as_ref().map_or_else(
                        || decl.name.clone(),
                        |owner| format!("{owner}.{}", decl.name),
                    ),
                    kind: decl.kind,
                    signatures: item.signatures.clone(),
                });
            }
        }
    }
}

#[derive(Default)]
struct Links {
    imports: Vec<String>,
    files: Vec<String>,
    modules: Vec<(String, String)>,
}

impl Links {
    /// 構文木上の import / include に限定し、コメントや文字列中の例を使わない。
    fn read(&mut self, root: Node<'_>, lang: LangId, source: &[u8]) {
        for n in children(root) {
            match n.kind() {
                "preproc_include" => {
                    if let Some(path) = n.child_by_field_name("path") {
                        self.files
                            .push(text(path, source).trim_matches(['"', '<', '>']).to_owned());
                    }
                }
                "import_statement" if lang == LangId::Python => {
                    for target in children(n) {
                        let module = target.child_by_field_name("name").unwrap_or(target);
                        let alias = target.child_by_field_name("alias").unwrap_or(module);
                        self.modules.push((
                            text(module, source).to_owned(),
                            text(alias, source).to_owned(),
                        ));
                    }
                }
                "import_from_statement"
                | "import_statement"
                | "import_declaration"
                | "import_header"
                | "import_list"
                | "using_directive"
                | "use_declaration"
                | "namespace_use_declaration" => {
                    self.imports.push(text(n, source).to_owned());
                }
                "call"
                    if lang == LangId::Ruby
                        && n.child_by_field_name("method").is_some_and(|m| {
                            matches!(text(m, source), "require" | "require_relative" | "load")
                        }) =>
                {
                    if let Some(arg) = n
                        .child_by_field_name("arguments")
                        .and_then(|n| n.named_child(0))
                    {
                        self.files
                            .push(text(arg, source).trim_matches(['\'', '"']).to_owned());
                    }
                }
                "expression_statement" if lang == LangId::Php => {
                    if let Some(expr) = n.named_child(0).filter(|n| {
                        matches!(
                            n.kind(),
                            "require_expression"
                                | "require_once_expression"
                                | "include_expression"
                                | "include_once_expression"
                        )
                    }) && let Some(arg) = expr.named_child(0)
                    {
                        let relative = arg.kind() == "binary_expression"
                            && arg.child_by_field_name("left").is_some_and(|left| {
                                text(left, source).eq_ignore_ascii_case("__DIR__")
                            });
                        let value = if relative {
                            arg.child_by_field_name("right")
                        } else {
                            Some(arg)
                        };
                        if let Some(literal) =
                            value.filter(|node| matches!(node.kind(), "string" | "encapsed_string"))
                        {
                            let file = text(literal, source).trim_matches(['\'', '"']);
                            self.files.push(
                                if relative {
                                    file.trim_start_matches('/')
                                } else {
                                    file
                                }
                                .to_owned(),
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn reaches(&self, lang: LangId, path: &str, scope: &str, from: &str, item: &Changed) -> bool {
        let name = &item.declaration.name;
        let same_dir = directory(path) == directory(from);
        let file = from.rsplit('/').next().unwrap_or(from);
        let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
        let imports = |key: &str| {
            self.imports
                .iter()
                .any(|line| has_word(line.as_bytes(), key))
        };
        match lang {
            LangId::Go => {
                same_dir && scope == item.package
                    || self
                        .imports
                        .iter()
                        .any(|s| s.contains(&format!("/{0}\"", item.package)))
            }
            LangId::Swift => share_a_target(from, path),
            LangId::Java | LangId::Kotlin | LangId::CSharp => {
                scope == item.package || !item.package.is_empty() && imports(&item.package)
            }
            LangId::C | LangId::Cpp | LangId::Ruby | LangId::Php => {
                self.files.iter().any(|link| {
                    let link = link.strip_prefix("./").unwrap_or(link);
                    let target = if lang == LangId::Ruby {
                        from.strip_suffix(".rb").unwrap_or(from)
                    } else {
                        from
                    };
                    resolves(path, link, target) || resolves(path, link, from)
                }) || lang == LangId::Php
                    && !item.package.is_empty()
                    && (scope == item.package || imports(&item.package))
            }
            LangId::Python => {
                self.imports.iter().any(|s| {
                    s.split_whitespace()
                        .nth(1)
                        .and_then(|module| module.rsplit('.').next())
                        == Some(stem)
                        && has_word(s.as_bytes(), name)
                }) || self
                    .modules
                    .iter()
                    .any(|(module, _)| module.rsplit('.').next() == Some(stem))
            }
            LangId::Typescript | LangId::Tsx | LangId::Javascript => {
                self.imports.iter().any(|line| {
                    has_word(line.as_bytes(), name)
                        && line.split(['\'', '"']).nth(1).is_some_and(|p| {
                            p.starts_with('.')
                                && (resolves(path, p, from)
                                    || from
                                        .rsplit_once('.')
                                        .is_some_and(|(target, _)| resolves(path, p, target)))
                        })
                })
            }
            LangId::Rust => same_dir || imports(name),
            LangId::Bash | LangId::Zig | LangId::Xojo => false,
        }
    }
    fn used_here(
        &self,
        lang: LangId,
        from: &str,
        item: &Changed,
        stack: &[Node<'_>],
        source: &[u8],
    ) -> bool {
        let mut parents = stack.iter().rev().skip(1);
        match lang {
            LangId::Rust => parents.take(2).any(|n| {
                n.kind() == "macro_invocation"
                    && n.child_by_field_name("macro").is_some_and(|target| {
                        Some(target.child_by_field_name("name").unwrap_or(target))
                            == stack.last().copied()
                    })
            }),
            LangId::Python => {
                let stem = from
                    .rsplit('/')
                    .next()
                    .unwrap_or(from)
                    .trim_end_matches(".py");
                if let Some(attribute) = parents.next().filter(|n| {
                    n.kind() == "attribute"
                        && n.child_by_field_name("attribute") == stack.last().copied()
                }) {
                    return attribute.child_by_field_name("object").is_some_and(|obj| {
                        self.modules.iter().any(|(module, alias)| {
                            module.rsplit('.').next() == Some(stem) && text(obj, source) == alias
                        })
                    });
                }
                self.imports.iter().any(|s| {
                    s.split_whitespace()
                        .nth(1)
                        .and_then(|module| module.rsplit('.').next())
                        == Some(stem)
                        && has_word(s.as_bytes(), &item.declaration.name)
                })
            }
            LangId::Java if item.declaration.owner.is_some() => {
                let Some(parent) = parents.next() else {
                    return false;
                };
                parent.kind() == "element_value_pair"
                    && parent.child_by_field_name("key") == stack.last().copied()
                    && parents
                        .find(|p| p.kind() == "annotation")
                        .and_then(|n| n.child_by_field_name("name"))
                        .is_some_and(|n| Some(text(n, source)) == item.declaration.owner.as_deref())
            }
            LangId::C | LangId::Cpp => stack.last().is_some_and(|n| n.kind() != "field_identifier"),
            _ => true,
        }
    }
}

/// ソースからの相対経路を diff の経路と比べる。別のフォルダの同名ヘッダーを拾わない。
fn resolves(path: &str, link: &str, target: &str) -> bool {
    let mut parts: Vec<_> = directory(path)
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    for part in link.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return false;
                }
            }
            name => parts.push(name),
        }
    }
    parts.into_iter().eq(target.split('/'))
}
