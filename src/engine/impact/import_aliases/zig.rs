//! Zig の `const conv = @import("rates.zig").convert;`。

use std::path::{Path, PathBuf};

use tree_sitter::Node;

use super::{AliasImport, Changed, Position, Sources, Uses};
use crate::engine::tree_walk::{Children, any_node};
use crate::language::LangId;

/// `@import` と、値をほかの宣言に渡すだけの `const` をたどる回数の上限。
const MAX_STEPS: usize = 64;

/// メンバーを持つ型。
const CONTAINERS: &[&str] = &[
    "struct_declaration",
    "enum_declaration",
    "union_declaration",
    "opaque_declaration",
];

/// ほかの宣言を渡さない値。
const OWN_VALUES: &[&str] = &[
    "integer",
    "float",
    "boolean",
    "character",
    "string",
    "multiline_string",
    "builtin_type",
    "error_set_declaration",
    "struct_initializer",
    "anonymous_struct_initializer",
];

/// 直下の識別子が、宣言した名前かラベルのノード。
const DECLARATIONS: &[&str] = &[
    "payload",
    "block_label",
    "break_label",
    "error_set_declaration",
    "test_declaration",
];

/// `@import("rates.zig").Rates.convert` の、かっこの中と、後ろに並べた名前。
pub(super) struct Origin<'a> {
    path: &'a str,
    names: Vec<&'a str>,
}

pub(super) fn read<'a>(
    ancestors: &[Node<'_>],
    name: Node<'_>,
    source: &'a [u8],
) -> Option<AliasImport<'a>> {
    let mut outer = ancestors.iter().rev().copied();
    let mut value = outer.next().filter(|value| is_member(name, *value))?;
    let (Base::Import(path), names) = chain(value, source)? else {
        return None;
    };
    // 取り込み先を `if` と `switch` で選ぶ宣言も、同じ別名を付ける。
    let declaration = loop {
        let parent = outer.next()?;
        match parent.kind() {
            "if_expression" if parent.child_by_field_name("condition") != Some(value) => {}
            "switch_expression" | "switch_case" => {}
            "variable_declaration" => break parent,
            _ => return None,
        }
        value = parent;
    };
    let local = declared(declaration)?.utf8_text(source).ok()?;
    (names.last() != Some(&local)).then_some(AliasImport {
        local: local.into(),
        // Zig は、見えている名前と同じ名前をその中で宣言できない。
        scope: outer.next()?.byte_range(),
        origin: super::Origin::Zig(Origin { path, names }),
    })
}

/// `const conv = @import("rates.zig").convert;` の `convert` を渡すと、宣言した `conv` を返す。型を書いた宣言と、
/// `if` や `&` を挟む宣言は、取り込んだ値を使う式なので `None`。
pub(crate) fn imported_as<'tree>(name: Node<'tree>, source: &[u8]) -> Option<Node<'tree>> {
    let value = name.parent().filter(|value| is_member(name, *value))?;
    let declaration = value
        .parent()
        .filter(|parent| parent.kind() == "variable_declaration")?;
    if !matches!(chain(value, source)?.0, Base::Import(_)) {
        return None;
    }
    let mut cursor = declaration.walk();
    let mut children = declaration
        .children(&mut cursor)
        .filter(|child| !child.is_extra());
    children.find(|child| child.kind() == "const")?;
    let local = children.next()?;
    (children.next()?.kind() == "=" && children.next() == Some(value)).then_some(local)
}

impl Origin<'_> {
    pub(super) fn uses(
        &self,
        importer: &str,
        changed: &Changed<'_>,
        sources: &mut Sources<'_>,
    ) -> Option<Uses> {
        (changed.lang == LangId::Zig
            && self.may_reach(importer, changed.path, changed.member, sources))
        .then_some(Uses {
            call: false,
            member: false,
            name: true,
        })
    }

    /// ファイル `importer` の import が、`changed` で変えた宣言に着きうるか。別の宣言に着くと分かるときだけ偽。
    fn may_reach(
        &self,
        importer: &str,
        changed: &str,
        member: Option<bool>,
        sources: &mut Sources<'_>,
    ) -> bool {
        let folder = sources.dir.join(importer);
        let Some(folder) = folder.parent() else {
            return true;
        };
        let target = Target {
            file: sources.dir.join(changed),
            member,
        };
        if is_outside(self.path) {
            false
        } else if self.path.ends_with(".zig") {
            target.trace(folder.join(self.path), &self.names, sources) != Reached::Other
        } else {
            target.may_be_in_module(folder, &self.names, sources)
        }
    }
}

