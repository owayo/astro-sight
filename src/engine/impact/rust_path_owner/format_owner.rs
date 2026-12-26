//! 標準 format! と証明できる引数内だけ、外側のローカルな値束縛を使う。

use super::registry_macros::SerdeDerives;
use super::*;
use crate::engine::tree_walk::{Children, any_node};

#[derive(Clone, Default)]
pub(super) struct Environment {
    imports: HashSet<String>,
    attributes: HashSet<String>,
    used_macros: HashSet<String>,
}

impl Environment {
    pub(super) fn merge(&mut self, other: Self) {
        self.imports.extend(other.imports);
        self.attributes.extend(other.attributes);
        self.used_macros.extend(other.used_macros);
    }

    /// `macro_name` を差し替える import・定義が無く、import した名前が属性やほかの
    /// マクロの名前と重ならないか。
    pub(super) fn plain(&self, macro_name: &str) -> bool {
        !self.imports.contains(macro_name) && self.consistent()
    }

    /// import した名前が、スコープの属性・derive や文の位置のマクロの名前と重ならないか (重なれば
    /// それらは自作のものかもしれず、展開が名前の束縛を足し得る)。
    pub(super) fn consistent(&self) -> bool {
        self.imports.is_disjoint(&self.attributes) && self.imports.is_disjoint(&self.used_macros)
    }

    pub(super) fn closed_imports(&self) -> bool {
        self.used_macros.is_empty() && self.consistent()
    }

    pub(super) fn plain_block(&self, name: &str) -> bool {
        self.attributes.is_empty() && self.used_macros.is_empty() && !self.imports.contains(name)
    }

    /// `names` のどれかを import・マクロの定義で差し替えているか。
    pub(super) fn shadows_any(&self, names: &[String]) -> bool {
        names.iter().any(|name| self.imports.contains(name))
    }
}

/// `use super::*;` か。親 module の名前 (親の import を含む) をこのスコープへ持ち込む。
pub(super) fn is_parent_glob(item: Node<'_>) -> bool {
    let Some(argument) = item
        .child_by_field_name("argument")
        .filter(|_| item.kind() == "use_declaration")
    else {
        return false;
    };
    let mut cursor = argument.walk();
    argument.kind() == "use_wildcard"
        && argument
            .named_children(&mut cursor)
            .any(|node| node.kind() == "super")
        && argument
            .named_children(&mut argument.walk())
            .all(|node| matches!(node.kind(), "super" | "line_comment" | "block_comment"))
}

pub(super) fn has_parent_glob(scope: Node<'_>) -> bool {
    let mut cursor = scope.walk();
    scope.named_children(&mut cursor).any(is_parent_glob)
}

/// リリース時の Windows サブシステム指定だけを持つ内側属性か。
pub(super) fn release_windows_subsystem(item: Node<'_>, source: &[u8]) -> bool {
    use crate::engine::tree_walk::{Walk, walk_preorder};
    use std::ops::ControlFlow;

    if item.kind() != "inner_attribute_item" || item.has_error() {
        return false;
    }
    let mut expected =
        r#"# ! [ cfg_attr ( not ( debug_assertions ) , windows_subsystem = "windows" ) ]"#
            .split_ascii_whitespace();
    let result = walk_preorder(item, Children::All, |node, _| {
        if node.child_count() != 0 && node.kind() != "string_literal" {
            return ControlFlow::Continue(Walk::Descend);
        }
        let text = match node.utf8_text(source) {
            Ok("\"console\"") if node.kind() == "string_literal" => "\"windows\"",
            Ok(text) => text,
            Err(_) => return ControlFlow::Break(()),
        };
        if expected.next() == Some(text) {
            ControlFlow::Continue(Walk::Skip)
        } else {
            ControlFlow::Break(())
        }
    });
    result.is_continue() && expected.next().is_none()
}

pub(super) fn environment(
    scope: Node<'_>,
    source: &[u8],
    approved: Option<usize>,
    imports_in_scope: bool,
) -> Option<Environment> {
    let (result, glob) = environment_with_glob(scope, source, approved, imports_in_scope)?;
    (!glob).then_some(result)
}

/// [`environment`] と同じ。ただし、名前を解けない glob の `use` があっても `None` にせず、その有無を
/// 2 つ目の値で返す。
pub(super) fn environment_with_glob(
    scope: Node<'_>,
    source: &[u8],
    approved: Option<usize>,
    imports_in_scope: bool,
) -> Option<(Environment, bool)> {
    scope_environment(scope, source, approved, imports_in_scope, None, false)
}

