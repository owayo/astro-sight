use std::cell::OnceCell;
use std::collections::HashSet;
use std::path::Path;
use std::process::Stdio;

use tree_sitter::Node;

use crate::commands::{GitBlobBatch, MAX_INPUT_SIZE};
use crate::engine::parser;
use crate::engine::tree_walk::{Children, any_node};
use crate::language::LangId;
use crate::models::location::Range;

use super::node_for_symbol_range;

/// メソッドが親 interface/class のメンバーを override しているかを判定する。
///
/// Kotlin/Swift/TS/C# は `override` 修飾子、Java は `@Override` アノテーションで判別する。
/// override メソッドは親型のディスパッチ経由（Android framework の listener callback など）
/// で呼ばれるため cross-file refs では caller を追跡できず、dead-code / API 変更判定の両方で
/// 誤検出源になるため明示的に除外する。
pub fn is_override_method(
    root: Node,
    source: &[u8],
    lang_id: LangId,
    symbol_range: &Range,
) -> bool {
    OverrideMethods::for_file(root, source, lang_id, None).contains(
        root,
        source,
        lang_id,
        symbol_range,
    )
}

/// 関数/メソッド宣言ノード（override 判定対象）を探す。
/// `find_enclosing_declaration` と異なり TS の `method_definition` も対象に含める。
fn find_method_declaration_for_override(node: Node) -> Option<Node> {
    let decl_kinds = [
        "function_declaration",
        "method_declaration",
        "method_definition",
    ];
    let mut current = Some(node);
    while let Some(n) = current {
        if decl_kinds.contains(&n.kind()) {
            return Some(n);
        }
        current = n.parent();
    }
    None
}

/// `modifiers` 子ノードのテキストに `override` キーワードが含まれるかをチェックする。
/// 単純な部分文字列マッチだと `overrider` のような名前にも反応するため、トークン境界を確認する。
///
/// tree-sitter-c-sharp は修飾子をコンテナに入れず、1 つずつ `modifier` (単数) ノードとして
/// 宣言の直下に並べる。`modifiers` だけを見ていると C# の `protected override void OnStart()`
/// を override と認識できず、フレームワークが呼ぶ `OnModelCreating` / `ToString` などを
/// dead と報告していた。
fn declaration_has_override_modifier(decl: Node, source: &[u8]) -> bool {
    let mut cursor = decl.walk();
    for child in decl.children(&mut cursor) {
        if !matches!(child.kind(), "modifiers" | "modifier") {
            continue;
        }
        let Ok(text) = child.utf8_text(source) else {
            continue;
        };
        if contains_keyword(text, "override") {
            return true;
        }
    }
    // `modifiers` コンテナを経由しない言語は method 宣言の直接子キーワードとして現れる。
    // tree-sitter-typescript の `override` キーワードは kind = "override_modifier"
    // (`"override"` ではない) のため両方を照合する (GitLab #36: TS の
    // `public override formatAttributes()` が dead 誤検出されていた)。
    let mut cursor = decl.walk();
    for child in decl.children(&mut cursor) {
        if matches!(child.kind(), "override" | "override_modifier") {
            return true;
        }
    }
    false
}

/// 同一パッケージの型は暗黙の java.lang.* より優先される。旧版・新版の索引を混ぜない。
#[derive(Default)]
pub(crate) struct JavaOverrideIndex {
    packages: OnceCell<Option<HashSet<String>>>,
}

#[derive(Clone, Copy)]
pub(crate) struct JavaOverrideProject<'a> {
    pub(crate) index: &'a JavaOverrideIndex,
    pub(crate) dir: &'a Path,
    pub(crate) blobs: Option<&'a GitBlobBatch>,
}

impl JavaOverrideProject<'_> {
    fn is_unshadowed(self, package: &str) -> bool {
        self.index
            .packages
            .get_or_init(|| self.scan())
            .as_ref()
            .is_some_and(|packages| !packages.contains(package))
    }

    fn scan(self) -> Option<HashSet<String>> {
        let mut packages = HashSet::new();
        // パッケージ限定の @interface は Override.java 以外にも宣言できる。
        let mut record = |source: &[u8]| -> Option<()> {
            let contains = |needle: &[u8]| memchr::memmem::find(source, needle).is_some();
            if !(contains(b"Override") && contains(b"interface") || contains(br"\u")) {
                return Some(());
            }
            let tree = parser::parse_source(source, LangId::Java).ok()?;
            let root = tree.root_node();
            if root.has_error() {
                return None;
            }
            if root
                .named_children(&mut root.walk())
                .any(|n| declares_override(n, source))
            {
                packages.insert(java_package(root, source)?);
            }
            Some(())
        };
        if let Some(blobs) = self.blobs {
            let mut command = crate::git_support::git_command_for_dir(self.dir);
            if blobs.rev() == ":0" {
                command.args(["ls-files", "-z"]);
            } else {
                crate::git_support::validate_git_revision(blobs.rev(), "base").ok()?;
                command.args(["ls-tree", "-r", "-z", "--name-only", blobs.rev(), "--", "."]);
            }
            let mut child = command
                .current_dir(self.dir)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            let paths = crate::commands::read_bytes_limited_and_drain(
                child.stdout.take()?,
                MAX_INPUT_SIZE,
                "Java source listing",
            );
            if !child.wait().ok()?.success() {
                return None;
            }
            for path in paths
                .ok()?
                .split(|b| *b == 0)
                .filter(|p| p.ends_with(b".java"))
            {
                let source = blobs.read_limited(std::str::from_utf8(path).ok()?, MAX_INPUT_SIZE)?;
                record(&source)?;
            }
        } else {
            for entry in ignore::WalkBuilder::new(self.dir).build() {
                let entry = entry.ok()?;
                if entry.path().extension().is_some_and(|ext| ext == "java") {
                    if !entry.file_type()?.is_file() {
                        return None;
                    }
                    record(&parser::read_file(camino::Utf8Path::from_path(entry.path())?).ok()?)?;
                }
            }
        }
        Some(packages)
    }
}