/// 標準ライブラリかデータのファイルで、変えた宣言を持たない `@import` か。
fn is_outside(path: &str) -> bool {
    matches!(path, "std" | "builtin") || path.ends_with(".zon")
}

/// たどった先。
#[derive(Debug, PartialEq)]
enum Reached {
    Changed,
    Other,
    /// その名前の宣言が無い。
    Missing,
    Unknown,
}

/// 変えた宣言のあるファイル。
struct Target {
    file: PathBuf,
    member: Option<bool>,
}

impl Target {
    /// `file` から `names` をたどる。
    fn trace(&self, mut file: PathBuf, names: &[&str], sources: &mut Sources<'_>) -> Reached {
        let real = |path: &Path| path.canonicalize().ok();
        let (Some(root), Some(changed)) = (real(sources.dir), real(&self.file)) else {
            return Reached::Unknown;
        };
        let mut names: Vec<_> = names.iter().rev().map(|name| (*name).to_owned()).collect();
        for _ in 0..MAX_STEPS {
            let Some(path) = real(&file) else {
                return Reached::Unknown;
            };
            if !path.starts_with(&root) {
                return Reached::Other;
            }
            let is_changed = path == changed;
            let Some((tree, source, _)) = sources.parse(&path) else {
                return Reached::Unknown;
            };
            match look_up(tree.root_node(), source, &mut names, is_changed) {
                Found::Declared { in_type } => {
                    let same = self.member.is_none_or(|member| member == in_type);
                    return if is_changed && same {
                        Reached::Changed
                    } else {
                        Reached::Other
                    };
                }
                Found::Import(next) if is_outside(&next) => return Reached::Other,
                Found::Import(next) if next.ends_with(".zig") => {
                    file = path.parent().unwrap_or(&root).join(next);
                }
                Found::Missing => return Reached::Missing,
                Found::Import(_) | Found::Unknown => return Reached::Unknown,
            }
        }
        Reached::Unknown
    }

    /// モジュールの名前で取り込む宣言が、変えた宣言でありうるか。モジュールのファイルは build.zig が決めるので、
    /// `folder` から外側の build.zig に書いたファイルをたどる。ファイルを読み取れなければ、ありうるとみなす。
    fn may_be_in_module(&self, folder: &Path, names: &[&str], sources: &mut Sources<'_>) -> bool {
        let root = sources.dir;
        let mut has_build = false;
        for folder in folder
            .ancestors()
            .take_while(|folder| folder.starts_with(root))
        {
            let build = folder.join("build.zig");
            if !build.is_file() {
                continue;
            }
            has_build = true;
            let files = sources
                .parse(&build)
                .and_then(|(tree, source, _)| module_files(tree.root_node(), source));
            let Some(files) = files else {
                return true;
            };
            for file in files {
                let reached = self.trace(folder.join(file), names, sources);
                if !matches!(reached, Reached::Other | Reached::Missing) {
                    return true;
                }
            }
        }
        !has_build
    }
}

/// build.zig に書いた Zig のファイル。1 つも無いか、処理を別のファイルに分けていれば `None`。
fn module_files(build: Node<'_>, source: &[u8]) -> Option<Vec<String>> {
    let mut files = Vec::new();
    let is_split = any_node(build, Children::Named, |node| {
        if node.kind() == "string_content"
            && let Ok(path) = node.utf8_text(source)
            && path.ends_with(".zig")
        {
            files.push(path.to_owned());
        }
        node.kind() == "builtin_function"
            && matches!(chain(node, source), Some((Base::Import(path), _)) if path.ends_with(".zig"))
    });
    (!is_split && !files.is_empty()).then_some(files)
}

/// 1 つのファイルの中で名前をたどった先。
enum Found {
    /// この中の宣言。`in_type` は、型のメンバーか。
    Declared {
        in_type: bool,
    },
    /// 別のファイル。残りの名前は、そこでたどる。
    Import(String),
    Missing,
    Unknown,
}