/// serde の derive が crates.io のものと確認済みのモジュールでは、生成される impl が別の文のマクロを差し替えない。
fn module_environment(
    scope: Node<'_>,
    source: &[u8],
    file: &Path,
    project: &RustPathOwnerProjectProof,
    visible: bool,
    binary_root: bool,
) -> Option<(Environment, bool)> {
    scope_environment(scope, source, None, visible, None, binary_root).or_else(|| {
        if memchr::memmem::find(source, b"serde").is_none()
            || !super::registry_macros::stock_dependency(project, file, "serde")
        {
            return None;
        }
        let derives = SerdeDerives::imports(scope, source, false);
        scope_environment(scope, source, None, visible, Some(&derives), binary_root)
    })
}

/// 確認した版の JsonSchema と serde の derive は、生成する use・impl を無名定数の中に置く。
pub(super) fn visibility_environment(
    scope: Node<'_>,
    source: &[u8],
    file: &Path,
    project: &RustPathOwnerProjectProof,
) -> Option<(Environment, bool)> {
    module_environment(scope, source, file, project, true, false).or_else(|| {
        if memchr::memmem::find(source, b"schemars::JsonSchema").is_none()
            || has_parent_glob(scope)
            || !super::registry_macros::stock_dependency(project, file, "serde")
            || !super::registry_macros::stock_dependency(project, file, "schemars")
        {
            return None;
        }
        let derives = SerdeDerives::imports(scope, source, true);
        scope_environment(scope, source, None, true, Some(&derives), false)
            .filter(|(_, glob)| !glob)
    })
}

fn scope_environment(
    scope: Node<'_>,
    source: &[u8],
    approved: Option<usize>,
    imports_in_scope: bool,
    derives: Option<&SerdeDerives>,
    binary_root: bool,
) -> Option<(Environment, bool)> {
    let mut result = Environment::default();
    let mut textual = HashSet::new();
    let mut glob = false;
    let mut cursor = scope.walk();
    for item in scope.named_children(&mut cursor) {
        match item.kind() {
            "use_declaration" => {
                item.child_by_field_name("argument")?;
                if !is_parent_glob(item) {
                    if let Some(names) = root_use_names(item, source) {
                        result.imports.extend(names);
                    } else {
                        glob = true;
                    }
                }
            }
            "extern_crate_declaration" => return None,
            "attribute_item" | "inner_attribute_item" => {
                if binary_root && release_windows_subsystem(item, source) {
                    continue;
                }
                let name = item
                    .named_child(0)
                    .and_then(|node| node.named_child(0))
                    .and_then(|node| node.utf8_text(source).ok());
                // `path` は組み込みの属性 (import と重なれば rustc が曖昧とする)。
                if name == Some("path") {
                    continue;
                }
                // `global_allocator` は prelude の属性のマクロなので、同じ名前の import で
                // 差し替えられる。名前を数えて import との重なりを確かめる。
                if name == Some("global_allocator") {
                    result.attributes.insert("global_allocator".to_owned());
                    continue;
                }
                let names = super::super::rust_std_origin::safe_attribute(item, source)
                    .or_else(|| derives?.attribute(item, source))?;
                result.attributes.extend(names);
            }
            "mod_item" | "type_item"
                if derives.is_some()
                    && item.child_by_field_name("name").is_some_and(|n| {
                        n.utf8_text(source).ok().is_none_or(|name| {
                            !name.is_ascii()
                                || name.trim_start_matches("r#") == "serde"
                                || derives.is_some_and(|d| d.schema)
                                    && name.trim_start_matches("r#") == "schemars"
                        })
                    }) =>
            {
                return None;
            }
            "macro_definition" => {
                let name = item.child_by_field_name("name")?.utf8_text(source).ok()?;
                let name = name.strip_prefix("r#").unwrap_or(name).to_owned();
                textual.insert(name.clone());
                result.imports.insert(name);
            }
            "macro_invocation" if Some(item.id()) != approved => {
                let name = item.child_by_field_name("macro")?.utf8_text(source).ok()?;
                let name = name.strip_prefix("r#").unwrap_or(name);
                if !is_allowed_expression_macro(name) {
                    return None;
                }
                result.used_macros.insert(name.to_owned());
            }
            "expression_statement" => {
                let mut cursor = item.walk();
                for node in item
                    .named_children(&mut cursor)
                    .filter(|node| node.kind() == "macro_invocation" && Some(node.id()) != approved)
                {
                    let name = node.child_by_field_name("macro")?.utf8_text(source).ok()?;
                    let name = name.strip_prefix("r#").unwrap_or(name);
                    if !is_allowed_expression_macro(name) {
                        return None;
                    }
                    result.used_macros.insert(name.to_owned());
                }
            }
            _ => {}
        }
    }
    // 親 module の use は子へ継承されないが、macro_rules! の字句スコープは届く。
    if !imports_in_scope && result.attributes.is_empty() && result.used_macros.is_empty() {
        result.imports = textual;
        return Some((result, false));
    }
    Some((result, glob))
}

