//! Rust の非公開関数の葉判定で、ソースを取り込む場所と実ファイルを照合する。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use tree_sitter::Node;

use super::RustPathOwnerProjectProof;
use crate::engine::bounded_read::read_input_file;
use crate::engine::impact::rust_private_items::{PrivateItem, is_name};
use crate::engine::parser;
use crate::engine::rust_dynamic_source::node_includes_external_source;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;

/// 入れ子の `include!` をたどる深さの上限。
const MAX_NESTING: usize = 16;

impl super::RustPathOwnerIndex {
    /// 変更元を直接取り込むモジュールでの呼び出しか。独自の include! は対象外。
    /// 呼び出しを残す根拠に限り、取り込み先に外部の子モジュールがあってもよい。
    pub(in crate::engine::impact) fn directly_includes(
        &self,
        ancestors: &[Node<'_>],
        source: &[u8],
        file: &Path,
        project: &RustPathOwnerProjectProof,
        changed: &Path,
    ) -> bool {
        let Some(scope) = ancestors.iter().rev().find_map(|node| match node.kind() {
            "source_file" => Some(*node),
            "mod_item" => node.child_by_field_name("body"),
            _ => None,
        }) else {
            return false;
        };
        self.direct_includes
            .borrow_mut()
            .entry(scope.id())
            .or_insert_with(|| {
                let mut cursor = scope.walk();
                scope
                    .named_children(&mut cursor)
                    .filter_map(|item| {
                        // ファイル直下の include! は expression_statement に包まれる。
                        let site = if item.kind() == "expression_statement" {
                            item.named_child(0)?
                        } else {
                            item
                        };
                        plain_include(site, source)?;
                        let (inventory, _) = project.scanned_includes()?;
                        let file = project.canonical_root.as_deref()?.join(file);
                        inventory.offsets(&file)?.get(&site.start_byte()).cloned()
                    })
                    .collect()
            })
            .contains(changed)
    }
}

#[derive(Default)]
pub(super) struct IncludeInventory {
    /// 取り込む側のファイル (正規化したパス) ごとの、確かめた `include!` の呼び出しの開始位置と取り込み先。
    sites: HashMap<PathBuf, HashMap<usize, PathBuf>>,
    /// 確かめた `include!` が取り込むファイル (入れ子と、差分で変わったファイルの旧側の取り込み先を含む、
    /// 正規化したパス)。
    pub(super) targets: Vec<PathBuf>,
}

impl IncludeInventory {
    /// 木の `.rs` と Cargo の明示 target、`#[path]`・`include!` の先を読み、確かめた呼び出しを集める。
    /// 組み込みの `include!` を差し替え得る形 (`macro_rules! include`・`include` を束縛する `use`・
    /// `#[macro_use] extern crate`・解析できないソース) がどこかにあれば、どの呼び出しも確かめない。
    pub(super) fn scan(root: &Path, project: &RustPathOwnerProjectProof) -> Option<Self> {
        let root = root.canonicalize().ok()?;
        let mut inputs = Vec::new();
        let mut pending = vec![root.clone()];
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(&directory).ok()? {
                let entry = entry.ok()?;
                let kind = entry.file_type().ok()?;
                if kind.is_symlink() {
                    return None;
                }
                let name = entry.file_name();
                if kind.is_dir() {
                    if directory != root || !matches!(name.to_str(), Some(".git" | "target")) {
                        pending.push(entry.path());
                    }
                    continue;
                }
                let path = entry.path();
                if !kind.is_file() {
                    continue;
                }
                if path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"))
                {
                    inputs.push(path);
                } else if name
                    .to_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case("Cargo.toml"))
                {
                    let package = directory.strip_prefix(&root).ok()?;
                    let manifest = project.alias_cache.manifest(&root, package)?;
                    let targets = super::RustTargets::from_manifest(&manifest, package)?;
                    if !targets.roots_complete {
                        return None;
                    }
                    inputs.extend(targets.explicit_roots().map(|target| root.join(target)));
                }
            }
        }
        let mut checker = Checker {
            root: &root,
            project,
            verdicts: HashMap::new(),
            visiting: HashSet::new(),
            inventory: Self::default(),
        };
        let mut candidates = Vec::new();
        let mut visited = HashSet::new();
        while let Some(path) = inputs.pop() {
            let path = path.canonicalize().ok()?;
            if super::under_root_git_or_target(path.strip_prefix(&root).ok()?) {
                return None;
            }
            if !visited.insert(path.clone()) {
                continue;
            }
            let source = read_input_file(&path)?;
            let old = match checker.old_content(&path, &source) {
                Some(None) => return Some(Self::default()),
                content => content.flatten(),
            };
            for (bytes, current) in std::iter::once((source.as_slice(), true))
                .chain(old.as_deref().map(|old| (old, false)))
            {
                if ![b"include".as_slice(), b"macro_use", b"path"]
                    .iter()
                    .any(|word| memchr::memmem::find(bytes, word).is_some())
                {
                    continue;
                }
                // `#[path]` や入れ子の `include!` の先は、拡張子を問わずマクロの束縛を調べる。
                let Some(sites) = collect_sites(bytes, &path, &mut inputs) else {
                    return Some(Self::default());
                };
                for (offset, literal) in sites {
                    let Some(target) = resolve(&root, &path, &literal) else {
                        return Some(Self::default());
                    };
                    candidates.push((path.clone(), offset, target.clone(), current));
                    inputs.push(target);
                }
            }
        }
        candidates.sort_unstable();
        // マクロの束縛と字面のパスは確認済み。中身をその場に書いたとみなせなくても、
        // 直接取り込む位置は残す。除外に使う targets の方は全件の検証を要求する。
        let verified = candidates
            .iter()
            .all(|(_, _, target, _)| checker.check(target, 0));
        for (file, offset, target, current) in candidates {
            if current {
                checker.inventory.record(file, offset, target);
            } else {
                checker.inventory.targets.push(target);
            }
        }
        let mut inventory = checker.inventory;
        if !verified {
            inventory.targets.clear();
            return Some(inventory);
        }
        inventory.targets.sort();
        inventory.targets.dedup();
        Some(inventory)
    }

    fn record(&mut self, includer: PathBuf, offset: usize, target: PathBuf) {
        self.targets.push(target.clone());
        self.sites
            .entry(includer)
            .or_default()
            .insert(offset, target);
    }

    /// `file` (正規化したパス) の、確かめた `include!` の呼び出しの開始位置と取り込み先。
    pub(super) fn offsets(&self, file: &Path) -> Option<&HashMap<usize, PathBuf>> {
        self.sites.get(file)
    }

    /// 確かめた `include!` (今の側) を書いたファイルと、取り込み先。
    pub(super) fn placements(&self) -> impl Iterator<Item = (&Path, &Path)> {
        self.sites.iter().flat_map(|(includer, sites)| {
            sites
                .values()
                .map(|target| (includer.as_path(), target.as_path()))
        })
    }

    /// 関数 `names` を名指せるファイル (`can_call`) へ取り込む中身が、その名前か `use` を書いているか。
    /// 取り込んだ中身は取り込む側の `use` を通して、取り込む側は取り込んだ `use` を通して、裸の名前で関数を
    /// 呼べる。どちらの呼び出しも、そのファイルだけからは根拠が見えず低確信度になる。
    pub(super) fn hides_calls(
        &self,
        names: &HashSet<String>,
        can_call: impl Fn(&Path) -> bool,
    ) -> bool {
        let names = names.iter().map(String::as_str).collect();
        self.hides(can_call, |contents| {
            mentions(contents, &names, |node| node.kind() == "identifier")
        })
    }

    /// [`Self::hides_calls`] の、定数・static・型・trait の側。型や列挙子・メソッドの位置の名前と、列挙子・trait の
    /// 項目の名前も数える。
    pub(super) fn hides_item(
        &self,
        name: &str,
        item: &PrivateItem,
        can_use: impl Fn(&Path) -> bool,
    ) -> bool {
        let names = item
            .members
            .iter()
            .map(String::as_str)
            .chain([name])
            .collect();
        self.hides(can_use, |contents| mentions(contents, &names, is_name))
    }

    /// `can_use` のファイルが (入れ子も含めて) 取り込む中身に、`mentions` を満たすものがあるか。
    fn hides(&self, can_use: impl Fn(&Path) -> bool, mentions: impl Fn(&[u8]) -> bool) -> bool {
        let mut pending: Vec<&Path> = self
            .sites
            .keys()
            .map(PathBuf::as_path)
            .filter(|file| can_use(file))
            .collect();
        let mut seen = HashSet::new();
        while let Some(includer) = pending.pop() {
            if !seen.insert(includer) {
                continue;
            }
            for target in self
                .sites
                .get(includer)
                .into_iter()
                .flat_map(HashMap::values)
            {
                if read_input_file(target).is_none_or(|contents| mentions(&contents)) {
                    return true;
                }
                pending.push(target);
            }
        }
        false
    }

    /// 変更元と、その子モジュールを置くディレクトリに取り込み先がないか。
    pub(super) fn avoids(&self, source: &Path) -> bool {
        let subtree = module_directory(source);
        self.targets.iter().all(|target| {
            target != source
                && subtree
                    .as_ref()
                    .is_none_or(|directory| !target.starts_with(directory))
        })
    }
}