/// `root` のファイルで `names` を後ろから順にたどる。`stop` なら、値を別の宣言から受け取る宣言でも止まる。
fn look_up(root: Node<'_>, source: &[u8], names: &mut Vec<String>, stop: bool) -> Found {
    let mut container = root;
    let mut in_type = false;
    for _ in 0..MAX_STEPS {
        let Some(name) = names.pop() else {
            // `pub const Rates = @import("Rates.zig");` の、ファイルそのもの。
            return if stop {
                Found::Unknown
            } else {
                Found::Declared { in_type }
            };
        };
        let Some(member) = member(container, &name, source) else {
            return if has_hidden_members(container) {
                Found::Unknown
            } else {
                Found::Missing
            };
        };
        if names.is_empty() && (stop || member.kind() == "function_declaration") {
            return Found::Declared { in_type };
        }
        let Some(value) = initializer(member) else {
            return Found::Unknown;
        };
        let is_container = CONTAINERS.contains(&value.kind());
        if names.is_empty() && (is_container || OWN_VALUES.contains(&value.kind())) {
            return Found::Declared { in_type };
        }
        if is_container {
            container = value;
            in_type = true;
            continue;
        }
        let Some((base, members)) = chain(value, source) else {
            return Found::Unknown;
        };
        names.extend(members.into_iter().rev().map(str::to_owned));
        match base {
            Base::Import(path) => return Found::Import(path.to_owned()),
            Base::Name(name) => names.push(name.to_owned()),
        }
        container = root;
        in_type = false;
    }
    Found::Unknown
}

/// `container` の直下の、`name` の宣言。
fn member<'tree>(container: Node<'tree>, name: &str, source: &[u8]) -> Option<Node<'tree>> {
    let mut cursor = container.walk();
    container.named_children(&mut cursor).find(|member| {
        let declared = match member.kind() {
            "function_declaration" => member.child_by_field_name("name"),
            "variable_declaration" => declared(*member),
            _ => None,
        };
        declared.is_some_and(|declared| declared.utf8_text(source) == Ok(name))
    })
}

/// `usingnamespace` か構文エラーがあり、見えないメンバーがありうるか。
fn has_hidden_members(container: Node<'_>) -> bool {
    let mut cursor = container.walk();
    container.has_error()
        || container
            .named_children(&mut cursor)
            .any(|member| member.kind() == "using_namespace_declaration")
}

/// `const` か `var` の直後の、宣言した名前。代入の文では `None`。
fn declared(declaration: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = declaration.walk();
    let mut children = declaration.children(&mut cursor);
    children.find(|child| matches!(child.kind(), "const" | "var"))?;
    children.find(|child| !child.is_extra())
}

/// 宣言の `=` の右辺。
fn initializer(declaration: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = declaration.walk();
    let mut children = declaration.children(&mut cursor);
    children.find(|child| child.kind() == "=")?;
    children.find(|child| !child.is_extra())
}

/// 点でつないだ式の先頭。
enum Base<'a> {
    Import(&'a str),
    Name(&'a str),
}

/// `@import("rates.zig").Rates.convert` と `rates.Rates.convert` を、先頭と、続く名前に分ける。
fn chain<'a>(mut value: Node<'_>, source: &'a [u8]) -> Option<(Base<'a>, Vec<&'a str>)> {
    let mut names = Vec::new();
    while value.kind() == "field_expression" {
        let member = value.child_by_field_name("member")?;
        names.push(member.utf8_text(source).ok()?);
        value = value.child_by_field_name("object")?;
    }
    names.reverse();
    let base = match value.kind() {
        "identifier" => Base::Name(value.utf8_text(source).ok()?),
        "builtin_function" if source[value.named_child(0)?.byte_range()] == *b"@import" => {
            let path = value.named_child(1)?.named_child(0)?;
            let content = path.named_child(0).filter(|_| path.kind() == "string")?;
            Base::Import(content.utf8_text(source).ok()?)
        }
        _ => return None,
    };
    Some((base, names))
}

fn is_member(node: Node<'_>, parent: Node<'_>) -> bool {
    parent.kind() == "field_expression" && parent.child_by_field_name("member") == Some(node)
}

/// 別名と同じ綴りの識別子 `node` の使われ方。変えた宣言を指さない名前なら `None`。`outer` は `parent` の親。
pub(super) fn position(
    node: Node<'_>,
    parent: Node<'_>,
    outer: Option<Node<'_>>,
) -> Option<Position> {
    let is_name = || parent.child_by_field_name("name") == Some(node);
    let names_another = match parent.kind() {
        kind if DECLARATIONS.contains(&kind) => true,
        "field_expression" => is_member(node, parent),
        "field_initializer" => parent.named_child(0) == Some(node),
        "function_declaration" | "function_signature" | "parameter" => is_name(),
        // `struct { R, u32 }` の `R` は、名前の無いフィールドの型。
        "container_field" => {
            is_name()
                && (parent.child_by_field_name("type").is_some()
                    || outer.is_none_or(|outer| outer.kind() != "struct_declaration"))
        }
        "variable_declaration" => is_declared(node, parent),
        _ => false,
    };
    (!names_another).then_some(Position::Name)
}