/// 同じ crate の通常のモジュールからの glob で持ち込める公開名を集める。
/// 非公開の import はそのモジュールから外へ出ない。別の glob は直接の mod 宣言だけを辿る。
fn local_glob_names(
    file: &Path,
    root: Node<'_>,
    source: &[u8],
    project: &RustPathOwnerProjectProof,
) -> Option<HashSet<String>> {
    let start = project.ordinary_private_module(file)?;
    let mut pending = Vec::new();
    let mut names = HashSet::new();
    let mut visited = HashSet::new();
    let collect = |root: Node<'_>,
                   bytes: &[u8],
                   module: &[String],
                   exported: bool,
                   pending: &mut Vec<Vec<String>>,
                   names: &mut HashSet<String>|
     -> Option<()> {
        let mut cursor = root.walk();
        if root.has_error() {
            return None;
        }
        for item in root.named_children(&mut cursor) {
            if exported
                && item
                    .named_child(0)
                    .is_some_and(|n| n.kind() == "visibility_modifier")
                && let Some(name) = item
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(bytes).ok())
            {
                names.insert(name.trim_start_matches("r#").to_owned());
            }
            if item.kind() != "use_declaration" {
                continue;
            }
            if exported
                && !item
                    .named_child(0)
                    .is_some_and(|n| n.kind() == "visibility_modifier")
            {
                continue;
            }
            if let Some(imports) = root_use_names(item, bytes) {
                if exported {
                    names.extend(imports);
                }
                continue;
            }
            if !exported && is_parent_glob(item) {
                continue;
            }
            let arg = item.child_by_field_name("argument")?;
            if arg.kind() != "use_wildcard" {
                return None;
            }
            let text = arg.utf8_text(bytes).ok()?.strip_suffix("::*")?;
            let mut path = module.to_vec();
            let mut parts = text.split("::").peekable();
            match parts.peek().copied()? {
                "crate" => {
                    path.clear();
                    parts.next();
                }
                "self" => {
                    parts.next();
                }
                "super" => {
                    while parts.next_if_eq(&"super").is_some() {
                        path.pop()?;
                    }
                }
                first => {
                    unique_module(root, first, bytes)?;
                }
            }
            for part in parts {
                if part.is_empty()
                    || !part
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_')
                {
                    return None;
                }
                path.push(part.to_owned());
            }
            pending.push(path);
        }
        Some(())
    };
    collect(root, source, &start.path, false, &mut pending, &mut names)?;
    if let Some(old) = project.reexport_old_sources.get(file) {
        let old = old.as_deref()?;
        let tree = parser::parse_source(old, LangId::Rust).ok()?;
        collect(
            tree.root_node(),
            old,
            &start.path,
            false,
            &mut pending,
            &mut names,
        )?;
    }
    while let Some(module) = pending.pop() {
        if !visited.insert(module.clone()) {
            continue;
        }
        let child = project.declared_module_file(&start.src, &module)?;
        if !project.unrelocated(&child) {
            return None;
        }
        let bytes = read_input_file(&project.root.join(&child))?;
        let previous = match project.reexport_old_sources.get(&child) {
            Some(source) => Some(source.as_deref()?),
            None => None,
        };
        // 変更された glob 元は旧版から持ち込めた名前・属性も調べる。
        for source in std::iter::once(bytes.as_slice()).chain(previous) {
            let tree = parser::parse_source(source, LangId::Rust).ok()?;
            let (env, glob) =
                module_environment(tree.root_node(), source, &child, project, false, false)?;
            // 通常の prelude の derive と同名の glob だけなら rustc は E0659 にする。
            // 明示した import・字句上の定義との衝突は consistent で除く。
            let glob_may_change_attributes = glob
                && env.attributes.iter().any(|name| {
                    name != "derive" && !super::super::rust_std_origin::builtin_derive(name)
                });
            if !env.consistent() || glob_may_change_attributes {
                return None;
            }
            collect(
                tree.root_node(),
                source,
                &module,
                true,
                &mut pending,
                &mut names,
            )?;
        }
    }
    Some(names)
}