/// `source` に `names` のどれかの名前 (`is_name` の葉) か、`use` (マクロの引数の中も) があるか。
fn mentions(source: &[u8], names: &HashSet<&str>, is_name: impl Fn(Node<'_>) -> bool) -> bool {
    // 大きな生成の表は、綴りが無ければ構文木を作らない。
    if !names
        .iter()
        .copied()
        .chain(["use"])
        .any(|word| memchr::memmem::find(source, word.as_bytes()).is_some())
    {
        return false;
    }
    let Ok(tree) = parser::parse_source(source, LangId::Rust) else {
        return true;
    };
    crate::engine::tree_walk::any_node(tree.root_node(), Children::All, |node| {
        node.kind() == "use"
            || (is_name(node)
                && node
                    .utf8_text(source)
                    .is_ok_and(|text| names.contains(text.strip_prefix("r#").unwrap_or(text))))
    })
}

/// `file` のモジュールの子モジュールのファイルを置くディレクトリ (`mod.rs`・`lib.rs`・`main.rs` は
/// 同じディレクトリ、ほかは拡張子を除いた名前のディレクトリ)。
pub(super) fn module_directory(file: &Path) -> Option<PathBuf> {
    let name = file.file_name()?.to_str()?;
    if matches!(name, "mod.rs" | "lib.rs" | "main.rs") {
        file.parent().map(Path::to_owned)
    } else {
        Some(file.with_extension(""))
    }
}

/// 確かめる途中の状態。取り込み先ごとの結論を覚え、入れ子の循環を拒む。
struct Checker<'a> {
    root: &'a Path,
    project: &'a RustPathOwnerProjectProof,
    verdicts: HashMap<PathBuf, bool>,
    visiting: HashSet<PathBuf>,
    inventory: IncludeInventory,
}

