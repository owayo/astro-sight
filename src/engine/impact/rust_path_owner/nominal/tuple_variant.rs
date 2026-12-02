//! 別の package の通常依存で宣言された列挙子の呼び出しを確認する。

use super::*;

const PLATFORMS: [&str; 2] = ["#[cfg(windows)]", "#[cfg(unix)]"];

fn package<'a>(file: &'a Path, project: &RustPathOwnerProjectProof) -> Option<&'a Path> {
    file.ancestors()
        .skip(1)
        .find(|parent| project.root.join(parent).join("Cargo.toml").is_file())
}

fn import_path(scopes: &[Scope], mut scope: usize, parts: &[String]) -> Option<Vec<String>> {
    let (name, rest) = parts.split_first()?;
    loop {
        let current = &scopes[scope];
        if current.opaque {
            return None;
        }
        if let Some(binding) = current.bindings.get(name) {
            let Binding::External(origin, target) = binding else {
                return None;
            };
            let base = target.first()?;
            // 必須依存と glob が導入する同名は use の解決で曖昧となる。明示の
            // 同名宣言・import は依存の名前を隠せるので、use を書いたスコープで確かめる。
            if *origin == UsePathOrigin::Bare {
                let mut cursor = Some(scope);
                while let Some(id) = cursor {
                    if scopes[id].opaque || scopes[id].bindings.contains_key(base) {
                        return None;
                    }
                    cursor = scopes[id].parent;
                }
            }
            let mut path = target.clone();
            path.extend_from_slice(rest);
            return Some(path);
        }
        if current.glob {
            return None;
        }
        scope = current.parent?;
    }
}

fn library(project: &RustPathOwnerProjectProof, reader: &Path, external: &str) -> Option<PathBuf> {
    let manifest = project.alias_cache.manifest(&project.root, reader)?;
    let workspace = project.alias_cache.manifest(&project.root, Path::new(""))?;
    if !project.edition_2018_or_later(reader)?
        || !project.in_root_workspace(reader)?
        || !project
            .cargo_configs
            .keeps_dependency_sources(&project.root.join(reader))
        || [&manifest, &workspace]
            .iter()
            .any(|m| m.get("patch").is_some() || m.get("replace").is_some())
    {
        return None;
    }
    let mut matches = dependency_tables(&manifest)?
        .into_iter()
        .filter_map(|table| table.as_table())
        .flat_map(|table| table.keys())
        .filter(|name| name.replace('-', "_") == external);
    matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    super::super::super::rust_owner_alias::direct_library(
        reader,
        &manifest,
        &workspace,
        external,
        project,
        |spec| {
            spec.get("optional")
                .is_none_or(|value| value.as_bool() == Some(false))
                && spec.get("base").is_none()
        },
    )
}

fn guards(root: Node<'_>, source: &[u8]) -> Vec<(std::ops::Range<usize>, &'static str)> {
    let mut ranges = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
        if matches!(node.kind(), "source_file" | "declaration_list" | "block") {
            let mut pending = None;
            for item in node.named_children(&mut node.walk()) {
                match item.kind() {
                    "line_comment" | "block_comment" => {}
                    "attribute_item" => {
                        if let Some(&cfg) = PLATFORMS
                            .iter()
                            .find(|&&cfg| item.utf8_text(source).ok() == Some(cfg))
                        {
                            pending = Some(cfg);
                        }
                    }
                    _ => {
                        if let Some(cfg) = pending.take() {
                            ranges.push((item.byte_range(), cfg));
                        }
                    }
                }
            }
        }
        ControlFlow::Continue(Walk::Descend)
    });
    ranges
}

pub(super) fn collect(
    index: &RustPathOwnerIndex,
    root: Node<'_>,
    source: &[u8],
    file: &Path,
    project: &RustPathOwnerProjectProof,
    ctx: &super::super::super::FileContext,
    sites: &mut NominalSites,
) {
    let wanted: HashSet<_> = ctx
        .affected
        .iter()
        .filter(|s| s.kind == "struct" && ctx.rust_private_root_names.contains(&s.name))
        .map(|s| s.name.as_str())
        .collect();
    if wanted.is_empty() || project.multiple_changed_files || !project.callable_layout_stable() {
        return;
    }
    let Some((reader, changed)) =
        package(file, project).zip(package(Path::new(&ctx.new_path), project))
    else {
        return;
    };
    if reader == changed
        || !project.root.join(changed).join("src/main.rs").is_file()
        || checked_is_file(&project.root, &changed.join("src/lib.rs")) != Some(false)
        || !project
            .alias_cache
            .manifest(&project.root, changed)
            .is_some_and(|m| m.get("lib").is_none())
    {
        return;
    }
    let Some(manifest) = project.alias_cache.manifest(&project.root, reader) else {
        return;
    };
    let targets = crate::engine::rust_targets::RustTargets::from_manifest(&manifest, reader);
    let target = targets.is_some_and(|targets| {
        targets.roots_complete && targets.explicit_roots().any(|path| path == file)
    });
    let src = reader.join("src");
    let module = project.ordinary_private_module(file);
    if !target && module.is_none() {
        return;
    }
    let mut inherited = None;
    if let Some(module) = &module
        && !module.path.is_empty()
        && enum_owner::ordinary_module_file(&project.root, &src, &module.path).as_deref()
            != Some(file)
    {
        inherited = PLATFORMS.into_iter().find(|cfg| {
            enum_owner::module_file(&project.root, &src, &module.path, Some(cfg)).as_deref()
                == Some(file)
        });
        if inherited.is_none() {
            return;
        }
    }
    let local_guards = guards(root, source);
    let LexicalSites { scopes, candidates } = LexicalSites::collect(
        root,
        source,
        module.as_ref().map_or(&[][..], |m| &m.path),
        &wanted,
        true,
    );
    let mut providers = HashMap::new();
    for (name, callee, scope) in candidates {
        if callee.kind() != "scoped_identifier"
            || callee.child_by_field_name("name") != Some(name)
            || !callee.parent().is_some_and(|p| {
                p.kind() == "call_expression" && p.child_by_field_name("function") == Some(callee)
            })
        {
            continue;
        }
        let Some(path) =
            path_segments(callee, source).and_then(|p| import_path(&scopes, scope, &p))
        else {
            continue;
        };
        let [external, modules @ .., ty, variant] = path.as_slice() else {
            continue;
        };
        let cfg = inherited.or_else(|| {
            local_guards
                .iter()
                .find(|(range, _)| range.contains(&name.start_byte()))
                .map(|(_, cfg)| *cfg)
        });
        let Some(provider) = providers
            .entry((external.clone(), modules.to_vec(), cfg))
            .or_insert_with(|| {
                let lib = library(project, reader, external)?;
                let src = lib.parent()?;
                if src.parent()? == changed || project.root.join(src).join("main.rs").exists() {
                    return None;
                }
                enum_owner::module_file(&project.root, src, modules, cfg)
            })
        else {
            continue;
        };
        if !project.reexport_old_sources.contains_key(provider)
            && (project.unrelocated(file)
                || target
                    && project
                        .independent_target_roots
                        .get()
                        .is_some_and(|roots| roots.contains(file)))
            && index.has_enum_variant(provider, ty, variant, project, true)
        {
            sites.0.insert(name.id(), provider.clone());
        }
    }
}