fn sibling(mut node: Node<'_>, previous: bool) -> Option<Node<'_>> {
    loop {
        node = if previous {
            node.prev_sibling()?
        } else {
            node.next_sibling()?
        };
        if !matches!(node.kind(), "line_comment" | "block_comment") {
            return Some(node);
        }
    }
}

/// Cargo が tests/ 直下のファイルを独立したテストとして選ぶ通常の配置か。
pub(super) fn integration_package(
    dir: &Path,
    package: &Path,
    project: &RustPathOwnerProjectProof,
) -> Option<()> {
    let manifest = project.alias_cache.manifest(dir, package)?;
    let targets = RustTargets::from_manifest(&manifest, package)?;
    if !targets.has_package
        || !targets.roots_complete
        || targets.has_explicit_roots()
        || manifest.get("test").is_some()
        || manifest
            .get("package")?
            .get("autotests")
            .and_then(toml::Value::as_bool)
            == Some(false)
        || !matches!(
            manifest.get("package")?.get("edition")?.as_str()?,
            "2018" | "2021" | "2024"
        )
        || super::super::rust_std_origin::has_sysroot_dependency(&manifest, false)
    {
        return None;
    }
    Some(())
}

/// tests/target.rs の inline module が tests/target/leaf.rs を直接宣言する配置。
/// 親の字句マクロと、兄弟 module から glob で取り込み得る名前を合わせる。
fn integration_macro_base(
    dir: &Path,
    path: &Path,
    project: &RustPathOwnerProjectProof,
) -> Option<Environment> {
    let folder = path.parent()?;
    let tests = folder.parent()?;
    if tests.file_name()? != "tests" || path.extension()? != "rs" {
        return None;
    }
    let package = tests.parent()?;
    integration_package(dir, package, project)?;
    if !project
        .cargo_configs
        .keeps_dependency_sources(&dir.join(package))
    {
        return None;
    }
    let root = folder.with_extension("rs");
    if !project.allows_static_source_path(&root) {
        return None;
    }
    let root_source = read_input_file(&dir.join(&root))?;
    let root_tree = parser::parse_source(&root_source, LangId::Rust).ok()?;
    let root = root_tree.root_node();
    if root.has_error() {
        return None;
    }
    let mut combined = environment(root, &root_source, None, true)?;
    let module = unique_module(root, folder.file_name()?.to_str()?, &root_source)?;
    let body = module.child_by_field_name("body")?;
    combined.merge(environment(body, &root_source, None, true)?);
    let ordinary_leaf = |name: &str| -> Option<PathBuf> {
        let declaration = unique_module(body, name, &root_source)?;
        let leaf = folder.join(name).with_extension("rs");
        (declaration.child_by_field_name("body").is_none()
            && !checked_is_file(dir, &folder.join(name).join("mod.rs"))?
            && project.allows_static_source_path(&leaf))
        .then_some(leaf)
    };
    if ordinary_leaf(path.file_stem()?.to_str()?)? != path {
        return None;
    }
    let source = read_input_file(&dir.join(path))?;
    let tree = parser::parse_source(&source, LangId::Rust).ok()?;
    if tree.root_node().has_error() {
        return None;
    }
    let (local, glob) = environment_with_glob(tree.root_node(), &source, None, true)?;
    combined.merge(local);
    if glob {
        let mut cursor = tree.root_node().walk();
        for item in tree
            .root_node()
            .named_children(&mut cursor)
            .filter(|item| item.kind() == "use_declaration")
        {
            if root_use_names(item, &source).is_some() || is_parent_glob(item) {
                continue;
            }
            let argument = item.child_by_field_name("argument")?;
            if argument.kind() != "use_wildcard" {
                return None;
            }
            let name = argument
                .utf8_text(&source)
                .ok()?
                .strip_prefix("super::")?
                .strip_suffix("::*")?;
            if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return None;
            }
            let file = ordinary_leaf(name)?;
            let bytes = read_input_file(&dir.join(file))?;
            let tree = parser::parse_source(&bytes, LangId::Rust).ok()?;
            if tree.root_node().has_error() {
                return None;
            }
            combined.merge(environment(tree.root_node(), &bytes, None, true)?);
        }
    }
    Some(combined)
}

