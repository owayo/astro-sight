//! 省略可能引数の削除を、解析範囲内の変更後の直接呼び出しで閉じる。

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use tree_sitter::{Node, Tree};

use super::python_call_arity::CallContract;
use super::python_names::{PythonNames, PythonTree};
use super::ref_index::ApiRefIndex;
use super::signature_tokens::{SigTokens, node_signature_tokens, signature_tokens_in_range};
use super::source_pair::{CompatibleModSite, SignatureSourceCache};
use crate::engine::node_index::NodeRef;
use crate::engine::{parser, refs};
use crate::git_support::normalize_workspace_separators;
use crate::language::LangId;

const MAX_FILES: usize = 512;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_SOURCE: usize = 2 * 1024 * 1024;
const MAX_NODES: usize = 100_000;
const MAX_DEPTH: usize = 128;

struct File {
    source: parser::SourceBuf,
    tree: Tree,
    names: PythonNames,
}

impl File {
    fn tree(&self) -> PythonTree<'_> {
        PythonTree::new(self.tree.root_node(), &self.source, &self.names)
    }
}

/// 上限の内で読み切れた構文木の、対象の名前に依らない事実。
#[derive(Default)]
pub(super) struct ProofFacts {
    /// 名前の照合をすり抜ける読み書きがあり得る識別子 ([`evades_name_matching`]) がある。
    evasive: bool,
    imports: Vec<NodeRef>,
}

impl ProofFacts {
    /// 上限を超えるか、読めない識別子があれば None。
    pub(super) fn collect(root: Node<'_>, source: &[u8]) -> Option<Self> {
        let mut found = Self::default();
        for node in checked_nodes(root)? {
            match node.kind() {
                "identifier" => found.evasive |= evades_name_matching(text(node, source)?),
                "import_statement" | "import_from_statement" => {
                    found.imports.push(NodeRef::new(node));
                }
                _ => {}
            }
        }
        Some(found)
    }
}

/// ASCII 以外の識別子と、名前空間や属性を文字列で読み書きする入口。
fn evades_name_matching(name: &str) -> bool {
    !name.is_ascii()
        || matches!(
            name,
            "eval"
                | "exec"
                | "compile"
                | "globals"
                | "locals"
                | "vars"
                | "getattr"
                | "setattr"
                | "delattr"
                | "__import__"
                | "importlib"
                | "sys"
                | "__builtins__"
                | "__dict__"
                | "__getattribute__"
                | "__getattr__"
                | "__all__"
        )
}

struct Inventory(BTreeMap<String, File>);

#[derive(Default)]
pub(super) struct RemovalCache {
    inventory: Option<Option<Inventory>>,
}

/// `None` は対象外。削除形を確認した後の証明失敗は、行だけの閉包へ戻さない。
pub(super) fn prove_removal(
    index: &ApiRefIndex,
    site: &CompatibleModSite<'_>,
    sources: &mut SignatureSourceCache<'_>,
    cache: &mut RemovalCache,
) -> Option<bool> {
    if site.lang_id != Some(LangId::Python)
        || site.kind != "function"
        || site.name.contains('.')
        || !site.name.is_ascii()
        || site.old_path != site.new_path
    {
        return None;
    }
    let pair = sources.get(site)?;
    let trees = pair.python_pair(LangId::Python)?;
    let old_fn = unique_function(trees.old_tree(), site.name)?;
    let new_fn = unique_function(trees.new_tree(), site.name)?;
    removal_contract(old_fn, &pair.old, new_fn, &pair.new)?;
    let inventory = cache
        .inventory
        .get_or_insert_with(|| Inventory::load(site.dir));
    Some(
        inventory
            .as_ref()
            .is_some_and(|inventory| inventory.proves(index, site, &pair.new).is_some()),
    )
}

fn text<'a>(node: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    node.utf8_text(source).ok()
}

