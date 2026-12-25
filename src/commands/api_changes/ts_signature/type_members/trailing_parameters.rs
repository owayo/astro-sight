//! 既定値付き型引数または optional メンバーの追加について、宣言と利用の両方を検査する。

use super::super::installed_types::JavaScriptScan;
use super::super::module_targets::ModuleTarget;
use super::super::removed_params::{
    InventoryView, OptionalRemovalCache, UseRule, checked_nodes, dynamic_execution_entry,
    imports_only_unrelated_names, object_properties_match, unique_function_declaration,
};
use super::super::repository_audit::{PackageBoundary, is_declaration_file};
use super::*;
use crate::commands::api_changes::ref_index::escaped_identifier;
use crate::commands::api_changes::ts_required_members::{
    TypeAtom, body_rebinds_or_queries, complete_return_values, only_named_child, simple_type,
};
use crate::commands::dead_code_default_liveness::static_specifier;
use crate::engine::js_scope::{Namespace, resolve_binding_scope};
use crate::engine::node_index::NodeRef;
use crate::git_support::normalize_workspace_separators;

struct Delta {
    old_arity: usize,
    required: usize,
    retained: HashSet<String>,
    added_members: Option<HashSet<String>>,
    literal_producers_only: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ValueRole {
    Binding,
    Factory,
    Reader,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Consumer {
    role: ValueRole,
    path: String,
    name: String,
    line: usize,
    column: usize,
}

pub(crate) fn detect_trailing_default_type_params_compatible_mod(
    index: &ApiRefIndex,
    site: &CompatibleModSite<'_>,
    sources: &mut SignatureSourceCache<'_>,
    cache: &mut OptionalRemovalCache,
    diff_files: &[crate::models::impact::DiffFile],
) -> Option<CompatibleApiModification> {
    let lang = site.lang_in(TS_ONLY_LANGS)?;
    if !matches!(site.kind, "type" | "trait" | "interface") || site.old_path != site.new_path {
        return None;
    }
    let src = sources.get(site)?;
    // 公開用の投影と在庫を同じ宣言で比較できない場合は証明しない。
    if src.original_old() != src.old.as_slice() || src.original_new() != src.new.as_ref() {
        return None;
    }
    let pair = src.js_pair(lang)?;
    let delta = classify(pair.old_tree(), pair.new_tree(), site.name)?;
    let expected = src.original_new().to_vec();
    if !super::super::compatible_dependencies_unchanged(
        site,
        sources,
        cache,
        diff_files,
        "trailing_default_type_params",
        None,
    ) {
        return None;
    }
    prove_repository_uses(index, site, cache, &expected, &delta)?;
    Some(site.compatible("trailing_default_type_params"))
}

pub(super) fn prove_optional_member_uses(
    index: &ApiRefIndex,
    site: &CompatibleModSite<'_>,
    cache: &mut OptionalRemovalCache,
    expected: &[u8],
    retained: HashSet<String>,
    added: HashSet<String>,
    literal_producers_only: bool,
) -> Option<()> {
    if added.iter().any(|name| {
        crate::commands::api_changes::ts_required_members::INHERITED_NAMES.contains(&name.as_str())
    }) {
        return None;
    }
    let delta = Delta {
        retained,
        old_arity: 0,
        required: 0,
        added_members: Some(added),
        literal_producers_only,
    };
    prove_repository_uses(index, site, cache, expected, &delta)
}

fn prove_repository_uses(
    index: &ApiRefIndex,
    site: &CompatibleModSite<'_>,
    cache: &mut OptionalRemovalCache,
    expected: &[u8],
    delta: &Delta,
) -> Option<()> {
    let refs = index.complete_refs_for(site.name)?;
    let (inventory, evidence) = cache.inventory(site.dir, site.name, site.new_path)?;
    if !inventory.has_source(site.new_path, expected)
        || !evidence.repository.as_ref()?.jsx_standard()
    {
        return None;
    }
    // JS の JSDoc は、値を受けた束縛や値を読む関数の名前も型の名前も書かずに、モジュールの型から
    // キーの集合を観測できる (`typeof import("./m")` と `M[keyof M]`、`Parameters<M[keyof M]>`)。
    // どのモジュールを読むかは確かめずに、JSDoc に import があれば証明しない。
    if evidence.jsdoc_imports() {
        return None;
    }
    // object リテラルの見かけのプロパティ (大域の `Object` のメンバー) も、足したキーと照合される。
    // リポジトリの宣言はここで、インストールした型定義は最後に確かめる。
    if delta.added_members.is_some() && evidence.declares_global("Object") {
        return None;
    }
    let (consumers, array_annotations) =
        prove_uses(refs, &inventory, evidence.relaxation(), site, delta)?;
    // 配列の型の大域の宣言は、配列リテラルの要素と型注釈の要素の型の照合を変え得る。読み込まれる
    // 型定義と、プログラムに入るファイルの全体を確かめる手段がまだ無いので、解析するディレクトリ
    // だけで閉じた TypeScript のプロジェクトに限る: 依存とコンパイラ同梱でない lib が無く、
    // package.json が入口 (`types`・`exports` など) で相対の解決先を変えず、`node_modules` と
    // 祖先の設定が無く、ソースが TS 系だけで外を指す指定を持たない (JS が無ければ、JSDoc の
    // `typeof import("…")` も型検査されない)。
    if array_annotations
        && (["Array", "ReadonlyArray"]
            .iter()
            .any(|name| evidence.declares_global(name))
            || !evidence.closed_typescript_sources()
            || !evidence.relaxation().is_some_and(|packages| {
                packages.bundled_utility_types && packages.consumers_are_local()
            }))
    {
        return None;
    }
    if array_annotations
        && !(cache.installed_packages_absent(site.dir)
            && cache.project_configs_absent_above(site.dir))
    {
        return None;
    }
    let names = |role| {
        consumers
            .iter()
            .filter(|consumer| consumer.role == role)
            .map(|consumer| consumer.name.as_str())
            .collect::<HashSet<_>>()
    };
    let factories = names(ValueRole::Factory);
    let readers = names(ValueRole::Reader);
    for consumer in &consumers {
        let (inventory, evidence) = cache.inventory(site.dir, &consumer.name, &consumer.path)?;
        let partners = match consumer.role {
            ValueRole::Factory => Some(&readers),
            ValueRole::Reader => Some(&factories),
            ValueRole::Binding => None,
        }
        .filter(|names| !names.is_empty());
        if prove_consumer_uses(
            consumer,
            &inventory,
            evidence.relaxation(),
            partners,
            delta.added_members.is_some(),
        )? {
            // 両端の全出現を同じ名前解決で確認する。対になる呼び出しの引数は別途検査済み。
            super::super::removed_params::prove_repository_uses(
                &[],
                &inventory,
                evidence.relaxation(),
                &consumer.path,
                &consumer.name,
                UseRule::DirectCalls,
            )?;
        }
    }
    // インストールした型定義 (`node_modules`) が大域の `Object` に足すメンバーとも、足したキーが
    // 重ならないこと (Issue #731)。node_modules の bare の指定子は、どれも registry の依存を指し、
    // `paths`・`baseUrl`・ワークスペースでリポジトリのモジュールに解決されないこと (依存がリポジトリの型を
    // 拡張・継承すれば、足したキーで壊れ得る)。`preserveSymlinks` では link の先のファイルの相対の
    // 指定子を link の位置から解き、`node_modules/@types` でない `typeRoots` はリポジトリの中のパッケージ
    // を解決先にし得るので、走査で確かめた範囲を頼れない。`node_modules` を読むので、ほかの条件を
    // 確かめた後に回す。
    if let Some(added) = &delta.added_members {
        // escape で綴った名前は、TypeScript が照合する名前と文字列では比べられない。
        if added.iter().any(|name| name.contains('\\')) {
            return None;
        }
        let javascript = {
            let packages = cache
                .inventory(site.dir, site.name, site.new_path)?
                .1
                .relaxation()?;
            if packages.preserve_symlinks || packages.custom_type_roots {
                return None;
            }
            match (packages.allow_js, packages.node_module_js) {
                (false, _) => JavaScriptScan::Off,
                (true, false) => JavaScriptScan::OutsideNodeModules,
                (true, true) => JavaScriptScan::Everywhere,
            }
        };
        let installed = cache.installed_type_facts(site.dir, javascript)?;
        if added
            .iter()
            .any(|name| installed.object_members.contains(name))
        {
            return None;
        }
        if !installed.bare_specifiers.is_empty() {
            let (_, evidence) = cache.inventory(site.dir, site.name, site.new_path)?;
            if !evidence
                .relaxation()?
                .all_registry_dependencies(installed.bare_specifiers.iter().map(String::as_str))
            {
                return None;
            }
        }
    }
    Some(())
}

fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .collect()
}

fn parameters(decl: Node<'_>) -> Option<Vec<Node<'_>>> {
    let Some(parameters) = decl.child_by_field_name("type_parameters") else {
        return Some(Vec::new());
    };
    let nodes = children(parameters);
    nodes
        .iter()
        .all(|node| node.kind() == "type_parameter")
        .then_some(nodes)
}

fn text<'source>(node: Node<'_>, source: &'source [u8]) -> Option<&'source str> {
    let text = node.utf8_text(source).ok()?;
    (!text.contains('\\')).then_some(text)
}

fn classify(old_tree: JsTree<'_>, new_tree: JsTree<'_>, name: &str) -> Option<Delta> {
    let (old_source, new_source) = (old_tree.source, new_tree.source);
    if old_tree.root.has_error() || new_tree.root.has_error() {
        return None;
    }
    let (old, old_outer) = unique_type_declaration(old_tree, name)?;
    let (new, new_outer) = unique_type_declaration(new_tree, name)?;
    if old.kind() != new.kind() || new_outer.kind() != "export_statement" {
        return None;
    }
    let old_name = old.child_by_field_name("name")?;
    // 再帰的なメンバーの型も変わる場合は、字面の一致だけで旧メンバーを証明しない。
    if checked_nodes(old)?.iter().any(|node| {
        node.id() != old_name.id()
            && node.kind() == "type_identifier"
            && text(*node, old_source) == Some(name)
    }) {
        return None;
    }
    let (old_body, new_body) = (type_member_body(old)?, type_member_body(new)?);
    let (old_params, new_params) = (parameters(old)?, parameters(new)?);
    if new_params.len() <= old_params.len() {
        return None;
    }
    for (old, new) in old_params.iter().zip(&new_params) {
        if normalized_node(*old, old_source)? != normalized_node(*new, new_source)? {
            return None;
        }
    }
    let old_header = old.child_by_field_name("type_parameters");
    let new_header = new.child_by_field_name("type_parameters")?;
    if normalized_range(
        old_outer,
        old_source,
        old_outer.start_byte(),
        old_header.map_or(old_body.start_byte(), |params| params.start_byte()),
    )? != normalized_range(
        new_outer,
        new_source,
        new_outer.start_byte(),
        new_header.start_byte(),
    )? || normalized_range(
        old_outer,
        old_source,
        old_header.map_or(old_body.start_byte(), |params| params.end_byte()),
        old_body.start_byte(),
    )? != normalized_range(
        new_outer,
        new_source,
        new_header.end_byte(),
        new_body.start_byte(),
    )? || normalized_suffix(old_outer, old_body, old_source)?
        != normalized_suffix(new_outer, new_body, new_source)?
        || children(new)
            .iter()
            .any(|node| node.kind() == "extends_type_clause")
    {
        return None;
    }
    let mut names = HashSet::new();
    for parameter in &new_params {
        if !names.insert(text(parameter.child_by_field_name("name")?, new_source)?.to_owned()) {
            return None;
        }
    }
    let mut defaults = HashMap::new();
    for parameter in &new_params[old_params.len()..] {
        let name = text(parameter.child_by_field_name("name")?, new_source)?.to_owned();
        let parts = children(*parameter);
        if parts.len() != 2 || parameter.child_by_field_name("constraint").is_some() {
            return None;
        }
        let mut cursor = parameter.walk();
        if parameter
            .children(&mut cursor)
            .any(|child| matches!(child.kind(), "in" | "out" | "const"))
        {
            return None;
        }
        let default = parameter.child_by_field_name("value")?;
        let values = children(default);
        let [value] = values.as_slice() else {
            return None;
        };
        let ty = simple_type(*value, new_source)?;
        // 追加した名前が従来の型・制約を隠す場合は、字面が同じでも契約が変わる。
        if checked_nodes(old)?.iter().any(|node| {
            node.kind() == "type_identifier" && text(*node, old_source) == Some(name.as_str())
        }) {
            return None;
        }
        defaults.insert(name, ty);
    }
    let (old_members, new_members) = (
        normalized_members(old_body, old_source)?,
        normalized_members(new_body, new_source)?,
    );
    optional_superset(
        old_members.clone(),
        new_members.clone(),
        old_source,
        new_source,
    )?;
    let mut retained = HashSet::new();
    for (_, member) in &old_members {
        let name = member_name(*member, old_source).flatten()?;
        if member.kind() != "property_signature" || !retained.insert(name) {
            return None;
        }
    }
    for (signature, member) in &new_members {
        if old_members.iter().any(|(old, _)| old == signature) {
            continue;
        }
        if member.kind() != "property_signature" || !ts_property_signature_is_optional(*member) {
            return None;
        }
        let annotation = member.child_by_field_name("type")?;
        let annotation_types = children(annotation);
        let [ty] = annotation_types.as_slice() else {
            return None;
        };
        let ty = if ty.kind() == "type_identifier" {
            defaults.get(text(*ty, new_source)?)?.clone()
        } else {
            simple_type(*ty, new_source)?
        };
        // 外部から渡す既存の構造的な値にも、新しい optional property の制約を増やさない。
        if !ty
            .iter()
            .any(|atom| matches!(atom, TypeAtom::Unknown | TypeAtom::Any))
        {
            return None;
        }
    }
    let required = old_params
        .iter()
        .filter(|parameter| parameter.child_by_field_name("value").is_none())
        .count();
    Some(Delta {
        old_arity: old_params.len(),
        added_members: None,
        literal_producers_only: false,
        required,
        retained,
    })
}

/// Tree-sitter は型の import も call_expression として返す。`import(…)` の呼び出し `call` を配列要素の
/// 型としてだけ使い、参照先が別のファイルに一意に解決できる場合は、そのモジュールの実行時の利用を
/// 増やさない。
fn check_module_call(
    call: Node<'_>,
    source: &[u8],
    path: &str,
    inventory: &InventoryView<'_>,
    target: &str,
    allow_type_import: bool,
) -> Option<()> {
    if !allow_type_import {
        return None;
    }
    let member = call.parent()?;
    if member.kind() != "member_expression"
        || member.child_by_field_name("object")? != call
        || member.child_by_field_name("property")?.kind() != "property_identifier"
        || member.parent()?.kind() != "array_type"
    {
        return None;
    }
    let args = children(call.child_by_field_name("arguments")?);
    let [specifier] = args.as_slice() else {
        return None;
    };
    (specifier.kind() == "string"
        && inventory.module_target(path, *specifier, source).file()? != target)
        .then_some(())
}

/// 通常の行コメントにある名前は参照ではない。指示やブロックコメントは従来どおり調べる。
fn comment_holds_references(comment: &str) -> bool {
    comment.strip_prefix("//").is_none_or(|line| {
        let tag = line.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        line.starts_with('/') || tag.starts_with(['@', '#']) || line.contains("@internal")
    })
}

/// ファイルの構文のうち、型とその値の利用の証明が対象の名前に依らずに調べるもの。対象ごとに在庫の
/// 全ファイルを調べ直さないよう、ファイルごとに 1 度だけ求める。
pub(in crate::commands::api_changes) struct ModuleSyntax {
    /// 依存を閉じられない構文と、エスケープで名前を隠し得る綴りが無い。
    closed: bool,
    /// 綴りを読めない識別子がある。
    unreadable: bool,
    /// import 文か export 文がある。
    module: bool,
    /// 名前を参照し得るコメントの範囲。
    comments: Vec<std::ops::Range<usize>>,
    /// 静的な文字列の値。
    strings: HashSet<String>,
    /// `import(…)` と、指定子を持つ import 文・export 文。
    modules: Vec<NodeRef>,
}

impl ModuleSyntax {
    /// 上限の内で読み切れなければ None。
    pub(in crate::commands::api_changes) fn collect(root: Node<'_>, source: &[u8]) -> Option<Self> {
        let mut syntax = Self {
            closed: true,
            unreadable: false,
            module: false,
            comments: Vec::new(),
            strings: HashSet::new(),
            modules: Vec::new(),
        };
        for node in checked_nodes(root)? {
            syntax.closed &=
                !escaped_identifier(node, source) && !dynamic_execution_entry(node, source);
            match node.kind() {
                "ambient_declaration"
                | "internal_module"
                | "module"
                | "import_alias"
                | "import_require_clause"
                | "meta_property" => syntax.closed = false,
                "comment" => {
                    if let Ok(comment) = node.utf8_text(source)
                        && comment_holds_references(comment)
                    {
                        syntax.closed &= !comment.contains("\\u");
                        syntax.comments.push(node.byte_range());
                    }
                }
                "string" | "template_string" => {
                    if let Some(value) = static_specifier(node, source) {
                        syntax.closed &= !value.contains('\\');
                        syntax.strings.insert(value.to_owned());
                    }
                }
                "call_expression" => match node.child_by_field_name("function") {
                    Some(function) if function.kind() == "import" => {
                        syntax.modules.push(NodeRef::new(node));
                    }
                    Some(function) => syntax.closed &= text(function, source) != Some("require"),
                    None => syntax.closed = false,
                },
                "import_statement" | "export_statement" => {
                    syntax.module = true;
                    if node.child_by_field_name("source").is_some() {
                        syntax.modules.push(NodeRef::new(node));
                    }
                }
                _ => {}
            }
            syntax.unreadable |= is_name(node) && text(node, source).is_none();
        }
        Some(syntax)
    }

    /// 依存を閉じられ、コメントと文字列が `name` を参照しないか。
    fn allows(&self, source: &[u8], name: &str) -> bool {
        self.closed
            && !self.strings.contains(name)
            && !self.comments.iter().any(|range| {
                std::str::from_utf8(&source[range.clone()])
                    .is_ok_and(|comment| comment.contains(name))
            })
    }
}

/// 対象の名前と照合する識別子の種類。
fn is_name(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "identifier" | "type_identifier" | "property_identifier" | "shorthand_property_identifier"
    )
}

/// 全ての参照を証明できたら、値を受ける箇所と、配列の型注釈の要素として使ったかを返す。
fn prove_uses(
    refs: &[crate::models::reference::SymbolReference],
    inventory: &InventoryView<'_>,
    packages: Option<&PackageBoundary>,
    site: &CompatibleModSite<'_>,
    delta: &Delta,
) -> Option<(Vec<Consumer>, bool)> {
    let mut positions = HashSet::new();
    let mut uses = 0;
    let mut consumers = Vec::new();
    let mut array_annotations = false;
    for (path, tree, lang) in inventory.trees() {
        uses += prove_file(
            path,
            tree,
            lang,
            inventory,
            packages,
            site,
            delta,
            &mut positions,
            &mut consumers,
            &mut array_annotations,
        )?;
    }
    if (uses == 0 && delta.added_members.is_none())
        || refs.iter().any(|reference| {
            !positions.contains(&(
                normalize_workspace_separators(&reference.path),
                reference.line,
                reference.column,
            ))
        })
    {
        return None;
    }
    consumers.sort();
    consumers.dedup();
    Some((consumers, array_annotations))
}

#[allow(clippy::too_many_arguments)]
fn prove_file(
    path: &str,
    tree: JsTree<'_>,
    lang: crate::language::LangId,
    inventory: &InventoryView<'_>,
    packages: Option<&PackageBoundary>,
    site: &CompatibleModSite<'_>,
    delta: &Delta,
    positions: &mut HashSet<(String, usize, usize)>,
    consumers: &mut Vec<Consumer>,
    array_annotations: &mut bool,
) -> Option<usize> {
    let JsTree { root, source, .. } = tree;
    let syntax = tree.module_syntax()?;
    if syntax.unreadable || !syntax.allows(source, site.name) {
        return None;
    }
    let declaration = if path == site.new_path {
        Some(unique_type_declaration(tree, site.name)?.0)
    } else {
        None
    };
    if delta.added_members.is_some()
        && declaration
            .is_some_and(|decl| any_node(decl, Children::Named, |node| node.kind() == "this_type"))
    {
        return None;
    }
    let mut imported = HashSet::new();
    let mut local_names = HashSet::new();
    let mut import_statements = HashSet::new();
    for module in &syntax.modules {
        let node = module.resolve(root)?;
        match node.kind() {
            "call_expression" => check_module_call(
                node,
                source,
                path,
                inventory,
                site.new_path,
                delta.added_members.is_some(),
            )?,
            "import_statement" | "export_statement" => {
                let Some(specifier) = node.child_by_field_name("source") else {
                    continue;
                };
                let resolved = inventory.module_target(path, specifier, source);
                let accepted = match &resolved {
                    ModuleTarget::File(_) => true,
                    // ディレクトリの package.json の入口などで、名前を書かずに対象や値を作る箇所の
                    // モジュールを読み得る (Issue #733)。
                    ModuleTarget::Unverified => false,
                    ModuleTarget::NotRelative => {
                        node.kind() == "import_statement"
                            && imports_only_unrelated_names(node, source, site.name)
                            && static_specifier(specifier, source).is_some_and(|name| {
                                packages
                                    .is_some_and(|packages| packages.is_registry_dependency(name))
                            })
                    }
                };
                if !accepted {
                    return None;
                }
                if resolved.file() != Some(site.new_path) {
                    continue;
                }
                if node.kind() != "import_statement" {
                    return None;
                }
                let clause = children(node)
                    .into_iter()
                    .find(|child| child.kind() == "import_clause")?;
                let clause_parts = children(clause);
                let [named] = clause_parts.as_slice() else {
                    return None;
                };
                if named.kind() != "named_imports" {
                    return None;
                }
                for spec in children(*named) {
                    if spec.kind() != "import_specifier"
                        || (delta.added_members.is_none()
                            && spec.child_by_field_name("alias").is_some())
                    {
                        return None;
                    }
                    let imported_name = spec.child_by_field_name("name")?;
                    if text(imported_name, source)? == site.name {
                        imported.insert(imported_name.id());
                        if let Some(alias) = spec.child_by_field_name("alias") {
                            local_names.insert(text(alias, source)?);
                            imported.insert(alias.id());
                        } else {
                            local_names.insert(site.name);
                        }
                        import_statements.insert(node.id());
                        import_statements.insert(spec.id());
                    }
                }
            }
            _ => {}
        }
    }
    // 別名で import した元の綴りが、このモジュール自身の型に束縛されることがある。
    let independent = delta.added_members.is_some()
        && declaration.is_none()
        && !local_names.contains(site.name)
        && syntax.module
        && unique_type_declaration(tree, site.name).is_some();
    if !independent {
        local_names.insert(site.name);
    }
    let bindings: Vec<_> = local_names
        .iter()
        .flat_map(|name| tree.bindings_named(name))
        .filter(|binding| binding.kind() != "generic_type")
        .collect();
    if let Some(declaration) = declaration {
        if bindings
            .iter()
            .any(|binding| binding.id() != declaration.id())
        {
            return None;
        }
    } else if bindings
        .iter()
        .any(|binding| !import_statements.contains(&binding.id()))
    {
        return None;
    }
    for node in tree.identifiers_named(site.name) {
        if is_name(node) {
            let point = node.start_position();
            positions.insert((path.to_owned(), point.row, point.column));
        }
    }
    let mut uses = 0;
    for node in local_names
        .iter()
        .flat_map(|name| tree.identifiers_named(name))
        .filter(|node| is_name(*node))
    {
        if declaration.is_some_and(|declaration| {
            if delta.added_members.is_some() {
                declaration
                    .child_by_field_name("name")
                    .is_some_and(|name| name.id() == node.id())
            } else {
                node.start_byte() >= declaration.start_byte()
                    && node.end_byte() <= declaration.end_byte()
            }
        }) || imported.contains(&node.id())
        {
            continue;
        }
        // 宣言ファイルの値・関数の本体は `skipLibCheck` で型検査されず、`export as namespace` の
        // 大域から名前を書かずに読まれ得るので、値を作る箇所にも読む箇所にも数えない。
        if !TS_ONLY_LANGS.contains(&lang)
            || (path != site.new_path && imported.is_empty())
            || node.kind() != "type_identifier"
            || is_declaration_file(&path.to_ascii_lowercase())
        {
            return None;
        }
        let mut ty = node;
        let mut arity = 0;
        if let Some(parent) = node
            .parent()
            .filter(|parent| parent.kind() == "generic_type")
        {
            if parent.child_by_field_name("name")?.id() != node.id() {
                return None;
            }
            let args = children(parent.child_by_field_name("type_arguments")?);
            for &argument in &args {
                simple_type(argument, source)?;
            }
            arity = args.len();
            ty = parent;
        }
        if arity < delta.required || arity > delta.old_arity {
            return None;
        }
        // 配列の型注釈の要素の型なら、配列の型の全体を注釈の中身として扱う。
        let array = delta
            .added_members
            .is_some()
            .then(|| array_type_around(ty, tree))
            .flatten();
        if let Some(array) = array {
            ty = array;
            *array_annotations = true;
        }
        let parent = ty.parent()?;
        let nullable = parent.kind() == "union_type";
        let annotation = if nullable {
            let arms = children(parent);
            let [a, b] = arms.as_slice() else { return None };
            let other = if *a == ty {
                *b
            } else if *b == ty {
                *a
            } else {
                return None;
            };
            if other.kind() != "literal_type" || only_named_child(other)?.kind() != "null" {
                return None;
            }
            parent.parent()?
        } else {
            parent
        };
        if annotation.kind() != "type_annotation" || children(annotation).len() != 1 {
            return None;
        }
        let owner = annotation.parent()?;
        if (nullable && owner.kind() != "function_declaration")
            || (array.is_some() && owner.kind() != "variable_declarator")
        {
            return None;
        }
        let mut role = ValueRole::Binding;
        let (name, point) = match owner.kind() {
            "function_declaration" if owner.child_by_field_name("return_type")? == annotation => {
                let added = delta.added_members.as_ref()?;
                let binding = owner.child_by_field_name("name")?;
                let name = text(binding, source)?;
                if unique_function_declaration(tree, name)?.0 != owner {
                    return None;
                }
                if nullable {
                    let body = owner.child_by_field_name("body")?;
                    if owner
                        .children(&mut owner.walk())
                        .any(|n| n.kind() == "async")
                    {
                        return None;
                    }
                    prove_nullable_returns(body, source, added, delta)?;
                } else {
                    if !compatible_object(
                        single_return(owner)?,
                        source,
                        added,
                        &delta.retained,
                        delta.literal_producers_only,
                    ) {
                        return None;
                    }
                    role = ValueRole::Factory;
                }
                (name.to_owned(), binding.start_position())
            }
            "required_parameter"
                if owner.child_by_field_name("type")? == annotation
                    && owner.child_by_field_name("value").is_none() =>
            {
                if delta.added_members.is_some() && children(owner.parent()?).len() == 1 {
                    role = ValueRole::Reader;
                }
                prove_consumer(owner, tree, delta)?
            }
            "variable_declarator" if owner.child_by_field_name("type")? == annotation => {
                let added = delta.added_members.as_ref()?;
                let binding = owner.child_by_field_name("name")?;
                let declaration = owner.parent()?;
                let value = owner.child_by_field_name("value")?;
                // 配列の型注釈では、配列リテラルの要素をそれぞれ値を作る object リテラルとして確かめる。
                // spread や変数の要素は、足したキーを別の型で持ち得るので証明しない。
                let objects = if array.is_some() {
                    if value.kind() != "array" || array_has_holes(value) {
                        return None;
                    }
                    children(value)
                } else {
                    vec![value]
                };
                if binding.kind() != "identifier"
                    || declaration.kind() != "lexical_declaration"
                    || declaration.child_by_field_name("kind")?.kind() != "const"
                    || !objects.iter().all(|object| {
                        compatible_object(
                            *object,
                            source,
                            added,
                            &delta.retained,
                            delta.literal_producers_only,
                        )
                    })
                {
                    return None;
                }
                (text(binding, source)?.to_owned(), binding.start_position())
            }
            _ => return None,
        };
        consumers.push(Consumer {
            role,
            path: path.to_owned(),
            name,
            line: point.row,
            column: point.column,
        });
        uses += 1;
    }
    Some(uses)
}

fn prove_consumer(
    parameter: Node<'_>,
    tree: JsTree<'_>,
    delta: &Delta,
) -> Option<(String, tree_sitter::Point)> {
    let JsTree { root, source, .. } = tree;
    let pattern = parameter.child_by_field_name("pattern")?;
    if pattern.kind() != "identifier" {
        return None;
    }
    let name = text(pattern, source)?;
    let function = parameter.parent()?.parent()?;
    if function.child_by_field_name("type_parameters").is_some() {
        return None;
    }
    let body = function.child_by_field_name("body")?;
    let (statement, function_name_node) = match function.kind() {
        "function_declaration" => (function, function.child_by_field_name("name")?),
        "arrow_function" if delta.added_members.is_some() => {
            // 型注釈を持たないトップレベル const が、引数の既存キーを直接返す場合。
            let binding = function.parent()?;
            let declaration = binding.parent()?;
            let variable = binding.child_by_field_name("name")?;
            if binding.kind() != "variable_declarator"
                || binding.child_by_field_name("value")? != function
                || binding.child_by_field_name("type").is_some()
                || variable.kind() != "identifier"
                || declaration.kind() != "lexical_declaration"
                || declaration.child_by_field_name("kind")?.kind() != "const"
                || children(parameter.parent()?).as_slice() != [parameter]
                || body.kind() != "member_expression"
                || text(body.child_by_field_name("object")?, source)? != name
            {
                return None;
            }
            (declaration, variable)
        }
        _ => return None,
    };
    let parent = statement.parent()?;
    if parent.id() != root.id()
        && !(parent.kind() == "export_statement" && parent.parent()?.id() == root.id())
    {
        return None;
    }
    let function_name = text(function_name_node, source)?;
    if tree.bindings_named(function_name).len() != 1 {
        return None;
    }
    if let Some(return_type) = function.child_by_field_name("return_type") {
        let return_types = children(return_type);
        let [return_type] = return_types.as_slice() else {
            return None;
        };
        simple_type(*return_type, source)?;
    } else {
        // 戻り値の型注釈がなければ、既存プロパティをそのまま返す場合だけを扱う。
        let expression = if function.kind() == "arrow_function" {
            body
        } else {
            single_return(function)?
        };
        if delta.added_members.is_none()
            || expression.kind() != "member_expression"
            || text(expression.child_by_field_name("object")?, source)? != name
        {
            return None;
        }
    }
    if body_rebinds_or_queries(body, source, name, None) {
        return None;
    }
    let mut reads = 0;
    for node in checked_nodes(body)? {
        if !matches!(node.kind(), "identifier" | "shorthand_property_identifier")
            || text(node, source) != Some(name)
        {
            continue;
        }
        // 同名の局所束縛や閉包は、この初期の証明では追わない。
        let (scope, _) = resolve_binding_scope(node, source, name, Namespace::Value)?;
        if scope.id() != function.id() {
            return None;
        }
        let member = node.parent()?;
        if member.kind() != "member_expression"
            || member.child_by_field_name("object")?.id() != node.id()
        {
            return None;
        }
        let property = text(member.child_by_field_name("property")?, source)?;
        if !delta.retained.contains(property) {
            return None;
        }
        let parent = member.parent()?;
        if matches!(
            parent.kind(),
            "assignment_expression"
                | "augmented_assignment_expression"
                | "update_expression"
                | "unary_expression"
                | "call_expression"
        ) {
            return None;
        }
        reads += 1;
    }
    (reads > 0).then(|| {
        (
            function_name.to_owned(),
            function_name_node.start_position(),
        )
    })
}

/// `element` が配列の型注釈 (`T[]`・`readonly T[]`・`Array<T>`・`ReadonlyArray<T>`) の要素の型なら、
/// 配列の型の全体を返す。`Array` / `ReadonlyArray` をファイルの中で束縛し直していれば None。
fn array_type_around<'tree>(element: Node<'tree>, tree: JsTree<'tree>) -> Option<Node<'tree>> {
    let parent = element.parent()?;
    match parent.kind() {
        "array_type" => {
            let outer = parent.parent()?;
            Some(if outer.kind() == "readonly_type" {
                outer
            } else {
                parent
            })
        }
        "type_arguments" if children(parent).as_slice() == [element] => {
            let generic = parent.parent()?;
            let name = generic.child_by_field_name("name")?;
            if generic.kind() != "generic_type" || name.kind() != "type_identifier" {
                return None;
            }
            let name = text(name, tree.source)?;
            if !matches!(name, "Array" | "ReadonlyArray") {
                return None;
            }
            // `name` field を持つ型の参照 (`Array<T>`・`globalThis.Array`) は束縛ではない。
            let bound = tree.bindings_named(name).iter().any(|binding| {
                !matches!(binding.kind(), "generic_type" | "nested_type_identifier")
            });
            (!bound).then_some(generic)
        }
        _ => None,
    }
}

/// 配列リテラルに要素の省略 (`[a, , b]`) があるか。末尾のカンマ 1 つは省略ではない。
fn array_has_holes(array: Node<'_>) -> bool {
    let mut after_separator = true;
    let mut cursor = array.walk();
    for child in array
        .children(&mut cursor)
        .filter(|child| !child.is_extra())
    {
        match child.kind() {
            "[" | "]" => {}
            "," if after_separator => return true,
            "," => after_separator = true,
            _ => after_separator = false,
        }
    }
    false
}

/// object リテラルの値の中の `this`。関数式の `this` は文脈から変更後の型を受け、足したキーを
/// `keyof typeof this` などで観測できる。
fn value_uses_this(entry: Node<'_>) -> bool {
    entry.child_by_field_name("value").is_some_and(|value| {
        any_node(value, Children::Named, |node| {
            matches!(node.kind(), "this" | "this_type")
        })
    })
}

// プロパティの初期化式は交差型から文脈型を受ける。単純なリテラルだけが独立する。
fn compatible_object(
    node: Node<'_>,
    source: &[u8],
    added: &HashSet<String>,
    retained: &HashSet<String>,
    literals_only: bool,
) -> bool {
    if !literals_only {
        // 新しいリテラルは旧型が宣言したキーだけを持てる。メンバーの無い型に最初の任意項目を
        // 足すと余剰プロパティの検査が始まるので、旧型に無いキーは証明しない。
        return object_properties_match(node, source, |key, entry| {
            retained.contains(key) && !added.contains(key) && !value_uses_this(entry)
        });
    }
    object_properties_match(node, source, |key, entry| {
        !added.contains(key)
            && entry.child_by_field_name("value").is_some_and(|value| {
                matches!(
                    value.kind(),
                    "string" | "number" | "true" | "false" | "null"
                )
            })
    })
}

fn single_return(function: Node<'_>) -> Option<Node<'_>> {
    let statements = children(function.child_by_field_name("body")?);
    let [statement] = statements.as_slice() else {
        return None;
    };
    let expressions = children(*statement);
    let [expression] = expressions.as_slice() else {
        return None;
    };
    (statement.kind() == "return_statement").then_some(*expression)
}

fn prove_nullable_returns(
    body: Node<'_>,
    source: &[u8],
    added: &HashSet<String>,
    delta: &Delta,
) -> Option<()> {
    let mut pending = complete_return_values(body)?;
    while let Some(value) = pending.pop() {
        let value = super::super::callable::unwrap_parentheses(value)?;
        match value.kind() {
            "null" => {}
            "ternary_expression" => pending.extend([
                value.child_by_field_name("consequence")?,
                value.child_by_field_name("alternative")?,
            ]),
            _ if compatible_object(
                value,
                source,
                added,
                &delta.retained,
                delta.literal_producers_only,
            ) => {}
            _ => return None,
        }
    }
    Some(())
}

/// 新しいキーを持たないリテラルを返す関数と、既存キーだけを読む関数の直接の受け渡し。
fn paired_call(
    node: Node<'_>,
    role: ValueRole,
    partners: &HashSet<&str>,
    source: &[u8],
) -> Option<()> {
    let call = node.parent()?;
    if node.kind() != "identifier"
        || call.kind() != "call_expression"
        || call.child_by_field_name("function")? != node
    {
        return None;
    }
    let (args, outer, inner) = match role {
        ValueRole::Reader => {
            let args = call.child_by_field_name("arguments")?;
            (args, call, *children(args).first()?)
        }
        ValueRole::Factory => {
            let args = call.parent()?;
            (args, args.parent()?, call)
        }
        ValueRole::Binding => return None,
    };
    if args.kind() != "arguments"
        || children(args).as_slice() != [inner]
        || outer.kind() != "call_expression"
        || outer.child_by_field_name("arguments")? != args
        || inner.kind() != "call_expression"
    {
        return None;
    }
    let other = if role == ValueRole::Factory {
        outer
    } else {
        inner
    }
    .child_by_field_name("function")?;
    (other.kind() == "identifier" && partners.contains(text(other, source)?)).then_some(())
}

fn prove_consumer_uses(
    consumer: &Consumer,
    inventory: &InventoryView<'_>,
    packages: Option<&PackageBoundary>,
    partners: Option<&HashSet<&str>>,
    optional_members: bool,
) -> Option<bool> {
    let mut resolve_calls = false;
    for (path, tree, _) in inventory.trees() {
        let JsTree { root, source, .. } = tree;
        let syntax = tree.module_syntax()?;
        if !syntax.allows(source, &consumer.name) {
            return None;
        }
        for module in &syntax.modules {
            let node = module.resolve(root)?;
            match node.kind() {
                "call_expression" => check_module_call(
                    node,
                    source,
                    path,
                    inventory,
                    &consumer.path,
                    optional_members,
                )?,
                "import_statement" | "export_statement" => {
                    if let Some(specifier) = node.child_by_field_name("source") {
                        let resolved = inventory.module_target(path, specifier, source);
                        if resolved.file() == Some(consumer.path.as_str()) {
                            if partners.is_none() || node.kind() != "import_statement" {
                                return None;
                            }
                            resolve_calls = true;
                        }
                        match resolved {
                            ModuleTarget::File(_) => {}
                            // ディレクトリの package.json の入口などで、値を受けた束縛のモジュールを
                            // 名前を書かずに読み得る (Issue #733)。
                            ModuleTarget::Unverified => return None,
                            ModuleTarget::NotRelative => {
                                if !static_specifier(specifier, source).is_some_and(|name| {
                                    packages.is_some_and(|packages| {
                                        packages.is_registry_dependency(name)
                                    })
                                }) {
                                    return None;
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        for node in tree.identifiers_named(&consumer.name) {
            let point = node.start_position();
            if !is_name(node)
                || (path == consumer.path
                    && point.row == consumer.line
                    && point.column == consumer.column)
            {
                continue;
            }
            let partners = partners?;
            if !node.parent().is_some_and(|parent| {
                parent.kind() == "import_specifier"
                    && parent.child_by_field_name("name") == Some(node)
                    && parent.child_by_field_name("alias").is_none()
            }) {
                paired_call(node, consumer.role, partners, source)?;
            }
            resolve_calls = true;
        }
    }
    Some(resolve_calls)
}

#[cfg(test)]
mod tests {
    #[test]
    fn line_comment_names_only_matter_in_directives() {
        let references =
            |text: &str, name| super::comment_holds_references(text) && text.contains(name);
        for text in [
            "// one",
            "// tone",
            r"// \u006fne",
            "// mail someone@example.com",
        ] {
            assert!(!super::comment_holds_references(text), "{text}");
        }
        for text in [
            "/** @type {typeof one} */",
            "/// <reference path='./one.d.ts' />",
            "//\u{feff}@ts-check one",
            "// @ts-expect-error one",
            "//# sourceMappingURL=one.js.map",
            "// one @internal",
        ] {
            assert!(references(text, "one"), "{text}");
        }
        assert!(!references("/** @type {number} */", "one"));
    }

    #[test]
    fn trailing_default_type_params_node_kinds_exist_in_both_grammars() {
        for lang in [
            crate::language::LangId::Typescript,
            crate::language::LangId::Tsx,
        ] {
            for kind in [
                "type_parameters",
                "type_parameter",
                "default_type",
                "constraint",
                "generic_type",
                "type_arguments",
                "type_annotation",
                "required_parameter",
                "interface_declaration",
                "interface_body",
                "property_signature",
                "this_type",
                "member_expression",
                "array_type",
                "readonly_type",
                "array",
                "this",
                "lexical_declaration",
                "variable_declarator",
                "export_statement",
            ] {
                tree_sitter::Query::new(&lang.ts_language(), &format!("({kind}) @node"))
                    .unwrap_or_else(|error| panic!("{lang:?}/{kind}: {error}"));
            }
        }
    }
}
