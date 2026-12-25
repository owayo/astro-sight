//! JavaScript・TypeScript: モジュールは相対のパスか tsconfig の `paths` で指し、`export` した名前だけを取り込める。

use std::cell::OnceCell;
use std::collections::HashSet;

use tree_sitter::Node;

use super::super::moved_members::Side;
use super::super::removed_attribution::{
    is_js_ts_family, relative_directory_has_manifest, relative_import_candidates,
};
use super::super::ts_alias_resolution::TsAliasResolver;
use super::{Import, Language, Published, Targets, Trees};
use crate::engine::impact::js_module_uses::module_uses;
use crate::engine::js_string::{decoded, quoted_contents};
use crate::engine::symbols::js_module_exports::ModuleExports;
use crate::language::LangId;

pub(super) struct Js<'a> {
    dir: &'a str,
    resolver: OnceCell<TsAliasResolver>,
}

impl<'a> Js<'a> {
    pub(super) fn new(dir: &'a str) -> Self {
        Self {
            dir,
            resolver: OnceCell::new(),
        }
    }

    fn resolver(&self) -> &TsAliasResolver {
        self.resolver
            .get_or_init(|| TsAliasResolver::load_as_written(self.dir))
    }

    /// 探す場所にファイルが無くても、ほかの仕組みで取り込めるかもしれないか。
    fn may_be_elsewhere(
        &self,
        importer: &str,
        specifier: &str,
        candidates: &HashSet<String>,
    ) -> bool {
        let is_elsewhere = match specifier.starts_with('.') {
            true => {
                !self.resolver().relative_resolution_unchanged()
                    || relative_directory_has_manifest(self.dir, importer, specifier)
            }
            false => {
                let resolver = self.resolver();
                resolver.is_dependency(importer, specifier)
                    || resolver.is_workspace_package(specifier)
            }
        };
        is_elsewhere || candidates.iter().any(|path| self.has_variant(path))
    }

    /// `Button.ts` の隣に、`Button.ios.ts` や `Button.vue` があるか。
    fn has_variant(&self, path: &str) -> bool {
        const PLATFORMS: [&str; 6] = ["ios", "android", "native", "web", "windows", "macos"];
        const OTHERS: [&str; 7] = ["vue", "svelte", "astro", "json", "node", "wasm", "mdx"];
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        let Some(stem) = name.strip_suffix(".ts") else {
            return false;
        };
        let entries = std::fs::read_dir(std::path::Path::new(self.dir).join(folder));
        entries.into_iter().flatten().flatten().any(|entry| {
            let name = entry.file_name();
            let rest = name.to_str().and_then(|name| name.strip_prefix(stem));
            let Some(rest) = rest.and_then(|rest| rest.strip_prefix('.')) else {
                return false;
            };
            match rest.split_once('.') {
                Some((platform, extension)) => {
                    PLATFORMS.contains(&platform) && ["ts", "tsx", "js", "jsx"].contains(&extension)
                }
                None => OTHERS.contains(&rest),
            }
        })
    }
}

impl Language for Js<'_> {
    fn reads(lang: LangId) -> bool {
        is_js_ts_family(lang)
    }

    fn published(path: &str, root: Node<'_>, source: &[u8]) -> Published {
        // 宣言ファイルは、`export` を書かない宣言も公開する。
        let is_declaration = [".d.ts", ".d.mts", ".d.cts"]
            .iter()
            .any(|suffix| path.ends_with(suffix));
        let mut found = Published {
            is_open: is_declaration || root.has_error(),
            ..Published::default()
        };
        let mut cursor = root.walk();
        for statement in root.named_children(&mut cursor) {
            if statement.kind() == "export_statement" {
                read_export(statement, source, &mut found);
            }
        }
        if memchr::memmem::find(source, b"exports").is_some() {
            let common_js = ModuleExports::collect(root, source);
            found.is_open |= common_js.is_open
                || common_js.whole.is_some()
                || !common_js.names.is_empty()
                || !common_js.spreads.is_empty();
        }
        found
    }

    fn imports(
        root: Node<'_>,
        source: &[u8],
        is_wanted: &dyn Fn(&str, Option<&str>) -> bool,
    ) -> Vec<Import> {
        module_uses(root, source)
            .into_iter()
            .filter(|one| !one.is_optional && !one.is_of_default)
            .filter(|one| is_wanted(&one.specifier, one.name.as_deref()))
            .map(|one| Import {
                line: one.at.start_position().row,
                specifier: one.specifier,
                name: one.name,
            })
            .collect()
    }

    fn targets(&self, trees: &Trees<'_>, side: Side, importer: &str, specifier: &str) -> Targets {
        let candidates = match specifier.starts_with('.') {
            true => relative(importer, specifier),
            false => {
                let found = self.resolver().declared_candidates(specifier);
                (!found.is_empty()).then_some(found)
            }
        };
        let Some(candidates) = candidates else {
            return match self.resolver().is_dependency(importer, specifier) {
                true => Targets::Files(Vec::new()),
                false => Targets::Unknown,
            };
        };
        let is_present = |path: &&String| trees.has_file(side, path);
        let mut files: Vec<String> = candidates.iter().filter(is_present).cloned().collect();
        if files.is_empty()
            && side == Side::New
            && self.may_be_elsewhere(importer, specifier, &candidates)
        {
            return Targets::Unknown;
        }
        files.sort_unstable();
        Targets::Files(files)
    }

    fn submodule(_: &Trees<'_>, _: Side, _: &str, _: &str) -> Option<String> {
        None
    }

    fn is_left_to_impact(_: &str, _: &str) -> bool {
        false
    }

    fn words(path: &str) -> Vec<String> {
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        let stem = name.split('.').next().unwrap_or(name);
        let mut words = vec![stem.to_owned()];
        if stem == "index" {
            words.extend(folder.rsplit('/').next().map(str::to_owned));
            // `import x from ".."` のように、点だけの経路でも指せる。
            for quote in ['\'', '"'] {
                words.extend([".", "./"].map(|end| format!("{end}{quote}")));
            }
        }
        words
    }

    fn may_name(specifier: &str, words: &[String]) -> bool {
        specifier.chars().all(|c| matches!(c, '.' | '/'))
            || words.iter().any(|word| specifier.contains(word.as_str()))
    }

    fn resembles(&self, specifier: &str, path: &str) -> bool {
        let words = Self::words(path);
        let name = specifier.rsplit('/').next().unwrap_or(specifier);
        let stem = name.split('.').next().unwrap_or(name);
        words.iter().any(|word| word == stem)
            || words.iter().any(|word| word == "index")
                && self.resolver().is_workspace_package(specifier)
    }

    fn module_name(path: &str) -> String {
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
        let stem = name.split('.').next().unwrap_or(name);
        let folder = folder.rsplit('/').next().unwrap_or(folder);
        match stem {
            "index" if !folder.is_empty() => folder.to_owned(),
            _ => stem.to_owned(),
        }
    }
}

