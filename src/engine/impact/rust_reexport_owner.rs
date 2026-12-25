//! Conservative Rust owner resolution through stable import and re-export chains.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tree_sitter::Node;

use crate::engine::bounded_read::{read_input_file, read_input_text_file};
use crate::engine::parser;
use crate::engine::rust_use_tree::{RustPubUseEdge, UsePathOrigin, expand_rust_use_tree_edges_ast};
use crate::language::LangId;

use super::rust_path_owner::{
    ImportRebinds, QualifiedCallOwner, RustPathOwnerProjectProof, has_attribute_prefix,
    has_uncertain_ancestor, is_allowed_expression_macro, path_segments, private_module_file,
    scope_can_rebind_name, source_module_path,
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum Namespace {
    Type,
    Function,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Visibility {
    Crate,
    Parent,
    Private,
}

impl Visibility {
    fn allows(self, owner: &[String], caller: &[String]) -> bool {
        match self {
            Self::Crate => true,
            Self::Parent => owner
                .split_last()
                .is_some_and(|(_, parent)| caller.starts_with(parent)),
            Self::Private => caller.starts_with(owner),
        }
    }
}

#[derive(Eq, PartialEq)]
struct NamedImport {
    name: String,
    target_module: Vec<String>,
    target_name: String,
    visibility: Visibility,
    origin: UsePathOrigin,
}

#[derive(Eq, PartialEq)]
struct GlobImport {
    target_module: Vec<String>,
    visibility: Visibility,
}

#[derive(Eq, PartialEq)]
pub(super) struct ModuleBindings {
    types: HashMap<String, Visibility>,
    functions: HashMap<String, Visibility>,
    unknown_types: HashSet<String>,
    unknown_functions: HashSet<String>,
    named: Vec<NamedImport>,
    globs: Vec<GlobImport>,
    modules: Vec<(String, Visibility)>,
    opaque: bool,
}

/// 参照位置で再束縛がない型名を、安定した named import と宣言まで解決する。
pub(super) fn associated_type_binding(
    name: &str,
    dir: &Path,
    ref_path: &str,
    project: &RustPathOwnerProjectProof,
) -> bool {
    let prove = || {
        if !project.allows_reexport_paths() {
            return None;
        }
        let ref_file = Path::new(ref_path);
        let (_, src, module) = cached_source_module_path(dir, ref_file, project)?;
        if cached_module_file(dir, &src, &module, project)? != ref_file {
            return None;
        }
        resolve_name(
            dir,
            &src,
            &module,
            name,
            Namespace::Type,
            &module,
            project,
            &mut HashSet::new(),
            0,
        )
    };
    prove().is_some()
}

/// crate root の通常の named import を、実際の path 依存の型宣言まで解決する。
pub(super) fn external_associated_type_binding(
    name: &str,
    dir: &Path,
    ref_path: &str,
    project: &RustPathOwnerProjectProof,
    cargo: &super::rust_cargo_reachability::RustCargoReachability,
) -> bool {
    let prove = || {
        if !project.allows_external_alias_paths() {
            return None;
        }
        // Cargo の index が、crate root と全ソースの取り込み・マクロの束縛を確認する。
        cargo.root_package(ref_path)?;
        let bindings = load_bindings(dir, Path::new(ref_path), &[], project)?;
        if bindings.opaque
            || !bindings.globs.is_empty()
            || bindings.types.contains_key(name)
            || bindings.unknown_types.contains(name)
            || bindings.modules.iter().any(|(module, _)| module == name)
        {
            return None;
        }
        let imports: Vec<_> = bindings
            .named
            .iter()
            .filter(|edge| edge.name == name)
            .collect();
        let [edge] = imports.as_slice() else {
            return None;
        };
        let (crate_name, module) = edge.target_module.split_first()?;
        if edge.origin != UsePathOrigin::Bare
            || bindings.types.contains_key(crate_name)
            || bindings.unknown_types.contains(crate_name)
            || bindings
                .modules
                .iter()
                .any(|(module, _)| module == crate_name)
            || bindings.named.iter().any(|edge| &edge.name == crate_name)
        {
            return None;
        }
        let (caller, dependency) = cargo.direct_dependency_roots(ref_path, crate_name)?;
        for package in [caller, dependency] {
            if !project
                .cargo_configs
                .keeps_dependency_sources(&dir.join(package))
                || !project
                    .cargo_configs
                    .keeps_dependency_sources(&project.canonical_root.as_ref()?.join(package))
            {
                return None;
            }
        }
        resolve_name(
            dir,
            &dependency.join("src"),
            module,
            &edge.target_name,
            Namespace::Type,
            &[],
            project,
            &mut HashSet::new(),
            0,
        )
    };
    prove().is_some()
}

/// 修飾呼び出しの名前が、有効な registry 依存から持ち込まれた束縛か確かめる。
pub(super) fn registry_qualifier_binding(
    name: &str,
    dir: &Path,
    ref_path: &str,
    project: &RustPathOwnerProjectProof,
) -> bool {
    let name = name.strip_prefix("r#").unwrap_or(name);
    let prove = || {
        if !project.allows_external_alias_paths()
            || project
                .reexport_old_sources
                .contains_key(Path::new(ref_path))
        {
            return None;
        }
        let file = Path::new(ref_path);
        let (_, src, module) = cached_source_module_path(dir, file, project)?;
        if cached_module_file(dir, &src, &module, project)? != file {
            return None;
        }
        stable_module_chain(dir, &src, &module, project)?;
        let bindings = load_bindings(dir, file, &module, project)?;
        let shadows = |name: &str| {
            bindings
                .types
                .keys()
                .chain(bindings.unknown_types.iter())
                .chain(bindings.modules.iter().map(|(name, _)| name))
                .any(|other| may_bind_rust_name(other, name))
        };
        if bindings.opaque
            || !bindings.globs.is_empty()
            || shadows(name)
            || bindings.named.iter().any(|edge| !edge.name.is_ascii())
        {
            return None;
        }
        let mut imports = bindings
            .named
            .iter()
            .filter(|edge| may_bind_rust_name(&edge.name, name));
        let edge = imports.next()?;
        let [dependency] = edge.target_module.strip_prefix(module.as_slice())? else {
            return None;
        };
        if edge.origin != UsePathOrigin::Bare
            || imports.next().is_some()
            || matches!(dependency.as_str(), "std" | "core" | "alloc")
            || shadows(dependency)
            || bindings
                .named
                .iter()
                .any(|edge| may_bind_rust_name(&edge.name, dependency))
        {
            return None;
        }
        let manifest = external_crate_manifest(dependency, dir, ref_path, project)?;
        let spec = manifest.get("dependencies")?.get(dependency)?;
        (spec
            .get("optional")
            .is_none_or(|value| value.as_bool() == Some(false))
            && manifest.get("target").is_none()
            && ["build-dependencies", "dev-dependencies"]
                .iter()
                .all(|table| {
                    manifest
                        .get(table)
                        .and_then(|deps| deps.get(dependency))
                        .is_none()
                }))
        .then_some(())
    };
    prove().is_some()
}

fn may_bind_rust_name(candidate: &str, name: &str) -> bool {
    !candidate.is_ascii() || candidate.strip_prefix("r#").unwrap_or(candidate) == name
}

/// 参照を囲むスコープが、取り込んだ名前を束縛し直し得るかの、スコープごとの結果。
///
/// 参照ごとにスコープの中を辿ると、1 つの関数に呼び出しが並ぶファイルで参照の数の 2 乗の時間が
/// かかる (Issue #838)。Node::id は生きている木の中でだけ区別できるので、参照ファイル 1 つの構文木
/// (とそのマクロの写し) を調べる間だけ使う。
#[derive(Default)]
pub(super) struct ScopeRebinds {
    attributed: RefCell<HashMap<usize, bool>>,
    types: RefCell<HashMap<(usize, String), bool>>,
    values: RefCell<HashMap<usize, ImportRebinds>>,
}

impl ScopeRebinds {
    fn can_rebind(&self, scope: Node<'_>, source: &[u8], namespace: Namespace, name: &str) -> bool {
        let attributed = *self
            .attributed
            .borrow_mut()
            .entry(scope.id())
            .or_insert_with(|| has_attribute_prefix(scope));
        attributed
            || match namespace {
                Namespace::Type => *self
                    .types
                    .borrow_mut()
                    .entry((scope.id(), name.to_owned()))
                    .or_insert_with(|| scope_can_rebind_name(scope, source, name)),
                Namespace::Function => self
                    .values
                    .borrow_mut()
                    .entry(scope.id())
                    .or_insert_with(|| ImportRebinds::collect(scope, source))
                    .contains(name, None),
            }
    }
}

pub(super) fn owner(
    node: Node<'_>,
    source: &[u8],
    dir: &Path,
    ref_path: &str,
    project: &RustPathOwnerProjectProof,
    namespace: Namespace,
    rebinds: &ScopeRebinds,
) -> Option<PathBuf> {
    if !project.allows_reexport_paths() || !matches!(node.kind(), "identifier" | "type_identifier")
    {
        return None;
    }
    let name = node.utf8_text(source).ok()?;
    let ref_file = Path::new(ref_path);
    if project.reexport_old_sources.contains_key(ref_file) {
        return None;
    }
    let (_package, src, current_module) = cached_source_module_path(dir, ref_file, project)?;
    if cached_module_file(dir, &src, &current_module, project)? != ref_file {
        return None;
    }
    let mut ancestor = node.parent();
    let mut use_statement = None;
    while let Some(parent) = ancestor {
        if parent.kind() == "use_declaration" {
            if parent
                .parent()
                .is_none_or(|root| root.kind() != "source_file")
                || has_attribute_prefix(parent)
            {
                return None;
            }
            use_statement = Some(parent);
            break;
        }
        ancestor = parent.parent();
    }
    if use_statement.is_none()
        && !matches!(
            (namespace, node.kind()),
            (Namespace::Type, "type_identifier") | (Namespace::Function, "identifier")
        )
    {
        return None;
    }
    let (target_module, target_name) = if let Some(statement) = use_statement {
        let argument = statement.child_by_field_name("argument")?;
        let edges = expand_use_edges(argument, source, &current_module)?;
        let mut matching = edges.iter().filter_map(|edge| match edge {
            RustPubUseEdge::Named {
                exported_name,
                target_module,
                target_item,
                origin,
                ..
            } if target_item == name || exported_name == name => {
                Some((target_module.clone(), target_item.clone(), *origin))
            }
            _ => None,
        });
        let target = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        if target.2 != UsePathOrigin::Anchored {
            return None;
        }
        (target.0, target.1)
    } else {
        if has_uncertain_ancestor(node) {
            return None;
        }
        let mut scope = node.parent();
        while let Some(parent) = scope {
            if namespace == Namespace::Type
                && matches!(
                    parent.kind(),
                    "function_item"
                        | "impl_item"
                        | "trait_item"
                        | "struct_item"
                        | "enum_item"
                        | "union_item"
                )
                && parent
                    .child_by_field_name("type_parameters")
                    .and_then(|params| params.utf8_text(source).ok())
                    .is_some_and(|params| params.contains(name))
            {
                return None;
            }
            if (matches!(
                parent.kind(),
                "function_item" | "closure_expression" | "block"
            ) || (namespace == Namespace::Function && parent.kind() == "match_arm"))
                && rebinds.can_rebind(parent, source, namespace, name)
            {
                return None;
            }
            scope = parent.parent();
        }
        if let Some(parent) = node.parent().filter(|parent| {
            matches!(
                parent.kind(),
                "scoped_type_identifier" | "scoped_identifier"
            ) && parent
                .child_by_field_name("name")
                .is_some_and(|field| field.id() == node.id())
        }) {
            qualified_target(path_segments(parent, source)?, &current_module, name)?
        } else {
            (current_module.clone(), name.to_owned())
        }
    };
    let mut seen = HashSet::new();
    resolve_name(
        dir,
        &src,
        &target_module,
        &target_name,
        namespace,
        &current_module,
        project,
        &mut seen,
        0,
    )
}

pub(super) fn alias_import_used(
    node: Node<'_>,
    source: &[u8],
    dir: &Path,
    ref_path: &str,
    project: &RustPathOwnerProjectProof,
) -> bool {
    let mut ancestor = node.parent();
    let mut alias = None;
    let mut statement = None;
    while let Some(parent) = ancestor {
        if parent.kind() == "use_as_clause" {
            let mut cursor = parent.walk();
            let children = parent.named_children(&mut cursor).collect::<Vec<_>>();
            if children.len() == 2
                && children[0].start_byte() <= node.start_byte()
                && node.end_byte() <= children[0].end_byte()
            {
                alias = children[1].utf8_text(source).ok();
            }
        }
        if parent.kind() == "use_declaration" {
            statement = Some(parent);
            break;
        }
        ancestor = parent.parent();
    }
    let (Some(alias), Some(statement)) = (alias, statement) else {
        return false;
    };
    if alias == "_" || alias == node.utf8_text(source).unwrap_or("") {
        return false;
    }
    if proven_external_alias(statement, source, dir, ref_path, project) {
        return false;
    }
    if has_any_pub_visibility(statement, source) {
        return true;
    }
    let mut pending = vec![statement.parent().unwrap_or(statement)];
    while let Some(current) = pending.pop() {
        if current.id() == statement.id() {
            continue;
        }
        if current.kind() == "mod_item" && current.child_by_field_name("body").is_none() {
            return true;
        }
        if current.kind() == "macro_invocation"
            && !current
                .child_by_field_name("macro")
                .and_then(|name| name.utf8_text(source).ok())
                .is_some_and(is_allowed_expression_macro)
        {
            return true;
        }
        if matches!(current.kind(), "identifier" | "type_identifier")
            && current.utf8_text(source).ok() == Some(alias)
        {
            return true;
        }
        // 属性の文字列 (`#[serde(skip_serializing_if = "is_zero")]` など) も別名の使用箇所
        // (refs は文字列由来の参照として数える)。別名の使用は元名の参照として検索に出ない
        // ので、ここで見落とすと元名の import 行が情報提供に落ち、blocking がどこにも
        // 出なくなる。属性ごとのキーまでは見ず、属性内の文字列に別名が識別子として現れれば
        // 使用とみなす (保守側)。
        if current.kind() == "string_content"
            && string_mentions_identifier(current, source, alias)
            && has_attribute_ancestor(current)
        {
            return true;
        }
        let mut cursor = current.walk();
        pending.extend(current.named_children(&mut cursor));
    }
    false
}

/// 文字列の中身を識別子の区切りで分けたとき、`name` (`r#` は外して比べる) が現れるか。
fn string_mentions_identifier(node: Node<'_>, source: &[u8], name: &str) -> bool {
    let name = name.strip_prefix("r#").unwrap_or(name);
    node.utf8_text(source).is_ok_and(|text| {
        text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .any(|token| token == name)
    })
}

/// 属性 (`#[...]` / `#![...]`) の中にあるノードか。
fn has_attribute_ancestor(node: Node<'_>) -> bool {
    let mut ancestor = node.parent();
    while let Some(parent) = ancestor {
        match parent.kind() {
            "attribute_item" | "inner_attribute_item" => return true,
            "source_file" | "declaration_list" | "block" => return false,
            _ => ancestor = parent.parent(),
        }
    }
    false
}

fn proven_external_alias(
    statement: Node<'_>,
    source: &[u8],
    dir: &Path,
    ref_path: &str,
    project: &RustPathOwnerProjectProof,
) -> bool {
    let proof = || {
        let argument = statement.child_by_field_name("argument")?;
        let alias_clause = argument.kind().eq("use_as_clause").then_some(argument)?;
        let target = alias_clause.named_child(0)?;
        let segments = path_segments(target, source)?;
        let first = segments.first()?.as_str();
        if segments.len() < 2 {
            return None;
        }
        external_crate_manifest(first, dir, ref_path, project)
    };
    proof().is_some()
}

/// 外部クレート名の束縛を確認し、依存指定を含む呼び出し元の manifest を返す。
fn external_crate_manifest(
    first: &str,
    dir: &Path,
    ref_path: &str,
    project: &RustPathOwnerProjectProof,
) -> Option<toml::Value> {
    if !project.allows_external_alias_paths()
        || project
            .reexport_old_sources
            .contains_key(Path::new(ref_path))
        || matches!(first, "crate" | "self" | "super")
    {
        return None;
    }
    let (_package, src, _module) = cached_source_module_path(dir, Path::new(ref_path), project)?;
    let manifest = read_input_text_file(&dir.join(src.parent()?.join("Cargo.toml")))?;
    let manifest: toml::Value = toml::from_str(&manifest).ok()?;
    let edition = manifest.get("package")?.get("edition")?.as_str()?;
    if !matches!(edition, "2018" | "2021" | "2024") {
        return None;
    }
    let package_name = manifest.get("package")?.get("name")?.as_str()?;
    let lib_name = manifest
        .get("lib")
        .and_then(|lib| lib.get("name"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| package_name.replace('-', "_"));
    if first == lib_name {
        return None;
    }
    if !matches!(first, "std" | "core" | "alloc") {
        if manifest.get("patch").is_some() || manifest.get("replace").is_some() {
            return None;
        }
        // 祖先のワークスペースの `[patch]` と、Cargo が読む設定 (祖先と `$CARGO_HOME`) による
        // 依存の取得元・コンパイラの差し替えを除く。
        let package_root =
            super::rust_cargo_config::absolute_package_root(&dir.join(src.parent()?))?;
        let cargo = &project.cargo_configs;
        if cargo
            .ancestors(&package_root)
            .skip(1)
            .any(|parent| parent.join("Cargo.toml").exists())
            || !cargo.keeps_dependency_sources(&package_root)
        {
            return None;
        }
        let dependency = ["dependencies", "dev-dependencies", "build-dependencies"]
            .iter()
            .find_map(|table| manifest.get(table).and_then(|deps| deps.get(first)))?;
        let registry_version = dependency.is_str()
            || dependency.as_table().is_some_and(|table| {
                table.get("version").is_some_and(toml::Value::is_str)
                    && !["path", "workspace", "git"]
                        .iter()
                        .any(|key| table.contains_key(*key))
            });
        if !registry_version {
            return None;
        }
    }
    let root_file = cached_module_file(dir, &src, &[], project)?;
    if project.reexport_old_sources.contains_key(&root_file) {
        return None;
    }
    let root_source = read_input_file(&dir.join(&root_file))?;
    let tree = parser::parse_source(&root_source, LangId::Rust).ok()?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    let mut cursor = root.walk();
    for item in root.named_children(&mut cursor) {
        match item.kind() {
            "attribute_item" | "inner_attribute_item" => {
                super::rust_std_origin::safe_attribute(item, &root_source)?;
            }
            "macro_invocation" | "extern_crate_declaration" => return None,
            "use_declaration" => {
                let argument = item.child_by_field_name("argument")?;
                let edges = expand_use_edges(argument, &root_source, &[])?;
                if edges.iter().any(|edge| match edge {
                    RustPubUseEdge::Named { exported_name, .. } => {
                        may_bind_rust_name(exported_name, first)
                    }
                    RustPubUseEdge::Wildcard { .. } => true,
                }) {
                    return None;
                }
            }
            _ => {
                if item
                    .child_by_field_name("name")
                    .and_then(|name| name.utf8_text(&root_source).ok())
                    .is_some_and(|name| may_bind_rust_name(name, first))
                {
                    return None;
                }
            }
        }
    }
    Some(manifest)
}

fn qualified_target(
    segments: Vec<String>,
    current: &[String],
    name: &str,
) -> Option<(Vec<String>, String)> {
    let (first, rest) = segments.split_first()?;
    if rest.last().map(String::as_str) != Some(name) {
        return None;
    }
    let mut target = match first.as_str() {
        "crate" => Vec::new(),
        "self" => current.to_vec(),
        "super" => {
            let mut parent = current.to_vec();
            parent.pop()?;
            parent
        }
        _ => return None,
    };
    for segment in rest.iter().take(rest.len().saturating_sub(1)) {
        match segment.as_str() {
            "super" if first == "super" => {
                target.pop()?;
            }
            "self" => {}
            "crate" | "super" => return None,
            _ => target.push(segment.clone()),
        }
    }
    Some((target, name.to_owned()))
}

#[allow(clippy::too_many_arguments)]
fn resolve_name(
    dir: &Path,
    src: &Path,
    module: &[String],
    name: &str,
    namespace: Namespace,
    caller: &[String],
    project: &RustPathOwnerProjectProof,
    seen: &mut HashSet<(Vec<String>, String, Namespace)>,
    depth: usize,
) -> Option<PathBuf> {
    if depth >= 64 || !seen.insert((module.to_vec(), name.to_owned(), namespace)) {
        return None;
    }
    let file = cached_module_file(dir, src, module, project)?;
    stable_module_chain(dir, src, module, project)?;
    let bindings = load_bindings(dir, &file, module, project)?;
    if bindings.opaque {
        return None;
    }
    let (declarations, unknown) = match namespace {
        Namespace::Type => (&bindings.types, &bindings.unknown_types),
        Namespace::Function => (&bindings.functions, &bindings.unknown_functions),
    };
    if unknown.contains(name) {
        return None;
    }
    let imports: Vec<_> = bindings
        .named
        .iter()
        .filter(|edge| edge.name == name)
        .collect();
    if declarations.contains_key(name) && !imports.is_empty() {
        return None;
    }
    if let Some(visibility) = declarations.get(name) {
        if !visibility.allows(module, caller) {
            return None;
        }
        if *visibility == Visibility::Parent && !caller.starts_with(module) {
            // 条件付きの mod が無効なら、同名のファイルがあっても use の別名を指し得る。
            for path in seen
                .iter()
                .map(|(path, _, _)| path.as_slice())
                .chain([caller])
            {
                if cached_module_file(dir, src, path, project)?
                    != project.declared_module_file(src, path)?
                {
                    return None;
                }
            }
        }
        return Some(file);
    }
    if imports.len() > 1 {
        return None;
    }
    if let Some(edge) = imports.first() {
        if !edge.visibility.allows(module, caller) {
            return None;
        }
        return resolve_name(
            dir,
            src,
            &edge.target_module,
            &edge.target_name,
            namespace,
            caller,
            project,
            seen,
            depth + 1,
        );
    }
    let mut owner = None;
    for edge in &bindings.globs {
        if !edge.visibility.allows(module, caller) {
            return None;
        }
        let next = resolve_name(
            dir,
            src,
            &edge.target_module,
            name,
            namespace,
            caller,
            project,
            seen,
            depth + 1,
        )?;
        if owner.as_ref().is_some_and(|previous| previous != &next) {
            return None;
        }
        owner = Some(next);
    }
    owner
}

pub(super) struct BindingVersions {
    current: Arc<ModuleBindings>,
    old: Option<ModuleBindings>,
}

#[derive(PartialEq, Eq)]
enum CallPathStep<'a> {
    Type,
    Function,
    Module,
    Import(&'a [String], &'a str),
}

impl ModuleBindings {
    fn call_path_step<'a>(&'a self, name: &'a str, remaining: usize) -> Option<CallPathStep<'a>> {
        if self.unknown_types.contains(name) || self.unknown_functions.contains(name) {
            return None;
        }
        if remaining == 1 && self.types.contains_key(name) {
            return Some(CallPathStep::Type);
        }
        if remaining == 0 && self.functions.contains_key(name) {
            return Some(CallPathStep::Function);
        }
        if self
            .modules
            .iter()
            .filter(|(child, _)| child == name)
            .count()
            == 1
        {
            return Some(CallPathStep::Module);
        }
        let mut imports = self.named.iter().filter(|i| i.name == name);
        if let Some(edge) = imports.next() {
            return imports
                .next()
                .is_none()
                .then_some(CallPathStep::Import(&edge.target_module, &edge.target_name));
        }
        if !self.opaque
            && let [glob] = &self.globs[..]
        {
            return Some(CallPathStep::Import(&glob.target_module, name));
        }
        None
    }
}

/// 修飾パスの各部分を、旧新で同じ明示宣言か import まで辿る。
pub(super) fn declared_call_owner(
    project: &RustPathOwnerProjectProof,
    file: &Path,
    path: &[String],
) -> Option<QualifiedCallOwner> {
    let current = project.ordinary_private_module(file)?;
    let root = &project.root;
    if project
        .declared_module_file(&current.src, &current.path)
        .as_deref()
        != Some(file)
    {
        return None;
    }
    let mut module = current.path.clone();
    let mut tail = std::collections::VecDeque::from(path.to_owned());
    match tail.front()?.as_str() {
        "crate" => {
            tail.pop_front();
            module.clear();
        }
        "self" => {
            tail.pop_front();
        }
        "super" => {
            while tail.front().is_some_and(|n| n == "super") {
                tail.pop_front();
                module.pop()?;
            }
        }
        _ => {}
    }
    let mut seen = HashSet::new();
    while let Some(name) = tail.pop_front() {
        if !seen.insert((module.clone(), name.clone())) {
            return None;
        }
        let owner = if module.is_empty() && current.library_only {
            current.src.join("lib.rs")
        } else {
            project.declared_module_file(&current.src, &module)?
        };
        let versions = binding_versions(root, &owner, &module, project)?;
        let step = versions.current.call_path_step(&name, tail.len())?;
        if versions
            .old
            .as_ref()
            .is_some_and(|old| old.call_path_step(&name, tail.len()).as_ref() != Some(&step))
        {
            return None;
        }
        match step {
            CallPathStep::Type => {
                return project
                    .unrelocated(&owner)
                    .then_some(QualifiedCallOwner::Type);
            }
            CallPathStep::Function => {
                return project
                    .unrelocated(&owner)
                    .then_some(QualifiedCallOwner::Function(owner));
            }
            CallPathStep::Module => module.push(name),
            CallPathStep::Import(next, item) => {
                module = next.to_vec();
                tail.push_front(item.to_owned());
            }
        }
    }
    None
}

fn load_bindings(
    dir: &Path,
    file: &Path,
    module: &[String],
    project: &RustPathOwnerProjectProof,
) -> Option<Arc<ModuleBindings>> {
    let bindings = binding_versions(dir, file, module, project)?;
    bindings.old.is_none().then(|| bindings.current.clone())
}

fn binding_versions(
    dir: &Path,
    file: &Path,
    module: &[String],
    project: &RustPathOwnerProjectProof,
) -> Option<Arc<BindingVersions>> {
    if let Some(cached) = project
        .reexport_files
        .lock()
        .expect("Rust re-export cache mutex poisoned")
        .get(file)
    {
        return cached.clone();
    }
    let parsed = (|| {
        let full = dir.join(file);
        if !full
            .canonicalize()
            .ok()?
            .starts_with(project.canonical_root.as_ref()?)
        {
            return None;
        }
        let source = read_input_file(&full)?;
        let tree = parser::parse_source(&source, LangId::Rust).ok()?;
        let bindings = parse_bindings(tree.root_node(), &source, module)?;
        let old = if let Some(old_source) = project.reexport_old_sources.get(file) {
            let old_source = old_source.as_ref()?;
            let old_tree = parser::parse_source(old_source, LangId::Rust).ok()?;
            let old_bindings = parse_bindings(old_tree.root_node(), old_source, module)?;
            (old_bindings != bindings).then_some(old_bindings)
        } else {
            None
        };
        Some(Arc::new(BindingVersions {
            current: Arc::new(bindings),
            old,
        }))
    })();
    project
        .reexport_files
        .lock()
        .expect("Rust re-export cache mutex poisoned")
        .insert(file.to_owned(), parsed.clone());
    parsed
}

pub(super) fn stable_module_chain(
    dir: &Path,
    src: &Path,
    module: &[String],
    project: &RustPathOwnerProjectProof,
) -> Option<()> {
    let key = (src.to_owned(), module.to_vec());
    if let Some(stable) = project
        .reexport_stable_chains
        .lock()
        .expect("Rust re-export chain cache mutex poisoned")
        .get(&key)
    {
        return stable.then_some(());
    }
    let result = stable_module_chain_uncached(dir, src, module, project).is_some();
    project
        .reexport_stable_chains
        .lock()
        .expect("Rust re-export chain cache mutex poisoned")
        .insert(key, result);
    result.then_some(())
}

fn stable_module_chain_uncached(
    dir: &Path,
    src: &Path,
    module: &[String],
    project: &RustPathOwnerProjectProof,
) -> Option<()> {
    for (depth, child_name) in module.iter().enumerate() {
        let parent_file = cached_module_file(dir, src, &module[..depth], project)?;
        let Some(old_source) = project.reexport_old_sources.get(&parent_file) else {
            continue;
        };
        let old_source = old_source.as_ref()?;
        let new_source = read_input_file(&dir.join(&parent_file))?;
        let old_tree = parser::parse_source(old_source, LangId::Rust).ok()?;
        let new_tree = parser::parse_source(&new_source, LangId::Rust).ok()?;
        let old = parse_bindings(old_tree.root_node(), old_source, &module[..depth])?;
        let new = parse_bindings(new_tree.root_node(), &new_source, &module[..depth])?;
        if old.opaque || new.opaque {
            return None;
        }
        let old_declarations = old
            .modules
            .iter()
            .filter(|(name, _)| name == child_name)
            .collect::<Vec<_>>();
        let new_declarations = new
            .modules
            .iter()
            .filter(|(name, _)| name == child_name)
            .collect::<Vec<_>>();
        if old_declarations.len() != 1 || old_declarations != new_declarations {
            return None;
        }
    }
    Some(())
}

fn cached_source_module_path(
    dir: &Path,
    file: &Path,
    project: &RustPathOwnerProjectProof,
) -> Option<(PathBuf, PathBuf, Vec<String>)> {
    if let Some(cached) = project
        .reexport_source_modules
        .lock()
        .expect("Rust source module cache mutex poisoned")
        .get(file)
    {
        return cached.clone();
    }
    let result = source_module_path(dir, file);
    project
        .reexport_source_modules
        .lock()
        .expect("Rust source module cache mutex poisoned")
        .insert(file.to_owned(), result.clone());
    result
}

fn cached_module_file(
    dir: &Path,
    src: &Path,
    module: &[String],
    project: &RustPathOwnerProjectProof,
) -> Option<PathBuf> {
    let key = (src.to_owned(), module.to_vec());
    if let Some(cached) = project
        .reexport_module_files
        .lock()
        .expect("Rust module file cache mutex poisoned")
        .get(&key)
    {
        return cached.clone();
    }
    let result = private_module_file(dir, src, module, false);
    project
        .reexport_module_files
        .lock()
        .expect("Rust module file cache mutex poisoned")
        .insert(key, result.clone());
    result
}

fn parse_bindings(root: Node<'_>, source: &[u8], module: &[String]) -> Option<ModuleBindings> {
    if root.kind() != "source_file" || root.has_error() {
        return None;
    }
    let mut bindings = ModuleBindings {
        types: HashMap::new(),
        functions: HashMap::new(),
        unknown_types: HashSet::new(),
        unknown_functions: HashSet::new(),
        named: Vec::new(),
        globs: Vec::new(),
        modules: Vec::new(),
        opaque: false,
    };
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        if child.kind() == "inner_attribute_item" {
            let name = child
                .named_child(0)
                .and_then(|value| value.named_child(0))
                .and_then(|value| value.utf8_text(source).ok());
            if super::rust_std_origin::safe_attribute(child, source).is_none()
                || name == Some("cfg")
            {
                bindings.opaque = true;
            }
            continue;
        }
        if matches!(
            child.kind(),
            "macro_invocation" | "macro_definition" | "extern_crate_declaration"
        ) {
            bindings.opaque = true;
            continue;
        }
        if child.kind() == "use_declaration" {
            let attributes = item_attributes(child, source);
            if attributes == AttributeStatus::Opaque {
                bindings.opaque = true;
                continue;
            }
            let argument = child.child_by_field_name("argument")?;
            let Some(edges) = expand_use_edges(argument, source, module) else {
                bindings.opaque = true;
                continue;
            };
            let visibility = visibility(child, source);
            for edge in edges {
                let origin = edge.origin();
                match edge {
                    RustPubUseEdge::Named {
                        exported_name,
                        mut target_module,
                        target_item,
                        ..
                    } => {
                        if origin != UsePathOrigin::Global && attributes == AttributeStatus::Safe {
                            if origin == UsePathOrigin::Bare {
                                target_module.splice(0..0, module.iter().cloned());
                            }
                            bindings.named.push(NamedImport {
                                name: exported_name,
                                target_module,
                                target_name: target_item,
                                visibility,
                                origin,
                            });
                        } else {
                            bindings.unknown_types.insert(exported_name.clone());
                            bindings.unknown_functions.insert(exported_name);
                        }
                    }
                    RustPubUseEdge::Wildcard { target_module, .. } => {
                        if origin == UsePathOrigin::Anchored && attributes == AttributeStatus::Safe
                        {
                            bindings.globs.push(GlobImport {
                                target_module,
                                visibility,
                            });
                        } else {
                            bindings.opaque = true;
                        }
                    }
                }
            }
            continue;
        }
        let named = child
            .child_by_field_name("name")
            .and_then(|name| name.utf8_text(source).ok());
        if let Some(name) = named {
            if item_attributes(child, source) != AttributeStatus::Safe {
                bindings.unknown_types.insert(name.to_owned());
                bindings.unknown_functions.insert(name.to_owned());
                continue;
            }
            let visibility = visibility(child, source);
            match child.kind() {
                "struct_item" | "enum_item" | "union_item" | "trait_item" => {
                    if bindings.types.insert(name.to_owned(), visibility).is_some() {
                        bindings.unknown_types.insert(name.to_owned());
                    }
                }
                "function_item" => {
                    if bindings
                        .functions
                        .insert(name.to_owned(), visibility)
                        .is_some()
                    {
                        bindings.unknown_functions.insert(name.to_owned());
                    }
                }
                "type_item" => {
                    bindings.unknown_types.insert(name.to_owned());
                }
                "const_item" | "static_item" => {
                    bindings.unknown_functions.insert(name.to_owned());
                }
                "mod_item" if child.child_by_field_name("body").is_some() => {
                    bindings.unknown_types.insert(name.to_owned());
                }
                "mod_item" => {
                    bindings.modules.push((name.to_owned(), visibility));
                }
                _ => {}
            }
        }
    }
    Some(bindings)
}

fn expand_use_edges(
    argument: Node<'_>,
    source: &[u8],
    module: &[String],
) -> Option<Vec<RustPubUseEdge>> {
    let mut edges = Vec::new();
    expand_rust_use_tree_edges_ast(argument, source, &[], module, module, None, &mut edges)?;
    Some(edges)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum AttributeStatus {
    Safe,
    Conditional,
    Opaque,
}

fn item_attributes(node: Node<'_>, source: &[u8]) -> AttributeStatus {
    let mut status = AttributeStatus::Safe;
    let mut previous = node.prev_named_sibling();
    while let Some(attribute) = previous {
        if matches!(attribute.kind(), "line_comment" | "block_comment") {
            previous = attribute.prev_named_sibling();
            continue;
        }
        if attribute.kind() != "attribute_item" {
            break;
        }
        if super::rust_std_origin::safe_attribute(attribute, source).is_none() {
            return AttributeStatus::Opaque;
        }
        let name = attribute
            .named_child(0)
            .and_then(|value| value.named_child(0))
            .and_then(|value| value.utf8_text(source).ok());
        if matches!(name, Some("cfg" | "test")) {
            status = AttributeStatus::Conditional;
        }
        previous = attribute.prev_named_sibling();
    }
    status
}

fn has_any_pub_visibility(node: Node<'_>, source: &[u8]) -> bool {
    let text = node.utf8_text(source).unwrap_or("").trim_start();
    text.strip_prefix("pub")
        .is_some_and(|rest| rest.starts_with(char::is_whitespace) || rest.starts_with('('))
}

fn visibility(node: Node<'_>, source: &[u8]) -> Visibility {
    let text = node.utf8_text(source).unwrap_or("").trim_start();
    if text.strip_prefix("pub").is_some_and(|rest| {
        rest.starts_with(char::is_whitespace) && !rest.trim_start().starts_with('(')
    }) || text
        .strip_prefix("pub(crate)")
        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
    {
        Visibility::Crate
    } else if node.kind() == "function_item"
        && super::rust_visibility_scope::visibility_modifier(node)
            .and_then(|modifier| modifier.named_child(0))
            .is_some_and(|path| path.kind() == "super")
    {
        Visibility::Parent
    } else {
        Visibility::Private
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_binding_origins_are_decided_per_group_edge() {
        let source = b"use {crate :: alpha :: helper as root_helper, self :: alpha :: helper as child_helper, super :: alpha :: helper as parent_helper, alpha :: helper as bare_helper, ::alpha :: helper as external_helper, self :: alpha :: *};";
        let tree = parser::parse_source(source, LangId::Rust).unwrap();
        let bindings = parse_bindings(tree.root_node(), source, &["beta".to_owned()]).unwrap();
        assert!(!bindings.opaque);
        let names: Vec<_> = bindings
            .named
            .iter()
            .map(|edge| {
                (
                    edge.name.as_str(),
                    edge.target_module
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>(),
                    edge.target_name.as_str(),
                )
            })
            .collect();
        assert_eq!(
            names,
            vec![
                ("root_helper", vec!["alpha"], "helper"),
                ("child_helper", vec!["beta", "alpha"], "helper"),
                ("parent_helper", vec!["alpha"], "helper"),
                ("bare_helper", vec!["beta", "alpha"], "helper"),
            ]
        );
        assert!(bindings.unknown_types.contains("external_helper"));
        assert!(bindings.unknown_functions.contains("external_helper"));
        assert_eq!(bindings.globs.len(), 1);
        assert_eq!(bindings.globs[0].target_module, ["beta", "alpha"]);
    }
}