fn unique_module<'a>(root: Node<'a>, name: &str, source: &[u8]) -> Option<Node<'a>> {
    let mut cursor = root.walk();
    let mut modules = root.named_children(&mut cursor).filter(|node| {
        node.kind() == "mod_item"
            && node
                .child_by_field_name("name")
                .and_then(|n| n.utf8_text(source).ok())
                == Some(name)
    });
    let module = modules.next()?;
    (modules.next().is_none()
        && sibling(module, true).is_none_or(|prev| prev.kind() != "attribute_item"))
    .then_some(module)
}

fn argument_macro<'t>(node: Node<'t>, source: &[u8]) -> Option<(Node<'t>, Node<'t>)> {
    if node.kind() != "identifier"
        || sibling(node, true).is_some_and(|node| matches!(node.kind(), "::" | "."))
        || sibling(node, false).is_none_or(|node| {
            node.kind() != "token_tree"
                || node.child(0).and_then(|node| node.utf8_text(source).ok()) != Some("(")
        })
    {
        return None;
    }
    let mut ancestor = node.parent();
    let mut invocation = None;
    while let Some(current) = ancestor {
        if current.kind() == "macro_invocation" {
            invocation = Some(current);
            break;
        }
        if current.kind() != "token_tree" {
            return None;
        }
        ancestor = current.parent();
    }
    let invocation = invocation?;
    let callee = invocation.child_by_field_name("macro")?;
    if callee.kind() != "identifier"
        || callee.utf8_text(source).ok()?.trim_start_matches("r#") != "format"
    {
        return None;
    }
    let mut cursor = invocation.walk();
    let body = invocation
        .named_children(&mut cursor)
        .find(|node| node.kind() == "token_tree")?;
    let mut outer = node;
    while outer
        .parent()
        .is_some_and(|parent| parent.id() != body.id())
    {
        outer = outer.parent()?;
    }
    let mut start = body.start_byte();
    let mut end = body.end_byte();
    let mut cursor = body.walk();
    for child in body
        .children(&mut cursor)
        .filter(|child| child.kind() == ",")
    {
        if child.end_byte() <= outer.start_byte() {
            start = child.end_byte();
        }
        if child.start_byte() >= outer.end_byte() {
            end = child.start_byte();
            break;
        }
    }
    // 別の引数の block は影響しない。対象の引数では束縛・別の展開を作る構文を保留する。
    let mut cursor = body.walk();
    if body
        .children(&mut cursor)
        .filter(|child| start <= child.start_byte() && child.end_byte() <= end)
        .any(|child| {
            any_node(child, Children::All, |node| {
                matches!(
                    node.kind(),
                    "{" | "!" | "|" | "||" | "let" | "if" | "while" | "for" | "match"
                )
            })
        })
    {
        return None;
    }
    Some((invocation, callee))
}

/// 暗黙キャプチャを含む書式マクロの呼び出しと、その呼び出し名。別のマクロの token tree の
/// 中の呼び出しと、パスで書いたマクロ名は扱わない。
fn capture_macro<'t, 's>(
    tree: Node<'t>,
    source: &'s [u8],
) -> Option<(Node<'t>, Node<'t>, &'s str)> {
    let invocation = tree
        .parent()
        .filter(|node| node.kind() == "macro_invocation")?;
    let callee = invocation.child_by_field_name("macro")?;
    if callee.kind() != "identifier" {
        return None;
    }
    let text = callee.utf8_text(source).ok()?;
    let name = text.strip_prefix("r#").unwrap_or(text);
    crate::engine::refs::is_capture_format_macro(name).then_some((invocation, callee, name))
}

impl RustPathOwnerIndex {
    pub(in crate::engine::impact) fn format_local_value_owner(
        &self,
        node: Node<'_>,
        source: &[u8],
        name: &str,
        dir: &Path,
        ref_path: &str,
        project: &RustPathOwnerProjectProof,
    ) -> bool {
        if !self.local_value_names.contains(name) || !self.same_source(source) {
            return false;
        }
        let Some((invocation, callee)) = argument_macro(node, source) else {
            return false;
        };
        self.standard_macro_call(invocation, "format", source, dir, ref_path, project)
            && self.local_value_owner_beside(callee, source, name, Some(invocation.id()))
    }

    /// 書式の暗黙キャプチャが、参照ファイル直下の一意な値の宣言を指すか。キャプチャは呼び出し
    /// 位置の式の識別子と同じに解決されるので、呼び出し名のノードで同じ束縛の証明を使う。
    pub(in crate::engine::impact) fn format_capture_local_owner(
        &self,
        tree: Node<'_>,
        source: &[u8],
        name: &str,
        dir: &Path,
        ref_path: &str,
        project: &RustPathOwnerProjectProof,
    ) -> bool {
        if !self.local_value_names.contains(name) || !self.same_source(source) {
            return false;
        }
        let Some((invocation, callee, macro_name)) = capture_macro(tree, source) else {
            return false;
        };
        self.standard_macro_call(invocation, macro_name, source, dir, ref_path, project)
            && self.local_value_owner_beside(callee, source, name, Some(invocation.id()))
    }

