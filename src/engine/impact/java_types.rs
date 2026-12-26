//! Java のトップレベル型と同名の参照を、パッケージが異なると確認できたときだけ除く。
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use tree_sitter::Node;

use super::{FileContext, LangId, parser};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

#[derive(Default)]
pub(super) struct Project {
    sources: HashMap<usize, HashMap<String, String>>,
    packages: HashMap<String, HashSet<String>>,
}

pub(super) fn path_text(text: &str) -> Option<String> {
    let parts: Vec<_> = text.split('.').map(str::trim).collect();
    parts
        .iter()
        .all(|s| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        })
        .then(|| parts.join("."))
}

pub(super) fn package(root: Node<'_>, source: &[u8]) -> Option<String> {
    if root.has_error() || memchr::memmem::find(source, br"\u").is_some() {
        return None;
    }
    let decl = root
        .named_children(&mut root.walk())
        .find(|n| n.kind() == "package_declaration")?;
    let name = decl
        .named_children(&mut decl.walk())
        .find(|n| matches!(n.kind(), "identifier" | "scoped_identifier"))?;
    path_text(name.utf8_text(source).ok()?)
}

fn declares(root: Node<'_>, source: &[u8], name: &str) -> bool {
    root.named_children(&mut root.walk()).any(|node| {
        matches!(
            node.kind(),
            "class_declaration"
                | "interface_declaration"
                | "record_declaration"
                | "enum_declaration"
        ) && node
            .child_by_field_name("name")
            .and_then(|n| n.utf8_text(source).ok())
            == Some(name)
    })
}

impl Project {
    pub(super) fn build(
        dir: &Path,
        files: &[PathBuf],
        contexts: &[FileContext],
        diff: &str,
    ) -> Self {
        let mut project = Self::default();
        for (fc, ctx) in contexts
            .iter()
            .enumerate()
            .filter(|(_, ctx)| ctx.lang_id == LangId::Java)
        {
            let mut candidates = HashSet::new();
            let mut seen = HashSet::new();
            for sym in &ctx.affected {
                if !seen.insert(&sym.name) {
                    candidates.remove(&sym.name);
                } else if matches!(sym.kind.as_str(), "class" | "trait" | "enum" | "interface")
                    && ctx.cross_file_symbol_keys.contains(&sym.name)
                {
                    candidates.insert(&sym.name);
                }
            }
            if candidates.is_empty() {
                continue;
            }
            let Ok(path) = camino::Utf8PathBuf::from_path_buf(dir.join(&ctx.new_path)) else {
                continue;
            };
            let Ok(source) = parser::read_file(&path) else {
                continue;
            };
            let Some(old) = super::diff::reconstruct_old_source(diff, &ctx.new_path, &source)
            else {
                continue;
            };
            let (Ok(tree), Ok(before)) = (
                parser::parse_source(&source, LangId::Java),
                parser::parse_source(&old.source, LangId::Java),
            ) else {
                continue;
            };
            let Some(pkg) = package(tree.root_node(), &source) else {
                continue;
            };
            if package(before.root_node(), &old.source).as_ref() != Some(&pkg) {
                continue;
            }
            for name in candidates {
                if declares(tree.root_node(), &source, name)
                    && declares(before.root_node(), &old.source, name)
                {
                    project
                        .sources
                        .entry(fc)
                        .or_default()
                        .insert(name.clone(), pkg.clone());
                    project
                        .packages
                        .entry(name.clone())
                        .or_default()
                        .insert(pkg.clone());
                }
            }
        }
        // 同一パッケージとオンデマンド import は型の実在も確かめる。ファイル名は候補の選別だけに使う。
        if !project.packages.is_empty() {
            for path in files {
                let Some(path) =
                    camino::Utf8Path::from_path(path).filter(|p| p.extension() == Some("java"))
                else {
                    continue;
                };
                let Some(name) = path.file_stem() else {
                    continue;
                };
                if let Some(packages) = project.packages.get_mut(name)
                    && let Ok(source) = parser::read_file(path)
                    && let Ok(tree) = parser::parse_source(&source, LangId::Java)
                    && let Some(pkg) = package(tree.root_node(), &source)
                    && declares(tree.root_node(), &source, name)
                {
                    packages.insert(pkg);
                }
            }
        }
        project
    }

    pub(super) fn resolve(&self, root: Node<'_>, source: &[u8]) -> Sites {
        let mut sites = Sites::default();
        if self.packages.is_empty() {
            return sites;
        }
        let Some(pkg) = package(root, source) else {
            return sites;
        };
        let mut imports = HashMap::new();
        let mut stars = HashSet::new();
        for import in root
            .named_children(&mut root.walk())
            .filter(|n| n.kind() == "import_declaration")
        {
            if import
                .children(&mut import.walk())
                .any(|n| n.kind() == "static")
            {
                return sites;
            }
            let Some(path) = import
                .named_children(&mut import.walk())
                .find(|n| matches!(n.kind(), "identifier" | "scoped_identifier"))
                .and_then(|n| path_text(n.utf8_text(source).ok()?))
            else {
                return sites;
            };
            if import
                .named_children(&mut import.walk())
                .any(|n| n.kind() == "asterisk")
            {
                stars.insert(path);
            } else if let Some((prefix, name)) = path.rsplit_once('.')
                && let Some(other) = imports.insert(name.to_owned(), prefix.to_owned())
                && other != prefix
            {
                return sites;
            }
        }
        let mut parents = Vec::<Node<'_>>::new();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
            parents.truncate(depth);
            let parent = parents.last().copied();
            parents.push(node);
            if !matches!(node.kind(), "type_identifier" | "identifier") {
                return ControlFlow::Continue(Walk::Descend);
            }
            let Ok(name) = node.utf8_text(source) else {
                return ControlFlow::Continue(Walk::Skip);
            };
            let Some(known) = self.packages.get(name) else {
                return ControlFlow::Continue(Walk::Skip);
            };
            let qualified = parent.filter(|p| {
                matches!(
                    p.kind(),
                    "scoped_identifier" | "scoped_type_identifier" | "field_access"
                ) && p.start_byte() < node.start_byte()
                    && p.end_byte() == node.end_byte()
            });
            let owner = if let Some(path) = qualified {
                path.utf8_text(source)
                    .ok()
                    .and_then(path_text)
                    .and_then(|p| Some(p.rsplit_once('.')?.0.to_owned()))
            } else if let Some(explicit) = imports.get(name) {
                Some(explicit.clone())
            } else if known.contains(&pkg) {
                Some(pkg.clone())
            } else if stars.len() == 1 {
                stars.iter().next().filter(|p| known.contains(*p)).cloned()
            } else {
                None
            };
            if let Some(owner) = owner {
                let pos = node.start_position();
                sites.0.insert((pos.row as u32, pos.column as u32), owner);
            }
            ControlFlow::Continue(Walk::Skip)
        });
        sites
    }

    pub(super) fn excludes(&self, sites: &Sites, fc: usize, name: &str, pos: (u32, u32)) -> bool {
        self.sources
            .get(&fc)
            .and_then(|names| names.get(name))
            .zip(sites.0.get(&pos))
            .is_some_and(|(target, owner)| target != owner)
    }
}

#[derive(Default)]
pub(super) struct Sites(HashMap<(u32, u32), String>);