fn checked_nodes(root: Node<'_>) -> Option<Vec<Node<'_>>> {
    if root.has_error() {
        return None;
    }
    let mut nodes = Vec::new();
    let mut pending = vec![(root, 0)];
    while let Some((node, depth)) = pending.pop() {
        if depth > MAX_DEPTH || nodes.len() >= MAX_NODES || node.is_missing() || node.is_error() {
            return None;
        }
        if node.child_count() as usize > MAX_NODES {
            return None;
        }
        nodes.push(node);
        let mut cursor = node.walk();
        pending.extend(node.children(&mut cursor).map(|child| (child, depth + 1)));
    }
    Some(nodes)
}

/// 名前 `name` の出現が、モジュール直下の関数 1 つの宣言と、その直接の呼び出しだけなら、その関数。
fn unique_function<'a>(tree: PythonTree<'a>, name: &str) -> Option<Node<'a>> {
    tree.proof_facts()?;
    let mut found = None;
    for node in tree.identifiers_named(name) {
        let parent = node.parent()?;
        if parent.kind() == "function_definition"
            && parent.child_by_field_name("name")?.id() == node.id()
            && parent.parent()?.kind() == "module"
            && parent.child_by_field_name("type_parameters").is_none()
        {
            if found.replace(parent).is_some() {
                return None;
            }
        } else if parent.kind() != "call"
            || parent.child_by_field_name("function")?.id() != node.id()
        {
            return None;
        }
    }
    found
}

#[derive(PartialEq, Eq)]
struct Parameter {
    name: String,
    tokens: SigTokens,
    optional: bool,
    keyword_only: bool,
}

fn parameters(function: Node<'_>, source: &[u8]) -> Option<Vec<Parameter>> {
    let list = function.child_by_field_name("parameters")?;
    let mut result = Vec::new();
    let mut keyword_only = false;
    let mut names = HashSet::new();
    let mut cursor = list.walk();
    for node in list.named_children(&mut cursor) {
        match node.kind() {
            "comment" => continue,
            "keyword_separator" if !keyword_only => {
                keyword_only = true;
                continue;
            }
            "identifier" | "typed_parameter" | "default_parameter" | "typed_default_parameter" => {}
            _ => return None,
        }
        let name = if node.kind() == "identifier" {
            node
        } else {
            node.child_by_field_name("name")
                .or_else(|| node.named_child(0))?
        };
        if name.kind() != "identifier" || result.len() >= 64 {
            return None;
        }
        let name = text(name, source)?.to_owned();
        if !names.insert(name.clone()) {
            return None;
        }
        result.push(Parameter {
            name,
            tokens: node_signature_tokens(node, source)?,
            optional: matches!(node.kind(), "default_parameter" | "typed_default_parameter"),
            keyword_only,
        });
    }
    Some(result)
}

fn removal_contract(
    old: Node<'_>,
    old_source: &[u8],
    new: Node<'_>,
    new_source: &[u8],
) -> Option<()> {
    let old_params = old.child_by_field_name("parameters")?;
    let new_params = new.child_by_field_name("parameters")?;
    for (old_range, new_range) in [
        (
            old.start_byte()..old_params.start_byte(),
            new.start_byte()..new_params.start_byte(),
        ),
        (
            old_params.end_byte()..old.child_by_field_name("body")?.start_byte(),
            new_params.end_byte()..new.child_by_field_name("body")?.start_byte(),
        ),
    ] {
        if signature_tokens_in_range(old, old_source, old_range.start, old_range.end)?
            != signature_tokens_in_range(new, new_source, new_range.start, new_range.end)?
        {
            return None;
        }
    }
    let old = parameters(old, old_source)?;
    let new = parameters(new, new_source)?;
    if old.len() <= new.len() {
        return None;
    }
    let mut kept = 0;
    let mut removed_positional = false;
    for param in &old {
        if new.get(kept).is_some_and(|next| next.name == param.name) {
            if new.get(kept)? != param || (removed_positional && !param.keyword_only) {
                return None;
            }
            kept += 1;
        } else {
            if !param.optional {
                return None;
            }
            removed_positional |= !param.keyword_only;
        }
    }
    (kept == new.len()).then_some(())
}