impl Checker<'_> {
    /// `target` (正規化したパス) の中身が、その位置に書いたのと同じに読めるか。差分で変わったファイルは
    /// 旧側の中身も同じ規則で確かめる。
    fn check(&mut self, target: &Path, depth: usize) -> bool {
        if let Some(&verdict) = self.verdicts.get(target) {
            return verdict;
        }
        if depth > MAX_NESTING || !self.visiting.insert(target.to_owned()) {
            return false;
        }
        let verdict = self.check_versions(target, depth);
        self.visiting.remove(target);
        self.verdicts.insert(target.to_owned(), verdict);
        verdict
    }

    fn check_versions(&mut self, target: &Path, depth: usize) -> bool {
        let Some(current) = read_input_file(target) else {
            return false;
        };
        let Some(nested) = self.inline_sites(target, &current, depth) else {
            return false;
        };
        let old = match self.old_content(target, &current) {
            None => None,
            Some(None) => return false,
            Some(Some(old)) => {
                let Some(old_nested) = self.inline_sites(target, &old, depth) else {
                    return false;
                };
                Some(old_nested)
            }
        };
        for (offset, nested_target) in nested {
            self.inventory
                .record(target.to_owned(), offset, nested_target);
        }
        for (_, old_target) in old.into_iter().flatten() {
            self.inventory.targets.push(old_target);
        }
        true
    }

    /// 差分で変わった取り込み先の旧側の中身。変わっていなければ `None`、その場で書き換えた変更でない
    /// (追加・削除・名前の変更) か旧側を組み立てられなければ `Some(None)`。
    fn old_content(&self, target: &Path, current: &[u8]) -> Option<Option<Vec<u8>>> {
        let relative = target.strip_prefix(self.root).ok()?;
        let in_place = *self.project.changed_files.get(relative)?;
        if !in_place {
            return Some(None);
        }
        if let Some(old) = self.project.reexport_old_sources.get(relative) {
            return Some(old.clone());
        }
        let Some(path) = relative.to_str().map(|path| path.replace('\\', "/")) else {
            return Some(None);
        };
        Some(
            crate::engine::diff::reconstruct_old_source(&self.project.diff_input, &path, current)
                .map(|old| old.source),
        )
    }

    /// 取り込む中身 `source` (ファイル `file` の中身) の確かめた入れ子の `include!` (開始位置と取り込み先)。
    /// 中身がその位置に書いたのと同じに読めなければ `None`。
    fn inline_sites(
        &mut self,
        file: &Path,
        source: &[u8],
        depth: usize,
    ) -> Option<Vec<(usize, PathBuf)>> {
        let tree = parser::parse_source(source, LangId::Rust).ok()?;
        let root = tree.root_node();
        if root.has_error() {
            return None;
        }
        let mut literals = Vec::new();
        // token tree の中か (深さの積み上げ。`Node::parent` で祖先をたどらない)。
        let mut token_trees: Vec<usize> = Vec::new();
        let result = walk_preorder(root, Children::Named, |node, level| {
            while token_trees.last().is_some_and(|&open| open >= level) {
                token_trees.pop();
            }
            let in_token_tree = !token_trees.is_empty();
            match node.kind() {
                _ if super::token_tree_declares_module(node) => return ControlFlow::Break(()),
                "mod_item" if node.child_by_field_name("body").is_none() => {
                    return ControlFlow::Break(());
                }
                "macro_definition"
                | "extern_crate_declaration"
                | "inner_attribute_item"
                | "shebang" => return ControlFlow::Break(()),
                "macro_invocation" if !in_token_tree => {
                    if let Some(literal) = plain_include(node, source) {
                        literals.push((node.start_byte(), literal.to_owned()));
                        return ControlFlow::Continue(Walk::Skip);
                    }
                    if node_includes_external_source(node, source) {
                        return ControlFlow::Break(());
                    }
                }
                "identifier"
                    if in_token_tree
                        && node.utf8_text(source).is_ok_and(|text| {
                            text.strip_prefix("r#").unwrap_or(text) == "include"
                        }) =>
                {
                    return ControlFlow::Break(());
                }
                "macro_invocation" | "attribute" | "token_tree" | "token_repetition"
                | "use_declaration"
                    if node_includes_external_source(node, source) =>
                {
                    return ControlFlow::Break(());
                }
                _ => {}
            }
            if node.kind() == "token_tree" {
                token_trees.push(level);
            }
            ControlFlow::Continue(Walk::Descend)
        });
        if result.is_break() {
            return None;
        }
        let mut nested = Vec::new();
        for (offset, literal) in literals {
            let target = resolve(self.root, file, &literal)?;
            if !self.check(&target, depth + 1) {
                return None;
            }
            nested.push((offset, target));
        }
        Some(nested)
    }
}