fn java_path(mut node: Node<'_>, source: &[u8]) -> Option<String> {
    let mut parts = Vec::new();
    while node.kind() == "scoped_identifier" {
        parts.push(node.child_by_field_name("name")?.utf8_text(source).ok()?);
        node = node.child_by_field_name("scope")?;
    }
    if node.kind() != "identifier" {
        return None;
    }
    parts.push(node.utf8_text(source).ok()?);
    parts.reverse();
    Some(parts.join("."))
}

fn declaration_path(node: Node<'_>, source: &[u8]) -> Option<String> {
    let name = node
        .named_children(&mut node.walk())
        .find(|n| matches!(n.kind(), "identifier" | "scoped_identifier"))?;
    java_path(name, source)
}

fn java_package(root: Node<'_>, source: &[u8]) -> Option<String> {
    match root
        .named_children(&mut root.walk())
        .find(|n| n.kind() == "package_declaration")
    {
        Some(decl) => declaration_path(decl, source),
        None => Some(String::new()),
    }
}

fn declares_override(node: Node<'_>, source: &[u8]) -> bool {
    node.kind() == "annotation_type_declaration"
        && node
            .child_by_field_name("name")
            .and_then(|n| n.utf8_text(source).ok())
            == Some("Override")
}

#[derive(Default)]
pub(crate) struct OverrideMethods {
    java_simple: bool,
}

impl OverrideMethods {
    pub(crate) fn for_file(
        root: Node<'_>,
        source: &[u8],
        lang: LangId,
        project: Option<JavaOverrideProject<'_>>,
    ) -> Self {
        let java_simple = lang == LangId::Java
            && !root.has_error()
            && memchr::memmem::find(source, b"Override").is_some()
            && resolves_java_override(root, source, project);
        Self { java_simple }
    }

    pub(crate) fn contains(
        &self,
        root: Node,
        source: &[u8],
        lang_id: LangId,
        symbol_range: &Range,
    ) -> bool {
        let Some(node) = node_for_symbol_range(root, symbol_range) else {
            return false;
        };
        let Some(decl) = find_method_declaration_for_override(node) else {
            return false;
        };
        match lang_id {
            LangId::Java => {
                declaration_has_java_override_annotation(decl, source, self.java_simple)
            }
            LangId::Kotlin | LangId::Swift | LangId::CSharp | LangId::Typescript | LangId::Tsx => {
                declaration_has_override_modifier(decl, source)
            }
            _ => false,
        }
    }
}

fn resolves_java_override(
    root: Node<'_>,
    source: &[u8],
    project: Option<JavaOverrideProject<'_>>,
) -> bool {
    let mut used = false;
    if any_node(root, Children::Named, |node| {
        if matches!(node.kind(), "marker_annotation" | "annotation") {
            used |= node
                .child_by_field_name("name")
                .and_then(|n| n.utf8_text(source).ok())
                == Some("Override");
        }
        declares_override(node, source)
    }) || !used
    {
        return false;
    }
    let mut explicit = false;
    let mut ambiguous = false;
    for import in root
        .named_children(&mut root.walk())
        .filter(|n| n.kind() == "import_declaration")
    {
        let Some(path) = declaration_path(import, source) else {
            return false;
        };
        if import
            .named_children(&mut import.walk())
            .any(|n| n.kind() == "asterisk")
        {
            ambiguous |= path != "java.lang";
        } else if path.rsplit('.').next() == Some("Override") {
            if path != "java.lang.Override" {
                return false;
            }
            explicit = true;
        }
    }
    // 単一型 import は他ファイルの同一パッケージの型より優先される。
    explicit
        || project.is_none_or(|p| {
            !ambiguous && java_package(root, source).is_some_and(|pkg| p.is_unshadowed(&pkg))
        })
}

fn declaration_has_java_override_annotation(decl: Node, source: &[u8], simple: bool) -> bool {
    let mut cursor = decl.walk();
    for child in decl.children(&mut cursor) {
        if child.kind() != "modifiers" {
            continue;
        }
        for annot in child.named_children(&mut child.walk()) {
            if !matches!(annot.kind(), "marker_annotation" | "annotation")
                || annot
                    .child_by_field_name("arguments")
                    .is_some_and(|args| args.named_child_count() != 0)
            {
                continue;
            }
            if let Some(name) = annot
                .child_by_field_name("name")
                .and_then(|node| java_path(node, source))
                && (name == "java.lang.Override" || (simple && name == "Override"))
            {
                return true;
            }
        }
    }
    false
}

/// 指定キーワードがトークン境界（英数字・アンダースコア以外）で囲まれて現れるかを判定する。
pub(super) fn contains_keyword(text: &str, keyword: &str) -> bool {
    let bytes = text.as_bytes();
    let kw = keyword.as_bytes();
    if bytes.len() < kw.len() {
        return false;
    }
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut i = 0;
    while i + kw.len() <= bytes.len() {
        if &bytes[i..i + kw.len()] == kw {
            let before_ok = i == 0 || !is_word(bytes[i - 1]);
            let after_ok = i + kw.len() == bytes.len() || !is_word(bytes[i + kw.len()]);
            if before_ok && after_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}