    /// 書式の暗黙キャプチャが、直下の crate 起点の import の束縛を使うか。
    pub(in crate::engine::impact) fn format_capture_import_binding_safe(
        &self,
        tree: Node<'_>,
        source: &[u8],
        name: &str,
        dir: &Path,
        ref_path: &str,
        project: &RustPathOwnerProjectProof,
    ) -> bool {
        let Some((invocation, callee, macro_name)) = capture_macro(tree, source) else {
            return false;
        };
        self.standard_macro_call(invocation, macro_name, source, dir, ref_path, project)
            && self.import_binding_safe_beside(callee, source, name, Some(invocation.id()))
    }

    /// 標準のマクロの証明の土台 ([`macro_environment`])。`std`・`core`・`alloc` という名前の依存は標準の
    /// マクロの入口 (prelude) を差し替え得るので、package の manifest にあれば証明しない。`include!` が
    /// 木のどこかにあるときも使わない。参照ファイルごとに 1 度だけ作る。
    pub(super) fn standard_macro_base(
        &self,
        dir: &Path,
        ref_path: &str,
        project: &RustPathOwnerProjectProof,
    ) -> Option<&Environment> {
        self.format_environment
            .get_or_init(|| macro_environment(dir, ref_path, project, false))
            .as_ref()
    }

    /// `invocation` が標準の `macro_name!` を指すか。参照ファイルとその祖先、外側の block で
    /// マクロ名を import・定義で差し替えておらず、ソースの配置と依存の置き換えも無いことを
    /// 確かめる ([`Self::standard_macro_base`])。`#[macro_export]` は crate root の名前を
    /// 差し替えるので、属性の付いた同名の `macro_rules!` がプロジェクトのどこかにあれば
    /// 標準とみなさない。
    pub(in crate::engine::impact) fn standard_macro_call(
        &self,
        invocation: Node<'_>,
        macro_name: &str,
        source: &[u8],
        dir: &Path,
        ref_path: &str,
        project: &RustPathOwnerProjectProof,
    ) -> bool {
        let prove = || {
            if project.may_define_macro(macro_name) {
                return None;
            }
            let base = self.standard_macro_base(dir, ref_path, project)?;
            let mut combined = base.clone();
            let mut ancestor = invocation.parent();
            while let Some(scope) = ancestor {
                if scope.kind() == "block" {
                    // block の `use super::*;` は module の親の import を持ち込むので証明しない。
                    if has_parent_glob(scope) {
                        return None;
                    }
                    combined.merge(environment(scope, source, Some(invocation.id()), true)?);
                }
                ancestor = scope.parent();
            }
            combined.plain(macro_name).then_some(())
        };
        prove().is_some()
    }
}