/// 相対の `specifier` が指しうるファイル。
fn relative(importer: &str, specifier: &str) -> Option<HashSet<String>> {
    let is_folder = specifier.ends_with('.');
    let specifier = match is_folder {
        true => format!("{specifier}/"),
        false => specifier.to_owned(),
    };
    relative_import_candidates(importer, &specifier).or_else(|| {
        // いちばん上のフォルダの `index.ts`。
        let depth = importer.matches('/').count();
        let parts = specifier.split('/').filter(|part| !part.is_empty());
        let (ups, rest): (Vec<_>, Vec<_>) = parts
            .filter(|part| *part != ".")
            .partition(|part| *part == "..");
        (rest.is_empty() && ups.len() == depth).then(|| {
            ["ts", "tsx", "d.ts", "js", "jsx", "mjs", "cjs"]
                .map(|extension| format!("index.{extension}"))
                .into()
        })
    })
}

/// 公開の文 1 つの名前を `found` に足す。
fn read_export(statement: Node<'_>, source: &[u8], found: &mut Published) {
    let mut cursor = statement.walk();
    let parts: Vec<Node<'_>> = statement.children(&mut cursor).collect();
    let has = |kind: &str| parts.iter().any(|part| part.kind() == kind);
    let part = |kind: &str| parts.iter().find(|part| part.kind() == kind).copied();
    let module = statement.child_by_field_name("source");
    if let Some(clause) = part("export_clause") {
        let mut cursor = clause.walk();
        for specifier in clause.named_children(&mut cursor) {
            let field = |name| specifier.child_by_field_name(name);
            if let Some(name) = field("alias").or_else(|| field("name")) {
                found.add(text_of(name, source), "export");
            }
        }
    } else if let Some(namespace) = part("namespace_export") {
        let name = namespace.named_child(0);
        found.add(name.and_then(|name| text_of(name, source)), "export");
    } else if let Some(module) = module {
        // `export * from "./rates"`。
        let specifier = text_of(module, source);
        found.is_open |= specifier.is_none();
        found.forwarded.extend(specifier);
    } else if has("default") {
        found.add(Some("default".to_owned()), "export");
    } else if let Some(declaration) = statement.child_by_field_name("declaration") {
        read_declaration(declaration, source, found);
    } else if !has("namespace") {
        // `export = rates` など。
        found.is_open = true;
    }
}

fn read_declaration(declaration: Node<'_>, source: &[u8], found: &mut Published) {
    let declaration = match declaration.kind() {
        "ambient_declaration" => declaration.named_child(0).unwrap_or(declaration),
        _ => declaration,
    };
    let kind = match declaration.kind() {
        "lexical_declaration" | "variable_declaration" => {
            let mut cursor = declaration.walk();
            for variable in declaration.named_children(&mut cursor) {
                let Some(target) = variable.child_by_field_name("name") else {
                    continue;
                };
                let _ = crate::engine::js_binding_pattern::visit_pattern_bindings(
                    target,
                    &mut |name: Node<'_>| {
                        found.add(text_of(name, source), "variable");
                        std::ops::ControlFlow::Continue(())
                    },
                );
            }
            return;
        }
        "import_alias" => {
            let name = declaration.named_child(0);
            found.add(name.and_then(|name| text_of(name, source)), "variable");
            return;
        }
        "function_declaration" | "generator_function_declaration" | "function_signature" => {
            "function"
        }
        "class_declaration" | "abstract_class_declaration" => "class",
        "interface_declaration" => "interface",
        "type_alias_declaration" => "type",
        "enum_declaration" => "enum",
        "internal_module" | "module" => "module",
        _ => "variable",
    };
    let name = declaration.child_by_field_name("name");
    // `export namespace a.b { … }` は、先頭の名前を公開する。
    let name = name.map(|name| match name.kind() {
        "nested_identifier" => name.named_child(0).unwrap_or(name),
        _ => name,
    });
    found.add(name.and_then(|name| text_of(name, source)), kind);
}

fn text_of(name: Node<'_>, source: &[u8]) -> Option<String> {
    let text = name.utf8_text(source).ok()?;
    let text = match name.kind() {
        "string" => quoted_contents(text)?,
        _ => text,
    };
    decoded(text).map(|text| text.into_owned())
}
