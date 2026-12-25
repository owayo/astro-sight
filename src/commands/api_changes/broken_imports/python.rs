//! Python: モジュールは点で区切った経路で指し、直下で束縛した名前は、import したものも別のモジュールから取り込める。

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::Path;

use tree_sitter::Node;

use super::super::moved_members::Side;
use super::super::removed_attribution::python_name_bound_only_by_import;
use super::{Import, Language, Published, Targets, Trees};
use crate::engine::impact::python_module_names::{Binder, bound_names};
use crate::engine::symbols::python_module_export_policy;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

pub(super) struct Python;

impl Language for Python {
    fn reads(lang: LangId) -> bool {
        lang == LangId::Python
    }

    fn published(path: &str, root: Node<'_>, source: &[u8]) -> Published {
        let bound = bound_names(root, source);
        // `__init__.py` の相対の import は、パッケージの公開名を作る。
        let is_package = path.ends_with("__init__.py");
        let names = bound.names.into_iter().map(|(name, binder)| {
            let kind = match binder {
                Binder::Function => "function",
                Binder::Class => "class",
                Binder::Variable => "variable",
                Binder::Relative if is_package => "export",
                Binder::Relative | Binder::From | Binder::Module => "import",
            };
            (name, kind)
        });
        Published {
            names: names.collect(),
            forwarded: bound.wildcards,
            policy: Some(python_module_export_policy(root, source)),
            is_open: bound.is_open || root.has_error(),
        }
    }

    fn imports(
        root: Node<'_>,
        source: &[u8],
        is_wanted: &dyn Fn(&str, Option<&str>) -> bool,
    ) -> Vec<Import> {
        let mut reader = Reader {
            source,
            found: Vec::new(),
            modules: HashMap::new(),
        };
        reader.read_imports(root);
        reader
            .found
            .retain(|one| is_wanted(&one.specifier, one.name.as_deref()));
        reader.read_attributes(root, is_wanted);
        reader.found
    }

    fn targets(&self, trees: &Trees<'_>, side: Side, importer: &str, module: &str) -> Targets {
        let name = module.trim_start_matches('.');
        let dots = module.len() - name.len();
        let inner = name.replace('.', "/");
        let folder = Path::new(importer).parent().unwrap_or(Path::new(""));
        let mut bases: Vec<&Path> = folder.ancestors().collect();
        if dots > 0 {
            // 点の数だけ、パッケージを上がる。
            bases = bases.into_iter().skip(dots - 1).take(1).collect();
            if bases.is_empty() {
                return Targets::Unknown;
            }
        } else {
            bases.push(Path::new("src"));
        }
        let mut files = Vec::new();
        let mut packages = Vec::new();
        let mut is_elsewhere = false;
        for base in bases {
            let base = crate::git_support::normalize_workspace_separators(&base.to_string_lossy());
            let path = match (base.is_empty(), inner.is_empty()) {
                (_, true) => base,
                (true, false) => inner.clone(),
                (false, false) => format!("{base}/{inner}"),
            };
            let package = match path.is_empty() {
                true => String::new(),
                false => format!("{path}/"),
            };
            let mut candidates = vec![format!("{package}__init__.py")];
            // `from . import rates` の `.` は、パッケージだけを指す。
            if !inner.is_empty() {
                candidates.extend(["py", "pyw"].map(|suffix| format!("{path}.{suffix}")));
                is_elsewhere |= has_binary(trees.dir, &path);
            }
            candidates.retain(|file| trees.has_file(side, file));
            // `__init__.py` の無いパッケージ。
            if candidates.is_empty() && !path.is_empty() && trees.has_directory(side, &path) {
                packages.push(package);
            }
            files.extend(candidates);
        }
        files.extend(packages);
        // ほかのフォルダが `sys.path` に入っているときは、経路の合うファイルが 1 つなら、それを読む。
        if files.is_empty() && dots == 0 && inner.contains('/') {
            let ends = ["py", "pyw"].map(|suffix| format!("{inner}.{suffix}"));
            let mut ends = ends.to_vec();
            ends.push(format!("{inner}/__init__.py"));
            files = trees.ending_with(side, &ends);
            if side == Side::Old && files.len() > 1 {
                return Targets::Unknown;
            }
        }
        if files.is_empty() && side == Side::New && is_elsewhere {
            return Targets::Unknown;
        }
        Targets::Files(files)
    }