fn linked(path: &Path) -> Option<bool> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        Some(metadata.file_attributes() & 0x400 != 0)
    }
    #[cfg(not(windows))]
    {
        Some(metadata.file_type().is_symlink())
    }
}

impl Inventory {
    fn load(dir: &str) -> Option<Self> {
        if linked(Path::new(dir))? {
            return None;
        }
        let root = Path::new(dir).canonicalize().ok()?;
        // refs と同じ ignore/hidden 範囲で、リンクと走査失敗も不在扱いにしない。
        for (count, entry) in ignore::WalkBuilder::new(&root).build().enumerate() {
            let entry = entry.ok()?;
            if count >= MAX_NODES || linked(entry.path())? {
                return None;
            }
            if entry.file_type().is_some_and(|kind| kind.is_file()) {
                std::fs::File::open(entry.path()).ok()?;
            }
        }
        let collection = refs::collect_files_scan(
            &root,
            None,
            refs::FileScanOptions {
                include_generated: true,
            },
        )
        .ok()?;
        if collection.files.len() > MAX_FILES
            || !collection.unanalyzable_truncations(&root).is_empty()
        {
            return None;
        }
        let mut files = BTreeMap::new();
        let mut bytes = 0;
        let mut nodes = 0;
        for path in collection.files {
            let path = path.canonicalize().ok()?;
            let relative = normalize_workspace_separators(path.strip_prefix(&root).ok()?.to_str()?);
            let utf8 = camino::Utf8Path::from_path(&path)?;
            let source = parser::read_file(utf8).ok()?;
            bytes += source.len();
            if source.len() > MAX_SOURCE || bytes > MAX_BYTES {
                return None;
            }
            let (tree, lang) = parser::parse_file(utf8, &source).ok()?;
            if lang != LangId::Python {
                return None;
            }
            nodes += checked_nodes(tree.root_node())?.len();
            if nodes > MAX_NODES {
                return None;
            }
            let names = PythonNames::default();
            files.insert(
                relative,
                File {
                    source,
                    tree,
                    names,
                },
            );
        }
        Some(Self(files))
    }

    fn proves(
        &self,
        index: &ApiRefIndex,
        site: &CompatibleModSite<'_>,
        source: &[u8],
    ) -> Option<()> {
        let target = self.0.get(site.new_path)?;
        if target.source.as_ref() != source {
            return None;
        }
        let function = unique_function(target.tree(), site.name)?;
        let contract = CallContract::from_function(function, source)?;
        let module = site
            .new_path
            .strip_prefix("src/")
            .unwrap_or(site.new_path)
            .strip_suffix(".py")?
            .replace('/', ".");
        if module.ends_with(".__init__") {
            return None;
        }
        let mut positions = HashSet::new();
        let mut calls = 0;
        for (path, file) in &self.0 {
            calls += prove_file(file, path, site, &module, &contract, &mut positions)?;
        }
        if calls == 0
            || index.complete_refs_for(site.name)?.iter().any(|reference| {
                !positions.contains(&(
                    normalize_workspace_separators(&reference.path),
                    reference.line,
                    reference.column,
                ))
            })
        {
            return None;
        }
        Some(())
    }
}

fn targets_module(module: &str, target: &str) -> bool {
    module == target
        || target
            .strip_prefix(module)
            .is_some_and(|rest| rest.starts_with('.'))
}