/// `const a, const b = pair;` の `a` か `b` か。
fn is_declared(node: Node<'_>, declaration: Node<'_>) -> bool {
    let mut cursor = declaration.walk();
    let mut after_keyword = false;
    for child in declaration.children(&mut cursor) {
        if child == node {
            return after_keyword;
        }
        if !child.is_extra() {
            after_keyword = matches!(child.kind(), "const" | "var");
        }
    }
    false
}

#[cfg(test)]
pub(super) fn node_kinds() -> Vec<&'static str> {
    [CONTAINERS, OWN_VALUES, DECLARATIONS]
        .concat()
        .into_iter()
        .chain([
            "builtin_function",
            "container_field",
            "field_expression",
            "field_initializer",
            "function_declaration",
            "function_signature",
            "identifier",
            "if_expression",
            "parameter",
            "string_content",
            "switch_case",
            "switch_expression",
            "using_namespace_declaration",
            "variable_declaration",
        ])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;
    use lru::LruCache;

    const RATES: &str = "pub fn convert(amount: u32) u32 {\n    return amount;\n}\n\npub const Rates = struct {\n    pub fn convert(amount: u32) u32 {\n        return amount;\n    }\n};\n";

    /// `src/report.zig` の `@import(path).<names>` が、変えた `src/rates.zig` の宣言でありうるか。
    fn may_reach(files: &[(&str, &str)], path: &str, names: &[&str], member: Option<bool>) -> bool {
        let dir = tempfile::tempdir().unwrap();
        for (file, content) in files.iter().copied().chain([("src/rates.zig", RATES)]) {
            let file = dir.path().join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, content).unwrap();
        }
        let origin = Origin {
            path,
            names: names.to_vec(),
        };
        let mut parsed = LruCache::unbounded();
        let mut sources = Sources::new(dir.path(), &mut parsed);
        origin.may_reach("src/report.zig", "src/rates.zig", member, &mut sources)
    }

    #[test]
    fn zig_imports_reach_the_changed_file_through_other_files() {
        const OTHER: &str = "pub fn convert(amount: u32) u32 {\n    return amount;\n}\n\npub const Rates = struct {\n    pub fn convert() void {}\n};\n";
        for (content, names, expected) in [
            // 値をそのまま渡す宣言をたどる。
            (
                "pub const convert = @import(\"rates.zig\").convert;\n",
                &["convert"][..],
                true,
            ),
            (
                "pub const rates = @import(\"rates.zig\");\n",
                &["rates", "convert"],
                true,
            ),
            (
                "const rates = @import(\"rates.zig\");\npub const convert = rates.convert;\n",
                &["convert"],
                true,
            ),
            (
                "pub const Rates = @import(\"rates.zig\").Rates;\n",
                &["Rates", "convert"],
                true,
            ),
            (
                "pub const Book = struct {\n    pub const convert = @import(\"rates.zig\").convert;\n};\n",
                &["Book", "convert"],
                true,
            ),
            (
                "const Book = struct {\n    pub const rates = @import(\"rates.zig\");\n};\npub const Rates = Book.rates;\n",
                &["Rates", "convert"],
                true,
            ),
            (
                "pub const convert = @import(\"other.zig\").convert;\n",
                &["convert"],
                false,
            ),
            (
                "pub const Rates = @import(\"other.zig\").Rates;\n",
                &["Rates", "convert"],
                false,
            ),
            // 自分で定義している宣言。
            (OTHER, &["convert"], false),
            (OTHER, &["Rates", "convert"], false),
            (
                "pub const convert = struct { rate: u32 };\n",
                &["convert"],
                false,
            ),
            ("pub const convert: u32 = 3;\n", &["convert"], false),
            (
                "pub const convert = @import(\"other.zig\");\n",
                &["convert"],
                false,
            ),
            (
                "const std = @import(\"std\");\npub const convert = std.math.convert;\n",
                &["convert"],
                false,
            ),
            // 何を渡すかを決められない宣言。
            (
                "pub const convert = if (fast) other else @import(\"rates.zig\").convert;\n",
                &["convert"],
                true,
            ),
            (
                "pub const convert = &@import(\"rates.zig\").convert;\n",
                &["convert"],
                true,
            ),
            (
                "pub usingnamespace @import(\"rates.zig\");\n",
                &["convert"],
                true,
            ),
            ("pub const convert = convert;\n", &["convert"], true),
            ("pub fn other() void {}\n", &["convert"], true),
            ("fn broken( {\n", &["convert"], true),
            (
                "pub const convert = @import(\"missing.zig\").convert;\n",
                &["convert"],
                true,
            ),
        ] {
            let files = [("src/lib.zig", content), ("src/other.zig", OTHER)];
            assert_eq!(
                may_reach(&files, "lib.zig", names, None),
                expected,
                "{content}"
            );
        }
    }

    #[test]
    fn zig_import_declarations_name_the_imported_function() {
        for (declaration, expected) in [
            ("const conv = @import(\"rates.zig\").convert;", Some("conv")),
            (
                "pub const conv = @import(\"rates.zig\").Rates.convert;",
                Some("conv"),
            ),
            (
                "const convert = @import(\"rates.zig\").convert;",
                Some("convert"),
            ),
            // 型か式を書いた宣言は、関数の値を使う。
            (
                "const conv: fn (u32) u32 = @import(\"rates.zig\").convert;",
                None,
            ),
            ("const conv = &@import(\"rates.zig\").convert;", None),
            (
                "const conv = if (fast) @import(\"rates.zig\").convert else other;",
                None,
            ),
            ("var conv = @import(\"rates.zig\").convert;", None),
            ("const conv = rates.convert;", None),
            ("const rate = @import(\"rates.zig\").convert.rate;", None),
            ("const rate = @import(\"rates.zig\").convert(1);", None),
        ] {
            let tree = parser::parse_source(declaration.as_bytes(), LangId::Zig).unwrap();
            assert!(!tree.root_node().has_error(), "{declaration}");
            let start = declaration.rfind("convert").unwrap();
            let name = tree
                .root_node()
                .descendant_for_byte_range(start, start + "convert".len())
                .unwrap();
            let local = imported_as(name, declaration.as_bytes());
            let local = local.map(|local| local.utf8_text(declaration.as_bytes()).unwrap());
            assert_eq!(local, expected, "{declaration}");
        }
    }

    #[test]
    fn zig_import_paths_start_at_the_importing_file() {
        let other = [("rates.zig", RATES), ("src/web/rates.zig", RATES)];
        for (path, expected) in [
            ("rates.zig", true),
            ("./rates.zig", true),
            ("../src/rates.zig", true),
            ("../rates.zig", false),
            ("web/rates.zig", false),
            // 消したか移したファイル。
            ("old/rates.zig", true),
            ("std", false),
            ("builtin", false),
            ("rates.zon", false),
        ] {
            assert_eq!(
                may_reach(&other, path, &["convert"], None),
                expected,
                "{path}"
            );
        }
        // 変えたのがメンバーか直下の関数かで、取り込む名前を分ける。
        for (names, member, expected) in [
            (&["convert"][..], Some(false), true),
            (&["convert"], Some(true), false),
            (&["Rates", "convert"], Some(false), false),
            (&["Rates", "convert"], Some(true), true),
        ] {
            assert_eq!(
                may_reach(&[], "rates.zig", names, member),
                expected,
                "{names:?}"
            );
        }
    }

    #[test]
    fn zig_modules_start_at_the_files_in_build_zig() {
        const BUILD: &str = "pub fn build(b: *std.Build) void {\n    _ = b.addModule(\"shop\", .{ .root_source_file = b.path(\"src/root.zig\") });\n}\n";
        const ROOT: &str = "pub const convert = @import(\"rates.zig\").convert;\n";
        const NONE: &str = "pub fn other() void {}\n";
        let near = BUILD.replace("src/root", "rates");
        let split = format!("const modules = @import(\"build/modules.zig\");\n{BUILD}");
        for (files, expected) in [
            // build.zig が無ければ、どのファイルか分からない。
            (&[][..], true),
            (&[("build.zig", BUILD), ("src/root.zig", ROOT)], true),
            (&[("build.zig", BUILD), ("src/root.zig", NONE)], false),
            (
                &[
                    ("build.zig", BUILD),
                    ("src/root.zig", "pub fn convert() void {}\n"),
                ],
                false,
            ),
            (&[("src/build.zig", near.as_str())], true),
            // build.zig だけでは、ファイルを読み取れない。
            (&[("build.zig", NONE), ("src/root.zig", NONE)], true),
            (
                &[("build.zig", split.as_str()), ("src/root.zig", NONE)],
                true,
            ),
        ] {
            assert_eq!(
                may_reach(files, "shop", &["convert"], None),
                expected,
                "{files:?}"
            );
        }
    }
}