    fn submodule(trees: &Trees<'_>, side: Side, path: &str, name: &str) -> Option<String> {
        let is_folder = path.ends_with('/');
        let package = path
            .strip_suffix("__init__.py")
            .or_else(|| is_folder.then_some(path))?;
        let inner = format!("{package}{name}");
        let files = [
            format!("{inner}.py"),
            format!("{inner}.pyw"),
            format!("{inner}/__init__.py"),
        ];
        let file = files.into_iter().find(|file| trees.has_file(side, file));
        file.or_else(|| {
            let is_package = trees.has_directory(side, &inner) || has_binary(trees.dir, &inner);
            is_package.then(|| format!("{inner}/"))
        })
    }

    /// `_` で始まる名前とモジュールの変数は、公開 API に数えない。
    fn is_left_to_impact(name: &str, kind: &str) -> bool {
        name.starts_with('_') || kind == "variable"
    }

    fn words(path: &str) -> Vec<String> {
        module_words(path).pop().into_iter().collect()
    }

    fn may_name(specifier: &str, words: &[String]) -> bool {
        // `from . import rates` は、パッケージ自身を指す。
        specifier.ends_with('.')
            || specifier
                .split('.')
                .any(|part| words.iter().any(|word| word == part))
    }

    fn resembles(&self, _: &str, _: &str) -> bool {
        false
    }

    fn module_name(path: &str) -> String {
        module_words(path).join(".")
    }
}

/// `path` のモジュールを、Python のソースでないファイル (拡張モジュールとスタブ) が持つか。
fn has_binary(dir: &Path, path: &str) -> bool {
    let (folder, stem) = path.rsplit_once('/').unwrap_or(("", path));
    let entries = std::fs::read_dir(dir.join(folder));
    entries.into_iter().flatten().flatten().any(|entry| {
        let name = entry.file_name();
        let rest = name.to_str().and_then(|name| name.strip_prefix(stem));
        rest.is_some_and(|rest| {
            rest.starts_with('.')
                && [".so", ".pyd", ".pyi"]
                    .iter()
                    .any(|end| rest.ends_with(end))
        })
    })
}

/// モジュールの経路の、点で区切った部分。
fn module_words(path: &str) -> Vec<String> {
    let path = path.trim_end_matches(".pyw").trim_end_matches(".py");
    let path = path.strip_suffix("/__init__").unwrap_or(path);
    let path = path.strip_prefix("src/").unwrap_or(path);
    path.split('/').map(str::to_owned).collect()
}

struct Reader<'s> {
    source: &'s [u8],
    found: Vec<Import>,
    /// import で束縛した名前から、それの指しうるモジュールの経路へ。
    modules: HashMap<String, String>,
}

