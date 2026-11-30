//! 別のバイナリの依存から、変更元の package に到達できないことを確かめる。

use super::*;

impl RustPathOwnerProjectProof {
    pub(in crate::engine::impact) fn independent_binary(
        &self,
        source: &Path,
        reader: &Path,
    ) -> Option<()> {
        if !self.callable_cargo_known
            || self.multiple_changed_files
            || !self.private_scope_wiring_unchanged
        {
            return None;
        }
        let owner = self.ordinary_private_module(source)?;
        let binary = self.ordinary_private_module(reader)?;
        let from = binary.src.parent()?;
        let to = owner.src.parent()?;
        let reader_manifest = self.alias_cache.manifest(&self.root, from)?;
        if from == to
            || binary.library_only
            || !self.unrelocated(source)
            || !self.unrelocated(reader)
            || self.binary_source_inputs_known.get() != Some(&true)
            || !self.in_root_workspace(from)?
            || !self.in_root_workspace(to)?
            || !*self
                .dependency_sources_fixed
                .get_or_init(|| self.scan_dependency_sources())
        {
            return None;
        }
        // バイナリのマクロは依存先へ export されない。lib を併設する場合は、lib が
        // マクロで `mod main;` を生成して同じファイルを読む可能性も確かめる。
        let lib = binary.src.join("lib.rs");
        if checked_is_file(&self.root, &lib)? {
            if reader != binary.src.join("main.rs") {
                return None;
            }
            let data = read_input_file(&self.root.join(lib))?;
            let tree = parser::parse_source(&data, LangId::Rust).ok()?;
            let root = tree.root_node();
            if root.has_error()
                || root
                    .named_children(&mut root.walk())
                    .any(|item| match item.kind() {
                        "macro_invocation" | "expression_statement" | "shebang" => true,
                        "attribute_item" | "inner_attribute_item" => {
                            super::super::rust_std_origin::safe_attribute(item, &data)
                                .is_none_or(|names| !names.is_empty())
                        }
                        _ => false,
                    })
            {
                return None;
            }
        } else if reader_manifest.get("lib").is_some() {
            return None;
        }
        let workspace = self.alias_cache.manifest(&self.root, Path::new(""))?;
        let manifest = self.alias_cache.manifest(&self.root, to)?;
        let lib_name = manifest
            .get("lib")
            .and_then(|lib| lib.get("name"))
            .unwrap_or(manifest.get("package")?.get("name")?)
            .as_str()?;
        if matches!(lib_name, "std" | "core" | "alloc") {
            return None;
        }
        let mut upstream = HashSet::new();
        for (name, spec) in manifest.get("dependencies")?.as_table()? {
            let (base, resolved) = dependency_spec(&workspace, to, name, spec)?;
            if [spec, resolved].iter().any(|s| {
                s.get("optional")
                    .is_some_and(|v| v.as_bool() != Some(false))
            }) {
                continue;
            }
            if let Some(path) = resolved.get("path") {
                let package = lexical_join(base, Path::new(path.as_str()?))?;
                upstream.insert(self.package_identity(&package)?);
            }
        }
        // 通常依存は循環できないので、変更元の必須依存とその通常依存から変更元へは戻れない。
        // 開発依存なら逆向きの辺も許されるため、バイナリ自身の開発依存は常に個別に確かめる。
        let reader_upstream = upstream.contains(&self.package_identity(from)?);
        let kinds = if reader_upstream {
            &["dev-dependencies", "dev_dependencies"][..]
        } else {
            &DEPENDENCY_TABLES
        };
        for table in named_dependency_tables(&reader_manifest, kinds)? {
            for (name, spec) in table.as_table()? {
                let (base, spec) = dependency_spec(&workspace, from, name, spec)?;
                if let Some(path) = spec.get("path") {
                    let package = lexical_join(base, Path::new(path.as_str()?))?;
                    if !upstream.contains(&self.package_identity(&package)?) {
                        return None;
                    }
                } else if spec.get("git").is_some() {
                    return None;
                }
            }
        }
        Some(())
    }
}