/// マクロに渡す `x.include` は、展開後には右側の識別子だけがマクロ名に使われ得る。
fn passes_include_field(node: Node<'_>, source: &[u8]) -> bool {
    let mut after_dot = false;
    let mut cursor = node.walk();
    for token in node.children(&mut cursor) {
        if matches!(token.kind(), "block_comment" | "line_comment") {
            continue;
        }
        if after_dot
            && matches!(
                source.get(token.byte_range()),
                Some(b"include" | b"r#include")
            )
        {
            return true;
        }
        after_dot = token.kind() == ".";
    }
    false
}

/// 字面の `include!` の候補を返し、`#[path]` の先を `inputs` に足す。取り込む先やマクロの束縛が不明なら保留する。
fn collect_sites(
    source: &[u8],
    file: &Path,
    inputs: &mut Vec<PathBuf>,
) -> Option<Vec<(usize, String)>> {
    let tree = parser::parse_source(source, LangId::Rust).ok()?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    let mut sites = Vec::new();
    let mut macro_use_at_depth = Vec::new();
    let result = walk_preorder(root, Children::Named, |node, depth| {
        macro_use_at_depth.resize(depth + 1, false);
        let preceding_macro_use = macro_use_at_depth[depth];
        // cfg_attr で付く macro_use も、外部 crate のマクロを取り込み得る。
        macro_use_at_depth[depth] = match node.kind() {
            "attribute_item" => {
                preceding_macro_use
                    || memchr::memmem::find(&source[node.byte_range()], b"macro_use").is_some()
            }
            "line_comment" | "block_comment" => preceding_macro_use,
            _ => false,
        };
        match node.kind() {
            "macro_definition"
                if node
                    .child_by_field_name("name")
                    .and_then(|name| name.utf8_text(source).ok())
                    .is_some_and(|name| name.strip_prefix("r#").unwrap_or(name) == "include") =>
            {
                return ControlFlow::Break(());
            }
            "use_declaration" if node_includes_external_source(node, source) => {
                return ControlFlow::Break(());
            }
            "extern_crate_declaration" if preceding_macro_use => {
                return ControlFlow::Break(());
            }
            "macro_invocation" => {
                if let Some(literal) = plain_include(node, source) {
                    sites.push((node.start_byte(), literal.to_owned()));
                    return ControlFlow::Continue(Walk::Skip);
                }
                if node_includes_external_source(node, source) {
                    return ControlFlow::Break(());
                }
            }
            "attribute" if node_includes_external_source(node, source) => {
                let Some(target) = super::enum_owner::path_target(node, source, file) else {
                    return ControlFlow::Break(());
                };
                inputs.push(target);
                return ControlFlow::Continue(Walk::Skip);
            }
            "token_tree" | "token_repetition"
                if passes_include_field(node, source)
                    || node_includes_external_source(node, source) =>
            {
                return ControlFlow::Break(());
            }
            _ => {}
        }
        ControlFlow::Continue(Walk::Descend)
    });
    result.is_continue().then_some(sites)
}