/// 参照ファイルとその祖先のファイル (crate root まで) の、マクロの名前の環境。ソースの配置と依存の
/// 置き換えが無いことも確かめる。`separate` は、参照元が依存でつながらない別の package のライブラリにあると
/// 確かめた参照 ([`super::separate_package`]) に使う。中身を確かめた `include!` が木のどこかにあってもよく
/// (参照ファイルか祖先の直下にあれば環境を決めない)、バイナリなどの target を manifest に書いていてもよい。
/// index の写しでも決める。
pub(super) fn macro_environment(
    dir: &Path,
    ref_path: &str,
    project: &RustPathOwnerProjectProof,
    separate: bool,
) -> Option<Environment> {
    let placed = |file: &Path| {
        if separate {
            project.compiled_in_place(file)
        } else {
            project.allows_static_source_path(file)
        }
    };
    if !placed(Path::new(ref_path)) {
        return None;
    }
    if Path::new(ref_path)
        .parent()
        .and_then(Path::parent)
        .is_some_and(|parent| {
            parent.file_name().is_some_and(|name| name == "tests")
                && parent
                    .parent()
                    .is_some_and(|package| dir.join(package).join("Cargo.toml").is_file())
        })
    {
        return integration_macro_base(dir, Path::new(ref_path), project);
    }
    let (package, src, modules) = if separate {
        library_module_path(dir, Path::new(ref_path))?
    } else {
        source_module_path(dir, Path::new(ref_path))?
    };
    if separate && project.edition_2018_or_later(&package) != Some(true) {
        return None;
    }
    let sources_kept = if separate {
        project.keeps_dependency_sources(&package)
    } else {
        project
            .cargo_configs
            .keeps_dependency_sources(&dir.join(&package))
    };
    if !sources_kept {
        return None;
    }
    let manifest = read_input_text_file(&dir.join(&package).join("Cargo.toml"))?;
    let value = toml::from_str::<toml::Value>(&manifest).ok()?;
    if super::super::rust_std_origin::has_sysroot_dependency(&value, false) {
        return None;
    }
    let binary_root = src.join("main.rs");
    let default_binary = project.module_wiring_unchanged
        && value.get("bin").is_none()
        && value
            .get("package")?
            .get("autobins")
            .is_none_or(|setting| setting.as_bool() == Some(true));
    let (chain, roots) = enum_owner::ancestor_chain(dir, ref_path, &src, &modules, default_binary)
        .or_else(|| {
            separate
                .then(|| enum_owner::crate_root_chain(dir, &src, ref_path))
                .flatten()
        })?;
    let mut combined = Environment::default();
    // 親 module の import は子へ継承されないが、`use super::*;` は親の名前を
    // 持ち込む。参照ファイルから途切れずに持ち込まれる祖先の import は見える範囲に入れる。
    let mut visible = true;
    for (index, file) in chain.iter().chain(&roots).enumerate() {
        if !placed(file) {
            return None;
        }
        let source = read_input_file(&dir.join(file))?;
        let tree = parser::parse_source(&source, LangId::Rust).ok()?;
        let root = tree.root_node();
        if root.has_error() {
            return None;
        }
        // 属性・モジュール・マクロの定義や import が旧新で変われば根拠にしない。
        let binary_macro_root = default_binary && file == &binary_root;
        let environment = |root, bytes: &[u8]| {
            module_environment(root, bytes, file, project, visible, binary_macro_root)
        };
        let (mut local, glob) = environment(root, &source)?;
        if (glob || memchr::memmem::find(&source, b"serde").is_some())
            && let Some(old) = project.reexport_old_sources.get(file)
        {
            let old = old.as_deref()?;
            let tree = parser::parse_source(old, LangId::Rust).ok()?;
            let previous = tree.root_node();
            let (env, old_glob) = environment(previous, old)?;
            if old_glob != glob || has_parent_glob(previous) != has_parent_glob(root) {
                return None;
            }
            local.merge(env);
        }
        if glob {
            let cached = project
                .macro_glob_names
                .lock()
                .expect("macro glob cache poisoned")
                .get(file)
                .cloned();
            let names = cached.unwrap_or_else(|| {
                let names = local_glob_names(file, root, &source, project).map(Arc::new);
                project
                    .macro_glob_names
                    .lock()
                    .expect("macro glob cache poisoned")
                    .insert(file.to_owned(), names.clone());
                names
            })?;
            local.imports.extend(names.iter().cloned());
        }
        combined.merge(local);
        // crate root は module の連鎖の最上位の親。root どうしは持ち込まない。
        if index < chain.len() {
            visible = visible && has_parent_glob(root);
        }
    }
    // マクロ名ごとの判定は外側の block を合わせてから行う (`plain` は要素を
    // 足すほど偽に寄るので、先に絞っても結果は変わらない)。
    Some(combined)
}

pub(super) struct StockExpressions {
    old: bool,
    modules: std::cell::OnceCell<Option<(Environment, bool)>>,
    text_scopes: HashMap<usize, bool>,
}

impl StockExpressions {
    pub(super) fn new(old: bool) -> Self {
        Self {
            old,
            modules: Default::default(),
            text_scopes: HashMap::new(),
        }
    }