impl Reader<'_> {
    fn text(&self, node: Node<'_>) -> String {
        node.utf8_text(self.source).unwrap_or_default().to_owned()
    }

    fn add(&mut self, specifier: String, name: Option<String>, at: Node<'_>) {
        self.found.push(Import {
            specifier,
            name,
            line: at.start_position().row,
        });
    }

    fn read_imports(&mut self, root: Node<'_>) {
        let mut ancestors: Vec<Node<'_>> = Vec::new();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
            ancestors.truncate(depth);
            let is_import = matches!(node.kind(), "import_statement" | "import_from_statement");
            if is_import {
                let is_optional = self.is_optional(&ancestors);
                self.read_import(node, is_optional);
            }
            ancestors.push(node);
            ControlFlow::Continue(match is_import {
                true => Walk::Skip,
                false => Walk::Descend,
            })
        });
    }

    fn read_import(&mut self, statement: Node<'_>, is_optional: bool) {
        let module = statement.child_by_field_name("module_name");
        let module = module.map(|module| self.text(module).replace(char::is_whitespace, ""));
        let mut names = 0;
        let mut cursor = statement.walk();
        for item in statement.children_by_field_name("name", &mut cursor) {
            names += 1;
            let alias = item
                .child_by_field_name("alias")
                .map(|name| self.text(name));
            let name = self.text(item.child_by_field_name("name").unwrap_or(item));
            let (local, target) = match &module {
                Some(module) => (alias.unwrap_or_else(|| name.clone()), join(module, &name)),
                None => match alias {
                    Some(alias) => (alias, name.clone()),
                    None => {
                        let first = name.split('.').next().unwrap_or(&name).to_owned();
                        (first.clone(), first)
                    }
                },
            };
            if !is_optional {
                self.modules.insert(local, target);
                match &module {
                    Some(module) => self.add(module.clone(), Some(name), item),
                    None => self.add(name, None, item),
                }
            }
        }
        // `from rates import *`。
        if let Some(module) = module.filter(|_| names == 0 && !is_optional) {
            self.add(module, None, statement);
        }
    }

    /// 取り込めないことに備えた `try` か、型の検査だけの `if` の中か。
    fn is_optional(&self, ancestors: &[Node<'_>]) -> bool {
        const ERRORS: [&str; 4] = [
            "ImportError",
            "ModuleNotFoundError",
            "Exception",
            "BaseException",
        ];
        ancestors.iter().any(|node| match node.kind() {
            "if_statement" => node
                .child_by_field_name("condition")
                .is_some_and(|condition| self.text(condition).contains("TYPE_CHECKING")),
            "try_statement" => {
                let mut cursor = node.walk();
                node.named_children(&mut cursor)
                    .filter(|clause| clause.kind().starts_with("except"))
                    .any(|clause| {
                        let mut cursor = clause.walk();
                        let caught = clause
                            .named_children(&mut cursor)
                            .find(|child| !child.is_extra() && child.kind() != "block");
                        caught.is_none_or(|caught| {
                            let caught = self.text(caught);
                            ERRORS.iter().any(|error| caught.contains(error))
                        })
                    })
            }
            _ => false,
        })
    }

    /// import したモジュールの属性。`shop.rates.to_int` は、`shop` の `rates` と `shop.rates` の `to_int`。
    fn read_attributes(&mut self, root: Node<'_>, is_wanted: &dyn Fn(&str, Option<&str>) -> bool) {
        if self.modules.is_empty() {
            return;
        }
        // 別のものも指す名前は数えない。
        let mut is_only: HashMap<String, bool> = HashMap::new();
        let mut ancestors: Vec<Node<'_>> = Vec::new();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
            ancestors.truncate(depth);
            if node.kind() == "identifier"
                && let Some((local, module)) = self.modules.get_key_value(&self.text(node))
            {
                let (local, mut module) = (local.clone(), module.clone());
                let mut object = node;
                for &outer in ancestors.iter().rev() {
                    let field = |name| outer.child_by_field_name(name);
                    if outer.kind() != "attribute" || field("object") != Some(object) {
                        break;
                    }
                    let Some(name) = field("attribute") else {
                        break;
                    };
                    let text = self.text(name);
                    if is_wanted(&module, Some(&text))
                        && *is_only.entry(local.clone()).or_insert_with(|| {
                            python_name_bound_only_by_import(root, self.source, &local)
                        })
                    {
                        self.add(module.clone(), Some(text.clone()), name);
                    }
                    module = join(&module, &text);
                    object = outer;
                }
            }
            ancestors.push(node);
            ControlFlow::Continue(Walk::Descend)
        });
    }
}

fn join(module: &str, name: &str) -> String {
    match module.ends_with('.') {
        true => format!("{module}{name}"),
        false => format!("{module}.{name}"),
    }
}