/// 裸の名前 `include` の呼び出しで、引数が escape の無い文字列リテラル 1 つなら、その中身。
fn plain_include<'s>(node: Node<'_>, source: &'s [u8]) -> Option<&'s str> {
    if node.kind() != "macro_invocation" {
        return None;
    }
    let name = node.child_by_field_name("macro")?;
    if name.kind() != "identifier" || name.utf8_text(source).ok()? != "include" {
        return None;
    }
    let mut cursor = node.walk();
    let arguments = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == "token_tree")?;
    let mut cursor = arguments.walk();
    let mut tokens = arguments
        .named_children(&mut cursor)
        .filter(|token| !token.is_extra());
    let literal = tokens.next()?;
    if tokens.next().is_some() || literal.kind() != "string_literal" {
        return None;
    }
    let text = literal
        .utf8_text(source)
        .ok()?
        .strip_prefix('"')?
        .strip_suffix('"')?;
    // 生の CR は、rustc が字句の前に CRLF を LF にするので、書いたバイト列と読むパスが違い得る。
    (!text.contains(['\\', '\r'])).then_some(text)
}

/// `includer` (正規化したパス) の位置から字面のパス `literal` を、木の中の実在する通常のファイルへ決める。
/// OS ごとに読み方が変わり得る綴り (末尾の `.`・空白、`:`、空の要素、ASCII の英数字と `_`・`-`・`.` の
/// 外の文字) と、root の直下の `.git`・`target` の中は決めない。
fn resolve(root: &Path, includer: &Path, literal: &str) -> Option<PathBuf> {
    if literal.is_empty() || literal.starts_with('/') {
        return None;
    }
    for component in literal.split('/') {
        if matches!(component, "." | "..") {
            continue;
        }
        if component.is_empty()
            || component.ends_with(['.', ' '])
            || !component
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            return None;
        }
    }
    let joined = includer.parent()?.join(literal);
    let metadata = std::fs::symlink_metadata(&joined).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let target = joined.canonicalize().ok()?;
    let relative = target.strip_prefix(root).ok()?;
    if super::under_root_git_or_target(relative) {
        return None;
    }
    Some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(root: &Path, diff: &str) -> RustPathOwnerProjectProof {
        let files = crate::engine::diff::parse_unified_diff(diff);
        RustPathOwnerProjectProof::new(root, true, true, true, &files, diff)
    }

    fn write(root: &Path, path: &str, content: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// 字面のパスの `include!` は、中身ごと確かめたものだけを一覧に入れる。中身は定数に限らない
    /// (`struct`・`impl`・インラインの `mod`)。
    #[test]
    fn literal_includes_are_recorded_only_with_inline_contents() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        write(
            &root,
            "Cargo.toml",
            "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        let lib = "pub mod table;\nmod generated {\n    include!(\"generated/types.rs\");\n}\n";
        write(&root, "src/lib.rs", lib);
        write(&root, "src/table.rs", "include!(\"table.in\");\n");
        write(&root, "src/table.in", "pub const T: u32 = 1;\n");
        write(
            &root,
            "src/generated/types.rs",
            "#[derive(Clone, PartialEq)]\npub struct Preedit {\n    pub text: String,\n}\nimpl Preedit {\n    pub fn len(&self) -> usize { self.text.len() }\n}\npub mod nested {\n    pub struct Inner;\n}\ninclude!(\"more.in\");\n",
        );
        write(&root, "src/generated/more.in", "pub const MORE: u8 = 1;\n");
        let proof = project(&root, "");
        let inventory = IncludeInventory::scan(&root, &proof).unwrap();
        let lib_path = root.join("src/lib.rs");
        let site = lib.find("include!").unwrap();
        assert_eq!(
            inventory
                .offsets(&lib_path)
                .and_then(|sites| sites.get(&site)),
            Some(&root.join("src/generated/types.rs").canonicalize().unwrap())
        );
        let mut targets = inventory.targets.clone();
        targets.sort();
        let mut expected = vec![
            root.join("src/table.in"),
            root.join("src/generated/types.rs"),
            root.join("src/generated/more.in"),
        ];
        expected.sort();
        assert_eq!(targets, expected);
        assert!(inventory.avoids(&root.join("src/other.rs")));
        assert!(!inventory.avoids(&root.join("src/table.in")));
        assert!(!inventory.avoids(&root.join("src/generated.rs")));
    }

    /// 決められない取り込み・`#[path]`・外部の子モジュール・マクロの定義を含む中身、決められない
    /// パス、組み込みの `include!` の差し替えは一覧に入れない。
    #[test]
    fn unresolved_or_relocating_includes_are_not_recorded() {
        for (extra, content, recorded) in [
            ("", "pub struct Plain;\n", true),
            ("", "mod child;\n", false),
            ("", "#[path = \"x.rs\"]\npub mod moved;\n", false),
            ("", "include!(concat!(\"a\", \".rs\"));\n", false),
            ("", "include!(\"missing.rs\");\n", false),
            ("", "macro_rules! make { () => {} }\n", false),
            ("", "make! { include!(\"other.in\") }\n", false),
            ("", "use std::include as load;\n", false),
            ("", "extern crate alloc;\n", false),
            ("", "fn broken( {\n", false),
            ("", "pub mod inline { pub struct Inner; }\n", true),
            (
                "macro_rules! include { ($p:literal) => {} }\n",
                "pub struct Plain;\n",
                false,
            ),
            ("use other::include;\n", "pub struct Plain;\n", false),
            (
                "#[macro_use]\nextern crate other;\n",
                "pub struct Plain;\n",
                false,
            ),
            (
                "#[cfg_attr(all(), macro_use)]\nextern crate other;\n",
                "pub struct Plain;\n",
                false,
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            write(
                &root,
                "Cargo.toml",
                "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            );
            write(&root, "src/lib.rs", &format!("{extra}mod table;\n"));
            write(&root, "src/table.rs", "include!(\"table.in\");\n");
            write(&root, "src/table.in", content);
            write(&root, "src/other.in", "pub struct Other;\n");
            let proof = project(&root, "");
            let inventory = IncludeInventory::scan(&root, &proof).unwrap();
            assert_eq!(!inventory.targets.is_empty(), recorded, "{extra}{content}");
        }
        for literal in [
            "table.in.",
            "table.in ",
            "./table.in",
            "sub//table.in",
            "/table.in",
            "C:/table.in",
            "tab le.in",
            "table\\x2ein",
            "../outside.in",
        ] {
            let directory = tempfile::tempdir().unwrap();
            let base = directory.path().canonicalize().unwrap();
            let root = base.join("project");
            write(&base, "outside.in", "pub struct Outside;\n");
            write(
                &root,
                "Cargo.toml",
                "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            );
            write(&root, "src/lib.rs", "mod table;\n");
            write(
                &root,
                "src/table.rs",
                &format!("include!(\"{literal}\");\n"),
            );
            write(&root, "src/table.in", "pub struct Plain;\n");
            let proof = project(&root, "");
            let inventory = IncludeInventory::scan(&root, &proof).unwrap();
            assert_eq!(
                !inventory.targets.is_empty(),
                literal == "./table.in",
                "{literal}"
            );
        }
        // マクロの引数の中・パス付きの呼び出し・生の識別子は呼び出しの位置を決めない。
        for site in [
            "cfg_if::cfg_if! { if #[cfg(unix)] { include!(\"table.in\"); } }\n",
            "std::include!(\"table.in\");\n",
            "r#include!(\"table.in\");\n",
            "include!(r\"table.in\");\n",
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            write(
                &root,
                "Cargo.toml",
                "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            );
            write(&root, "src/lib.rs", "mod table;\n");
            write(&root, "src/table.rs", site);
            write(&root, "src/table.in", "pub struct Plain;\n");
            let proof = project(&root, "");
            let inventory = IncludeInventory::scan(&root, &proof).unwrap();
            assert!(inventory.targets.is_empty(), "{site}");
        }
    }

    /// `#[path]` で読むモジュールは入れ子・拡張子を問わず確かめる。無関係なマクロは妨げない。
    #[test]
    fn literal_includes_check_macros_in_non_rust_module_paths() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        write(
            &root,
            "src/lib.rs",
            "#[macro_use]\n#[path=\"first.in\"] mod first;\ninclude!(\"table.in\");\n",
        );
        write(
            &root,
            "src/first.in",
            "#[macro_use]\n#[path=\"definitions\"] mod defs;\n",
        );
        write(&root, "src/table.in", "pub const N: u8 = 1;\n");
        for (name, recorded) in [("other", true), ("include", false)] {
            write(
                &root,
                "src/definitions",
                &format!("macro_rules! {name} {{ () => {{}} }}\n"),
            );
            let inventory = IncludeInventory::scan(&root, &project(&root, "")).unwrap();
            assert_eq!(!inventory.targets.is_empty(), recorded);
        }
        // 別の取り込みが単純でも、別拡張子のモジュールが未確定のソースを取り込めば保留する。
        write(&root, "src/definitions", "include!(\"body.in\");\n");
        write(&root, "src/body.in", "mod child;\n");
        let inventory = IncludeInventory::scan(&root, &project(&root, "")).unwrap();
        assert!(inventory.targets.is_empty());
    }

    /// 定数・型・trait の側は、型の位置の名前と、列挙子・trait の項目の名前も数える。関数の側は数えない。
    #[test]
    fn included_items_are_hidden_in_type_and_member_positions() {
        let source = "enum Kind { Small }\ntrait Shape { fn area(&self); }\n";
        let items = crate::engine::impact::rust_private_items::items(source);
        let names: HashSet<String> = ["Kind", "Shape", "Small", "area"].map(str::to_owned).into();
        for (table, hidden, hidden_call) in [
            ("fn size(_: Kind) {}", true, false),
            ("fn size() { rank(Small); }", true, true),
            ("fn size(line: Line) { line.area(); }", true, false),
            ("impl Shape for Line {}", true, false),
            ("fn size(_: Size) {}", false, false),
            ("const SMALL: u8 = 1;", false, false),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            write(
                &root,
                "Cargo.toml",
                "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            );
            write(&root, "src/lib.rs", "include!(\"table.in\");\n");
            write(&root, "src/table.in", &format!("{table}\n"));
            let inventory = IncludeInventory::scan(&root, &project(&root, "")).unwrap();
            let found = items
                .iter()
                .any(|(name, item)| inventory.hides_item(name, item, |_| true));
            assert_eq!(found, hidden, "{table}");
            assert_eq!(
                inventory.hides_calls(&names, |_| true),
                hidden_call,
                "{table}"
            );
        }
    }

    /// 関数を名指せるファイルへ取り込む中身が関数の名前か `use` を書いていれば、そのファイルだけを見ても
    /// 呼び出しの根拠が見えない。名指せないファイルの取り込みと、表だけの取り込みは妨げない。
    #[test]
    fn included_calls_are_hidden_only_in_files_that_can_call() {
        let names = HashSet::from(["count".to_owned()]);
        for (child, sibling, table, nested, hidden) in [
            (
                "",
                "include!(\"../stock/table.in\");",
                "fn f() { count(1); }",
                "",
                false,
            ),
            (
                "include!(\"table.in\");",
                "",
                "const COUNT: u8 = 1;",
                "",
                false,
            ),
            (
                "include!(\"table.in\");",
                "",
                "fn f() { count(1); }",
                "",
                true,
            ),
            (
                "include!(\"table.in\");",
                "",
                "fn f() { r#count(1); }",
                "",
                true,
            ),
            ("include!(\"table.in\");", "", "use super::*;", "", true),
            (
                "include!(\"table.in\");",
                "",
                "include!(\"nested.in\");",
                "const T: u8 = 1;",
                false,
            ),
            (
                "include!(\"table.in\");",
                "",
                "include!(\"nested.in\");",
                "fn f() { count(1); }",
                true,
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            write(
                &root,
                "Cargo.toml",
                "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            );
            write(&root, "src/lib.rs", "mod stock;\nmod prices;\n");
            write(&root, "src/stock.rs", "mod detail;\nfn count(_: u8) {}\n");
            write(&root, "src/stock/detail.rs", &format!("{child}\n"));
            write(&root, "src/stock/table.in", &format!("{table}\n"));
            write(&root, "src/stock/nested.in", &format!("{nested}\n"));
            write(&root, "src/prices/mod.rs", &format!("{sibling}\n"));
            let inventory = IncludeInventory::scan(&root, &project(&root, "")).unwrap();
            let subtree = module_directory(&root.join("src/stock.rs")).unwrap();
            assert!(!inventory.targets.is_empty(), "{child}{sibling}");
            assert_eq!(
                inventory.hides_calls(&names, |file| file.starts_with(&subtree)),
                hidden,
                "{child}{sibling} {table} {nested}"
            );
            // 部分木の外のファイルも、関数を名指せるなら数える。
            assert_eq!(
                inventory.hides_calls(&names, |_| true),
                hidden || table.contains("count("),
                "{child}{sibling} {table} {nested}"
            );
        }
    }

    /// 差分で変わった取り込み先は、旧側の中身も同じ規則で確かめる。
    #[test]
    fn changed_include_targets_need_inline_contents_on_both_sides() {
        for (old, new, recorded) in [
            ("pub const T: u32 = 1;", "pub const T: u32 = 2;", true),
            ("mod child;", "pub const T: u32 = 2;", false),
            ("pub const T: u32 = 1;", "mod child;", false),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            write(
                &root,
                "Cargo.toml",
                "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            );
            write(&root, "src/lib.rs", "mod table;\n");
            write(&root, "src/table.rs", "include!(\"table.in\");\n");
            write(&root, "src/table.in", &format!("{new}\n"));
            let diff = format!(
                "diff --git a/src/table.in b/src/table.in\n--- a/src/table.in\n+++ b/src/table.in\n@@ -1 +1 @@\n-{old}\n+{new}\n"
            );
            let proof = project(&root, &diff);
            let inventory = IncludeInventory::scan(&root, &proof).unwrap();
            assert_eq!(!inventory.targets.is_empty(), recorded, "{old} -> {new}");
        }
    }
}