    pub(super) fn proves(
        &mut self,
        node: Node<'_>,
        source: &[u8],
        dir: &Path,
        ref_path: &str,
        project: &RustPathOwnerProjectProof,
        relocated: &[PathBuf],
    ) -> bool {
        let mut prove = || {
            // 旧側の標準の include_str! が直接 let の値であれば、その文字列は
            // #[doc] の属性にはならない。未知のマクロへの引数やトークンは証拠にしない。
            let data = self.old && node.kind() == "macro_invocation";
            let mut invocation = node;
            let data_block = if data {
                let binding = node.parent()?;
                if binding.kind() != "let_declaration"
                    || binding.child_by_field_name("value")? != node
                {
                    return None;
                }
                Some(
                    binding
                        .parent()
                        .filter(|block| block.kind() == "block")?
                        .id(),
                )
            } else {
                loop {
                    invocation = invocation.parent()?;
                    match invocation.kind() {
                        "macro_invocation" => break,
                        "token_tree" => continue,
                        _ => return None,
                    }
                }
                None
            };
            let callee = invocation.child_by_field_name("macro")?;
            let macro_name = callee
                .utf8_text(source)
                .ok()?
                .strip_prefix("r#")
                .unwrap_or(callee.utf8_text(source).ok()?);
            if callee.kind() != "identifier"
                || (data && macro_name != "include_str")
                || (!data
                    && !matches!(
                        macro_name,
                        "assert"
                            | "assert_eq"
                            | "assert_ne"
                            | "debug_assert"
                            | "debug_assert_eq"
                            | "debug_assert_ne"
                            | "matches"
                            | "format"
                    ))
            {
                return None;
            }
            let mut cursor = invocation.walk();
            let body = invocation
                .named_children(&mut cursor)
                .find(|node| node.kind() == "token_tree")?;
            if any_node(body, Children::All, |node| {
                node.kind() == "!"
                    && sibling(node, true).is_some_and(|node| node.kind() == "identifier")
                    && sibling(node, false).is_some_and(|node| node.kind() == "token_tree")
            }) {
                return None;
            }
            let (base, root_visible) = self
                .modules
                .get_or_init(|| {
                    stock_module_environment(source, dir, ref_path, project, relocated, self.old)
                })
                .as_ref()?;
            let check = || {
                if data
                    && (!project.std_project.allows(dir.join(ref_path).to_str()?)
                        || *root_visible && project.may_define_macro(macro_name))
                {
                    return None;
                }
                let mut combined = base.clone();
                let mut ancestor = invocation.parent();
                while let Some(scope) = ancestor {
                    if scope.kind() == "block"
                        || scope.kind() == "declaration_list"
                            && scope
                                .parent()
                                .is_some_and(|parent| parent.kind() == "mod_item")
                    {
                        combined.merge(environment(scope, source, Some(invocation.id()), true)?);
                    }
                    ancestor = scope.parent();
                }
                combined.plain(macro_name).then_some(())
            };
            if let Some(block) = data_block {
                // let の値はスコープ直下の文マクロにならない。environment は同じ
                // ブロック内の macro_rules! を宣言位置によらず全て照合する。
                self.text_scopes
                    .entry(block)
                    .or_insert_with(|| check().is_some())
                    .then_some(())
            } else {
                check()
            }
        };
        prove().is_some()
    }
}

pub(super) fn stock_module_environment(
    source: &[u8],
    dir: &Path,
    ref_path: &str,
    project: &RustPathOwnerProjectProof,
    relocated: &[PathBuf],
    old: bool,
) -> Option<(Environment, bool)> {
    let (package, _, _) = source_module_path(dir, Path::new(ref_path))?;
    // 配置走査と同じく、木の中の設定は snapshot、木の外は元の checkout で確かめる。
    if !project.layout_cargo_settings_known() {
        return None;
    }
    let manifest = read_input_text_file(&dir.join(&package).join("Cargo.toml"))?;
    let value = toml::from_str::<toml::Value>(&manifest).ok()?;
    if super::super::rust_std_origin::has_sysroot_dependency(&value, false) {
        return None;
    }
    let mut combined = Environment::default();
    let mut root_visible = false;
    for file in enum_owner::ancestor_files(dir, ref_path)? {
        let canonical = dir.join(&file).canonicalize().ok()?;
        if relocated.iter().any(|path| canonical.starts_with(path)) {
            return None;
        }
        let current;
        let bytes = if let Some(previous) = old
            .then(|| project.reexport_old_sources.get(&file))
            .flatten()
        {
            previous.as_deref()?
        } else {
            current = read_input_file(&dir.join(&file))?;
            &current
        };
        if file == Path::new(ref_path) && bytes != source {
            return None;
        }
        let tree = parser::parse_source(bytes, LangId::Rust).ok()?;
        if tree.root_node().has_error() {
            return None;
        }
        // 別ファイルの macro_export が crate root や親 glob を通じて見える場合は、
        // 通常のマクロ所有元の証明が必要。
        if file == Path::new(ref_path) {
            root_visible = matches!(file.file_name()?.to_str()?, "lib.rs" | "main.rs")
                || has_parent_glob(tree.root_node());
        }
        combined.merge(environment(tree.root_node(), bytes, None, true)?);
    }
    Some((combined, root_visible))
}