fn prove_file(
    file: &File,
    path: &str,
    site: &CompatibleModSite<'_>,
    module: &str,
    contract: &CallContract,
    positions: &mut HashSet<(String, usize, usize)>,
) -> Option<usize> {
    let source = &file.source;
    let tree = file.tree();
    let facts = tree.proof_facts()?;
    if facts.evasive {
        return None;
    }
    let mut imports = HashSet::new();
    for import in &facts.imports {
        let node = import.resolve(tree.root)?;
        if node.parent()?.kind() != "module" {
            return None;
        }
        let from = node.child_by_field_name("module_name");
        let from_text = if let Some(from) = from {
            if from.kind() != "dotted_name" {
                return None;
            }
            Some(text(from, source)?)
        } else {
            None
        };
        let mut cursor = node.walk();
        for imported in node.named_children(&mut cursor).filter(|child| {
            child.kind() != "comment" && Some(child.id()) != from.map(|from| from.id())
        }) {
            let name_node = if imported.kind() == "aliased_import" {
                imported.child_by_field_name("name")?
            } else {
                imported
            };
            if name_node.kind() != "dotted_name" {
                return None;
            }
            let name = text(name_node, source)?;
            let Some(from) = from_text else {
                if targets_module(name, module) {
                    return None;
                }
                continue;
            };
            if targets_module(&format!("{from}.{name}"), module) {
                return None;
            }
            if name != site.name {
                continue;
            }
            if from != module
                || imported.kind() != "dotted_name"
                || name_node.named_child_count() != 1
                || super::python_module_path::resolve(site.dir, from).as_deref()
                    != Some(site.new_path)
            {
                return None;
            }
            imports.insert(name_node.named_child(0)?.id());
        }
    }
    let declaration = if path == site.new_path {
        Some(
            unique_function(tree, site.name)?
                .child_by_field_name("name")?
                .id(),
        )
    } else {
        None
    };
    if imports.len() > 1 || (declaration.is_some() && !imports.is_empty()) {
        return None;
    }
    // このファイル自身の関数だけを使っていれば、対象の関数とは関係ない。
    if path != site.new_path && imports.is_empty() && unique_function(tree, site.name).is_some() {
        let names = tree.identifiers_named(site.name).into_iter();
        positions.extend(names.map(|node| {
            let point = node.start_position();
            (path.to_owned(), point.row, point.column)
        }));
        return Some(0);
    }
    let mut calls = 0;
    for node in tree.identifiers_named(site.name) {
        let point = node.start_position();
        positions.insert((path.to_owned(), point.row, point.column));
        if declaration == Some(node.id()) || imports.contains(&node.id()) {
            continue;
        }
        if declaration.is_none() && imports.is_empty() {
            return None;
        }
        let call = node.parent()?;
        if call.kind() != "call"
            || call.child_by_field_name("function")?.id() != node.id()
            || !contract.accepts_call(call, source)
        {
            return None;
        }
        calls += 1;
    }
    Some(calls)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_optional_removal_nodes_exist_and_match_real_syntax() {
        let language = LangId::Python.ts_language();
        for kind in [
            "identifier",
            "function_definition",
            "module",
            "call",
            "parameters",
            "comment",
            "keyword_separator",
            "typed_parameter",
            "default_parameter",
            "typed_default_parameter",
            "import_statement",
            "import_from_statement",
            "dotted_name",
            "aliased_import",
        ] {
            tree_sitter::Query::new(&language, &format!("({kind}) @node")).unwrap();
        }
        let source = b"from pkg.conv import convert\nimport other as module\ndef convert(data: bytes, *, limit: int = 10, hook=None) -> str:\n    return convert(data)\n";
        let tree = parser::parse_source(source, LangId::Python).unwrap();
        let names = PythonNames::default();
        let function =
            unique_function(PythonTree::new(tree.root_node(), source, &names), "missing");
        assert!(function.is_none());
        let mut cursor = tree.root_node().walk();
        let function = tree
            .root_node()
            .named_children(&mut cursor)
            .find(|node| node.kind() == "function_definition")
            .unwrap();
        let params = parameters(function, source).unwrap();
        assert_eq!(params.len(), 3);
        assert!(!params[0].keyword_only);
        assert!(params[1].keyword_only && params[1].optional);
        assert!(params[2].keyword_only && params[2].optional);
    }
}
