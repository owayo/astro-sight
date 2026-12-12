//! 在庫の基本の集合から外れたファイル (ignore したファイルと隠しファイル) を、1 回の検出で 1 回
//! だけ流して読み、在庫に加えるかを決める材料と、監査の結果を集める (Issue #208)。
//!
//! - どのファイルも、候補の関数名と宣言のファイルを指す名前が、識別子の単語か escape で現れるかを
//!   記録する
//! - TS 系のファイル (`.d.ts` を含む) は解析して、依存の指定子 (import・`export … from`・
//!   `import()` (型の位置を含む)・`require()`・`import x = require()`・`declare module`・
//!   triple-slash の reference) を集める
//! - 監査のために、JSX の宣言・pragma・`declare`・reference の印か、識別子の escape がある
//!   TS / JS 系のファイルを解析して調べる
//! - JS 系のファイルは、JSDoc に `import` を書き得る印があれば解析して、JSDoc の import
//!   ([`jsdoc_may_import`]) の有無を調べる (設定によらない)

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use tree_sitter::Node;

use super::module_targets::{directory_may_redirect, may_name};
use super::repository_audit::{
    ModuleResolution, OutsideSource, PackageBoundary, audit_source, has_module_marker,
    in_unscanned_directory, is_declaration_file, normalize_lexically, reference_attribute,
    reference_attributes, resolve_module,
};
use super::source_scan::{Budget, Needle, Needles, Scan, scan_file};
use crate::commands::dead_code_default_liveness::static_specifier;
use crate::engine::parser::{self, SourceBuf};
use crate::engine::tree_walk::{Children, Walk, any_node, walk_preorder};
use crate::git_support::{TreeView, normalize_workspace_separators};
use crate::language::LangId;

/// 解析する在庫の外のファイル 1 つの上限。
const MAX_PARSED_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// 依存の指定子を持ち得る TS 系のファイルの印。先頭の `import` は、JSDoc の印
/// ([`Marks::jsdoc`]) にも使う。
const DEPENDENCY_MARKERS: [&str; 4] = ["import", "require", "from", "declare"];
const _: () = assert!(matches!(DEPENDENCY_MARKERS[0].as_bytes(), b"import"));
/// JSDoc の始まりと、escape の始まり。JSDoc に `import` を書くには、`/**` と、`import` か
/// `\u` が要る。
const JSDOC_MARKERS: [&str; 2] = ["/**", "\\u"];
/// 監査で調べる印 (大文字小文字を区別するもの)。
const AUDIT_MARKERS: [&str; 2] = ["JSX", "declare"];
/// 監査で調べる印 (大文字小文字を区別しないもの)。`<reference` は依存の印でもある。
const AUDIT_MARKERS_IGNORE_CASE: [&str; 2] = ["@jsx", "<reference"];
/// 宣言ファイルだけで調べる印。宣言ファイルは `declare` を省いた `module "react" { … }` も書ける。
const DECLARATION_MARKER: &str = "module";

/// 依存と監査の印の needle。順に [`DEPENDENCY_MARKERS`]・[`AUDIT_MARKERS`]・
/// [`AUDIT_MARKERS_IGNORE_CASE`]・[`DECLARATION_MARKER`]・[`JSDOC_MARKERS`]。
fn marker_needles() -> impl Iterator<Item = Needle> {
    DEPENDENCY_MARKERS
        .iter()
        .chain(AUDIT_MARKERS.iter())
        .map(|marker| Needle::text(marker))
        .chain(
            AUDIT_MARKERS_IGNORE_CASE
                .iter()
                .map(|marker| Needle::ignore_case(marker)),
        )
        .chain(std::iter::once(Needle::text(DECLARATION_MARKER)))
        .chain(JSDOC_MARKERS.iter().map(|marker| Needle::text(marker)))
}

/// [`marker_needles`] を `start` 番から並べた scan の、印の見つかり方。
struct Marks {
    /// 依存の指定子を持ち得る。
    dependency: bool,
    /// 解析して監査する。
    audit: bool,
    /// JSDoc に `import` を書き得る (`/**` と、`import` か `\u` がある)。
    jsdoc: bool,
}

impl Marks {
    fn read(scan: &Scan, start: usize, relative: &str) -> Self {
        let audit = start + DEPENDENCY_MARKERS.len();
        let declaration = audit + AUDIT_MARKERS.len() + AUDIT_MARKERS_IGNORE_CASE.len();
        let jsdoc = declaration + 1;
        Self {
            dependency: (start..audit).any(|index| scan.found(index))
                || scan.found(declaration - 1),
            audit: (audit..declaration).any(|index| scan.found(index))
                || (is_declaration_file(relative) && scan.found(declaration))
                || scan.escapes_identifier(),
            // `start` 番は `import` (依存の印の先頭)。
            jsdoc: scan.found(jsdoc) && (scan.found(start) || scan.found(jsdoc + 1)),
        }
    }
}

/// `lang` のファイルの指定子が、TypeScript のプログラムにファイルを取り込み得るか。JS 系のファイルは、
/// どれかの設定が `allowJs`・`checkJs` を有効にしたときだけプログラムに入る。
pub(super) fn checks_specifiers(lang: LangId, allow_js: bool) -> bool {
    matches!(lang, LangId::Typescript | LangId::Tsx) || allow_js
}

/// 在庫の外のファイルを読んで解析する。1 ファイルの上限か、解析する量の残りを超えるとき・
/// 読めないときは None。
pub(super) fn parse_outside(
    path: &Path,
    budget: &Budget,
) -> Option<(SourceBuf, tree_sitter::Tree)> {
    let size = std::fs::metadata(path).ok()?.len();
    if size > MAX_PARSED_FILE_BYTES || !budget.take_parse(size) {
        return None;
    }
    let utf8 = camino::Utf8Path::from_path(path)?;
    let text = parser::read_file(utf8).ok()?;
    let (tree, _) = parser::parse_file(utf8, &text).ok()?;
    Some((text, tree))
}

/// `sources` のうち、監査の印 (JSX の宣言・pragma・`declare`・reference・宣言ファイルの
/// `module`) か識別子の escape がある TS / JS 系のファイルと、TypeScript のプログラムに入り得て依存の
/// 印があるファイルを解析して、監査と、指定子が解析するディレクトリの外を指さないか
/// ([`reaches_outside`]) を確かめる。埋め込みのソースは、在庫の外の走査と同じく監査しない。
/// 読めない・解析できないファイルがあるとき、読む量か解析する量の残りを超えるときは None。
pub(super) fn audit_sources(
    root: &Path,
    sources: &[OutsideSource],
    packages: &PackageBoundary,
    allow_js: bool,
    budget: &Budget,
) -> Option<bool> {
    let needles = Needles::new(marker_needles().collect());
    for source in sources {
        let Some(lang) = source.lang else {
            continue;
        };
        let scan = scan_file(&source.path, &needles, budget)?;
        let marks = Marks::read(&scan, 0, &source.relative);
        let specifiers = marks.dependency && checks_specifiers(lang, allow_js);
        if !(marks.audit || specifiers) {
            continue;
        }
        let (text, tree) = parse_outside(&source.path, budget)?;
        let tree_root = tree.root_node();
        if tree_root.has_error() {
            return None;
        }
        if !audit_source(root, &source.relative, text.as_ref(), tree_root, packages)?
            || (specifiers
                && reaches_outside(
                    root,
                    &source.relative,
                    tree_root,
                    text.as_ref(),
                    lang == LangId::Javascript,
                    &|specifier| packages.bare_reaches_outside(specifier),
                ))
        {
            return Some(false);
        }
    }
    Some(true)
}

/// 依存の指定子。
#[derive(Debug, PartialEq, Eq)]
enum Dependency {
    /// 文字列で書いた指定子。
    Specifier(String),
    /// `/// <reference path>` (ファイルのディレクトリからのパス)。
    ReferencePath(String),
    /// `/// <reference types>`。
    ReferenceTypes(String),
    /// 静的に決められない依存 (`import(式)`・`require` の別名・`import.meta`・解析できない
    /// ファイルなど)。
    Unknown,
}

/// 依存の指定子の場所。
enum SpecifierSite<'tree> {
    /// 指定子を書く位置の式 (文字列でなければ静的に決められない)。None は `require` の別名や
    /// `import.meta` のように、指定子を決められない依存。
    Expression(Option<Node<'tree>>),
    /// コメント (`/// <reference …>` を読む)。
    Comment(Node<'tree>),
}

/// import・`export … from`・`import()` (型の位置を含む)・`require()`・`import x = require()`・
/// `declare module` (`*` を含むパターンの ambient module を除く) の指定子と、コメントを順に渡す。
fn visit_specifier_sites<'tree>(
    root: Node<'tree>,
    source: &[u8],
    mut visit: impl FnMut(SpecifierSite<'tree>),
) {
    let _ = walk_preorder(root, Children::All, |node, _| {
        match node.kind() {
            "import_statement" | "export_statement" => {
                if let Some(source_node) = node.child_by_field_name("source") {
                    visit(SpecifierSite::Expression(Some(source_node)));
                }
            }
            "import_require_clause" => {
                let mut cursor = node.walk();
                let string = node
                    .named_children(&mut cursor)
                    .find(|child| child.kind() == "string");
                visit(SpecifierSite::Expression(string));
            }
            "call_expression" => {
                let function = node.child_by_field_name("function");
                let loads = function.is_some_and(|function| {
                    function.kind() == "import"
                        || (function.kind() == "identifier"
                            && function.utf8_text(source).ok() == Some("require"))
                });
                if loads {
                    let first = node.child_by_field_name("arguments").and_then(|arguments| {
                        let mut cursor = arguments.walk();
                        arguments
                            .named_children(&mut cursor)
                            .find(|child| child.kind() != "comment")
                    });
                    visit(SpecifierSite::Expression(first));
                }
            }
            "identifier" if node.utf8_text(source).ok() == Some("require") => {
                let direct = node.parent().is_some_and(|parent| {
                    parent.kind() == "call_expression"
                        && parent
                            .child_by_field_name("function")
                            .is_some_and(|function| function.id() == node.id())
                });
                if !direct {
                    visit(SpecifierSite::Expression(None));
                }
            }
            "meta_property" => visit(SpecifierSite::Expression(None)),
            "module" | "internal_module" => {
                if let Some(name) = node
                    .child_by_field_name("name")
                    .filter(|name| name.kind() == "string")
                {
                    // `*` を含む名前はパターンの ambient module で、ファイルに解決される
                    // モジュールを変えない。
                    if !static_specifier(name, source).is_some_and(|name| name.contains('*')) {
                        visit(SpecifierSite::Expression(Some(name)));
                    }
                }
            }
            "comment" => visit(SpecifierSite::Comment(node)),
            _ => {}
        }
        ControlFlow::<(), Walk>::Continue(Walk::Descend)
    });
}

/// TS 系のファイルの依存の指定子を集める。
fn collect_dependencies(root: Node<'_>, source: &[u8]) -> Vec<Dependency> {
    let mut dependencies = Vec::new();
    let mut references = Vec::new();
    visit_specifier_sites(root, source, |site| match site {
        SpecifierSite::Expression(node) => dependencies.push(
            node.filter(|node| matches!(node.kind(), "string" | "template_string"))
                .and_then(|node| static_specifier(node, source))
                .map_or(Dependency::Unknown, |specifier| {
                    Dependency::Specifier(specifier.to_owned())
                }),
        ),
        SpecifierSite::Comment(node) => {
            let text = String::from_utf8_lossy(&source[node.byte_range()]);
            if let Some(attributes) = reference_attributes(&text) {
                let value = |name: &str| {
                    reference_attribute(attributes, name)
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned)
                };
                if let Some(types) = value("types") {
                    references.push(Dependency::ReferenceTypes(types));
                } else if let Some(path) = value("path") {
                    references.push(Dependency::ReferencePath(path));
                }
            }
        }
    });
    dependencies.extend(references);
    dependencies
}

/// `relative` (`dir` 相対) のファイル (構文木 `tree_root`) の指定子に、解析するディレクトリの外の
/// ファイルを TypeScript のプログラムへ取り込み得るものがあるか。外のファイルは監査しないので、
/// React の型を差し替え得る。`./`・`../` で始まる相対のパスと絶対パスは、字句の上で解いて外へ出れば
/// 数える。ほかの指定子 (パッケージ名や `paths` の別名) は `bare` で決める
/// ([`PackageBoundary::bare_reaches_outside`])。escape と行の継続 (`\`) は解かずに数える。式の
/// 指定子と、置換のある template は TypeScript が解決しないので数えない。`/// <reference path>` は
/// 監査 ([`audit_source`]) が見る。`javascript` (JS 系のファイル) なら、JSDoc の
/// `@import … from "…"`・`import("…")` 型も型の依存になるので、コメントの中のそれらの指定子も同じ
/// 規則で数える。
pub(super) fn reaches_outside(
    root: &Path,
    relative: &str,
    tree_root: Node<'_>,
    source: &[u8],
    javascript: bool,
    bare: &dyn Fn(&str) -> bool,
) -> bool {
    let directory = root.join(Path::new(relative).parent().unwrap_or(Path::new("")));
    let target = Specifiers {
        root,
        directory: &directory,
        bare,
    };
    let mut outside = false;
    visit_specifier_sites(tree_root, source, |site| match site {
        SpecifierSite::Expression(Some(node)) => {
            outside = outside || target.node_reaches_outside(node, source);
        }
        SpecifierSite::Comment(node) if javascript && !outside => {
            outside = target.comment_reaches_outside(&source[node.byte_range()]);
        }
        _ => {}
    });
    outside
}

/// 1 つのファイルの指定子を、外を指すかで調べる。
struct Specifiers<'a> {
    root: &'a Path,
    directory: &'a Path,
    bare: &'a dyn Fn(&str) -> bool,
}

impl Specifiers<'_> {
    fn node_reaches_outside(&self, node: Node<'_>, source: &[u8]) -> bool {
        if !matches!(node.kind(), "string" | "template_string") {
            return false;
        }
        let mut cursor = node.walk();
        if node
            .named_children(&mut cursor)
            .any(|child| child.kind() == "template_substitution")
        {
            return false;
        }
        node.utf8_text(source)
            .ok()
            .and_then(|text| text.get(1..text.len().checked_sub(1)?))
            .is_none_or(|text| self.text_reaches_outside(text))
    }

    /// JS のコメントの中の JSDoc の型の依存 (`@import … from "…"` と `import("…")` 型) の指定子が、
    /// 外を指すか。説明文の引用符 (`Don't` など) や出典の `from "URL"` に左右されないよう、`import(`
    /// の後ろと、`@import` のタグの中 (次のタグか、コメントの終わりまで) の単語の `from` の後ろの、
    /// 引用符で始まる文字列だけを読む (`@import { from } from "…"` のように、名前の `from` の後ろは
    /// 引用符で始まらない)。行頭の `*` (複数行の JSDoc) は空白と同じく読み飛ばす。閉じない文字列は
    /// 外を指し得るものとして数える。
    fn comment_reaches_outside(&self, comment: &[u8]) -> bool {
        let Ok(text) = std::str::from_utf8(comment) else {
            return true;
        };
        let mut rests: Vec<&str> = words_followed_by(text, "import")
            .into_iter()
            .filter_map(|rest| skip_jsdoc_space(rest).strip_prefix('('))
            .collect();
        for (index, tag) in text.match_indices("@import") {
            let tag_text = &text[index + tag.len()..];
            rests.extend(words_followed_by(jsdoc_tag(tag_text), "from"));
        }
        rests
            .into_iter()
            .filter_map(quoted_prefix)
            .any(|specifier| specifier.is_none_or(|specifier| self.text_reaches_outside(specifier)))
    }

    /// 指定子の文字列 `text` が外を指し得るか。
    fn text_reaches_outside(&self, text: &str) -> bool {
        if text.contains('\\') {
            return true;
        }
        let bytes = text.as_bytes();
        let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
        let relative =
            text == "." || text == ".." || text.starts_with("./") || text.starts_with("../");
        if relative || text.starts_with('/') || drive {
            let path = if relative {
                self.directory.join(text)
            } else {
                PathBuf::from(text)
            };
            // 走査しない node_modules・.git の中も、監査できない外として数える。
            return !normalize_lexically(&path).is_some_and(|path| {
                path.strip_prefix(self.root)
                    .is_ok_and(|inner| !in_unscanned_directory(inner))
            });
        }
        (self.bare)(text)
    }
}

/// JSDoc のタグの本文: 次のタグ (行頭か空白の後の `@`) の前か、コメントの終わりまで。
fn jsdoc_tag(text: &str) -> &str {
    let mut previous = ' ';
    for (index, character) in text.char_indices() {
        if character == '@' && (previous.is_whitespace() || previous == '*') {
            return &text[..index];
        }
        previous = character;
    }
    text
}

/// `text` の中の単語 `keyword` の、それぞれの後ろの部分。
fn words_followed_by<'a>(text: &'a str, keyword: &str) -> Vec<&'a str> {
    let identifier =
        |character: char| character.is_alphanumeric() || matches!(character, '_' | '$');
    text.match_indices(keyword)
        .filter_map(|(index, _)| {
            let before = text[..index].chars().next_back();
            let rest = &text[index + keyword.len()..];
            let next = rest.chars().next();
            (!before.is_some_and(identifier) && !next.is_some_and(identifier)).then_some(rest)
        })
        .collect()
}

/// 空白と、複数行の JSDoc の行頭の `*` を読み飛ばす。
fn skip_jsdoc_space(text: &str) -> &str {
    text.trim_start_matches(|character: char| character.is_whitespace() || character == '*')
}

/// 空白 (と JSDoc の行頭の `*`) の後ろが引用符で始まれば、閉じるまでの文字列 (閉じなければ
/// `Some(None)`)。
fn quoted_prefix(rest: &str) -> Option<Option<&str>> {
    let rest = skip_jsdoc_space(rest);
    let quote = rest
        .chars()
        .next()
        .filter(|character| matches!(character, '"' | '\'' | '`'))?;
    let body = &rest[1..];
    Some(body.find(quote).map(|end| &body[..end]))
}

/// JS 系のファイルの構文木の JSDoc (`/**` で始まり `/**/` でないコメント。TypeScript が JSDoc として
/// 読むもの) に、単語の `import` か escape の `\u` があるか。JSDoc の `import("…")` 型と `@import` の
/// タグは、値を受けた束縛の名前も型の名前も書かずに、モジュールの型からキーの集合を観測できる
/// (`typeof import("./m")` と `M[keyof M]`)。タグ名・引用符・`import` と `(` の間の空白や改行・行頭の
/// `*` に左右されないよう、どのモジュールを読むかは見ずに単語だけで決める。escape は解かずに数え、
/// 構文の誤りのある木はコメントを読み切れないので数える。
pub(super) fn jsdoc_may_import(root: Node<'_>, source: &[u8]) -> bool {
    root.has_error()
        || any_node(root, Children::All, |node| {
            node.kind() == "comment" && jsdoc_comment_imports(&source[node.byte_range()])
        })
}

/// 基本の在庫を作らない証明でも、同じ印と構文木の判定で JS の JSDoc を確かめる。
pub(super) fn sources_have_jsdoc_imports(sources: &[OutsideSource]) -> Option<bool> {
    let budget = Budget::new(super::source_scan::ScanLimits::DEFAULT);
    let needles = Needles::new(marker_needles().collect());
    for source in sources
        .iter()
        .filter(|source| source.lang == Some(LangId::Javascript))
    {
        let scan = scan_file(&source.path, &needles, &budget)?;
        if Marks::read(&scan, 0, &source.relative).jsdoc
            && file_may_have_jsdoc_imports(&source.path, &budget)
        {
            return Some(true);
        }
    }
    Some(false)
}

fn file_may_have_jsdoc_imports(path: &Path, budget: &Budget) -> bool {
    parse_outside(path, budget)
        .is_none_or(|(text, tree)| jsdoc_may_import(tree.root_node(), text.as_ref()))
}

fn jsdoc_comment_imports(comment: &[u8]) -> bool {
    if !comment.starts_with(b"/**") || comment.starts_with(b"/**/") {
        return false;
    }
    let identifier = |byte: &u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$');
    memchr::memmem::find(comment, b"\\u").is_some()
        || memchr::memmem::find_iter(comment, b"import").any(|index| {
            !index
                .checked_sub(1)
                .is_some_and(|before| identifier(&comment[before]))
                && !comment.get(index + b"import".len()).is_some_and(identifier)
        })
}

/// 宣言のファイルを指す指定子に現れる名前。拡張子より前のファイル名で、`index` ならディレクトリの
/// 名前 (ディレクトリが無ければ `index`)。
pub(super) fn module_word(target: &str) -> Option<&str> {
    let mut segments = target.rsplit('/');
    let file = segments.next()?;
    let stem = file.split('.').next()?;
    let word = if stem == "index" {
        segments.next().unwrap_or(stem)
    } else {
        stem
    };
    (!word.is_empty()).then_some(word)
}

/// 利用の式を持ち得る TS 系のファイルか (`.ts`・`.tsx`・`.mts`・`.cts`。宣言の `.d.ts` 系を除く)。
fn ts_expression_source(source: &OutsideSource) -> bool {
    let lower = source.relative.to_ascii_lowercase();
    matches!(source.lang, Some(LangId::Typescript | LangId::Tsx))
        && ![".d.ts", ".d.mts", ".d.cts"]
            .iter()
            .any(|suffix| lower.ends_with(suffix))
}

/// 在庫の外のファイル 1 つの事実。
struct OutsideFile {
    source: OutsideSource,
    scan: Scan,
    /// TS 系のファイル (と allowJs の JS 系のファイル) の依存の指定子。
    dependencies: Vec<Dependency>,
    /// `dependencies` が JS 系のファイルの通常の import・再 export から集めたもの (Issue #733)。
    script_dependencies: bool,
    /// 大域の宣言を持ち得る TS 系のファイル (module でないか `global` を含む。解析しなかったものを
    /// 含む)。
    global_capable: bool,
}

/// (語, 大文字小文字を区別しないか) → ファイルごとの出現。None は読めなかった・上限を超えた。
type LaterWords = HashMap<(String, bool), Option<Vec<bool>>>;

/// 在庫の外のファイルを 1 回流して読んだ結果。
pub(super) struct OutsideScan {
    root: PathBuf,
    /// 照合した語 (候補の関数名と、宣言のファイルを指す名前)。番号は needle の番号と同じ。
    words: Vec<String>,
    /// 同じ語を大文字小文字を区別せずに照合した needle の、最初の番号。
    folded_start: usize,
    files: Vec<OutsideFile>,
    /// 走査で照合しなかった語の、ファイルごとの出現。
    later_words: RefCell<LaterWords>,
    /// 外のファイルが JSX の型環境を差し替えていないか。監査できなかったら None。
    pub(super) jsx_standard: Option<bool>,
    /// 外の JS 系のファイルの JSDoc に `import` があり得るか ([`jsdoc_may_import`])。印のある JS を
    /// 読めない・解析できないときも true。
    pub(super) jsdoc_imports: bool,
}

impl OutsideScan {
    /// `sources` を流して読む。読めないファイルがある・読む量か解析する量の残りを超えるときは
    /// None (どの証明もしない)。`packages` が None なら監査はしない (`jsx_standard` は None)。
    pub(super) fn scan(
        root: &Path,
        sources: Vec<OutsideSource>,
        words: Vec<String>,
        packages: Option<&PackageBoundary>,
        allow_js: bool,
        budget: &Budget,
    ) -> Option<Self> {
        let marker_start = words.len();
        let folded_start = marker_start + marker_needles().count();
        let needles = Needles::new(
            words
                .iter()
                .map(|word| Needle::word(word))
                .chain(marker_needles())
                .chain(words.iter().map(|word| Needle::word_ignore_case(word)))
                .collect(),
        );
        let mut jsx_standard = packages.map(|_| true);
        let mut jsdoc_imports = false;
        let mut files = Vec::new();
        for source in sources {
            let scan = scan_file(&source.path, &needles, budget)?;
            let mut dependencies = Vec::new();
            let mut script_dependencies = false;
            let mut global_capable = false;
            if let Some(lang) = source.lang {
                let ts = matches!(lang, LangId::Typescript | LangId::Tsx);
                global_capable = ts;
                let marks = Marks::read(&scan, marker_start, &source.relative);
                let dependency_marked = marks.dependency;
                let audit_marked = marks.audit;
                // JS 系のファイルは、allowJs・checkJs で TypeScript のプログラムに入るときだけ、
                // 外を取り込む指定子を確かめる。
                let specifiers = dependency_marked && checks_specifiers(lang, allow_js);
                // JSDoc の import は、`// @ts-check` や TS が使う typedef でも型検査されるので
                // 設定によらず調べる。1 つ見つかれば、ほかのファイルは調べない。
                let jsdoc = lang == LangId::Javascript && marks.jsdoc && !jsdoc_imports;
                if (ts && dependency_marked) || audit_marked || specifiers {
                    let (text, tree) = parse_outside(&source.path, budget)?;
                    let tree_root = tree.root_node();
                    jsdoc_imports |= jsdoc && jsdoc_may_import(tree_root, text.as_ref());
                    if tree_root.has_error() {
                        jsx_standard = None;
                        dependencies.push(Dependency::Unknown);
                    } else {
                        if ts {
                            dependencies = collect_dependencies(tree_root, text.as_ref());
                            global_capable = !has_module_marker(tree_root)
                                || memchr::memmem::find(text.as_ref(), b"global").is_some();
                        } else if specifiers {
                            // allowJs の JS も、JSDoc に import が無くても、通常の namespace import・
                            // 再 export で読んだモジュールの型を JSDoc で観測できる (Issue #733)。
                            dependencies = collect_dependencies(tree_root, text.as_ref());
                            script_dependencies = true;
                        }
                        if let (Some(standard), Some(packages)) = (jsx_standard, packages) {
                            jsx_standard = audit_source(
                                root,
                                &source.relative,
                                text.as_ref(),
                                tree_root,
                                packages,
                            )
                            .map(|outside| {
                                standard
                                    && outside
                                    && !(specifiers
                                        && reaches_outside(
                                            root,
                                            &source.relative,
                                            tree_root,
                                            text.as_ref(),
                                            !ts,
                                            &|specifier| packages.bare_reaches_outside(specifier),
                                        ))
                            });
                        }
                    }
                } else if jsdoc {
                    // 読めない・解析の予算を超えるファイルも、import が無いとは決めない。
                    jsdoc_imports = file_may_have_jsdoc_imports(&source.path, budget);
                }
            }
            files.push(OutsideFile {
                source,
                scan,
                dependencies,
                script_dependencies,
                global_capable,
            });
        }
        Some(Self {
            root: root.to_path_buf(),
            words,
            folded_start,
            files,
            later_words: RefCell::new(HashMap::new()),
            jsx_standard,
            jsdoc_imports,
        })
    }

    /// 在庫の外のソース (テスト用)。
    #[cfg(test)]
    pub(super) fn sources(&self) -> impl Iterator<Item = &OutsideSource> {
        self.files.iter().map(|file| &file.source)
    }

    /// 大域の宣言を持ち得る TS 系のファイル。
    pub(super) fn global_sources(&self) -> impl Iterator<Item = &OutsideSource> {
        self.files
            .iter()
            .filter(|file| file.global_capable)
            .map(|file| &file.source)
    }

    /// ファイルごとの `word` の出現 (escape を含む)。`folded` なら大文字小文字を区別しない。走査で
    /// 照合しなかった語は、もう一度流して読む (読む量は検出の全体で共有する)。読めないときは None。
    fn mentions(&self, word: &str, folded: bool, budget: &Budget) -> Option<Vec<bool>> {
        let escaped = |file: &OutsideFile| {
            if folded {
                file.scan.escapes_any(&word.to_lowercase())
                    || file.scan.escapes_any(&word.to_uppercase())
            } else {
                file.scan.escapes_any(word)
            }
        };
        if let Some(index) = self.words.iter().position(|scanned| scanned == word) {
            let index = if folded {
                self.folded_start + index
            } else {
                index
            };
            return Some(
                self.files
                    .iter()
                    .map(|file| file.scan.found(index) || escaped(file))
                    .collect(),
            );
        }
        let key = (word.to_owned(), folded);
        if let Some(found) = self.later_words.borrow().get(&key) {
            return found.clone();
        }
        let needle = if folded {
            Needle::word_ignore_case(word)
        } else {
            Needle::word(word)
        };
        let needles = Needles::new(vec![needle]);
        let found = self
            .files
            .iter()
            .map(|file| {
                scan_file(&file.source.path, &needles, budget)
                    .map(|scan| scan.found_any() || escaped(file))
            })
            .collect::<Option<Vec<bool>>>();
        self.later_words.borrow_mut().insert(key, found.clone());
        found
    }

    /// 宣言のファイル `target` にある `name` のために、在庫に加えるファイルと、確かめるだけのものか
    /// (true)。名前 (宣言でない TS 系では宣言のファイルを指す名前も) が現れるファイルと、宣言のファイル
    /// に解決し得るか解決先を決められない依存を持つ TS 系のファイルは、従来どおり在庫に加える。
    /// 従来は選ばなかったファイル (package.json のあるディレクトリ・大文字小文字の違い・完全な名前で
    /// 宣言のファイルを読み得る依存、allowJs の JS の依存、大文字小文字だけが違うファイル名の語) は、
    /// 確かめるが、ほかのファイルの import の解決先には使わない (止める材料にだけ使う。Issue #733)。
    /// 埋め込みのソースに名前が現れる・読めないときは None。
    pub(super) fn selected(
        &self,
        name: &str,
        target: &str,
        packages: Option<&PackageBoundary>,
        budget: &Budget,
    ) -> Option<Vec<(&OutsideSource, bool)>> {
        let names = self.mentions(name, false, budget)?;
        let module = module_word(target).filter(|module| *module != name);
        let (modules, folded_modules) = match module {
            Some(module) => (
                Some(self.mentions(module, false, budget)?),
                Some(self.mentions(module, true, budget)?),
            ),
            None => (None, None),
        };
        let view = crate::git_support::tree_view(&self.root);
        let mut selected = Vec::new();
        for (index, file) in self.files.iter().enumerate() {
            let source = &file.source;
            let expression = ts_expression_source(source);
            let mentioned = names[index]
                || (expression && modules.as_ref().is_some_and(|modules| modules[index]));
            if mentioned {
                // 埋め込みのソースの中の利用は、構文を解析できないので証明しない。
                source.lang?;
                selected.push((source, false));
                continue;
            }
            let reach = file
                .dependencies
                .iter()
                .map(|dependency| {
                    may_reach(
                        dependency,
                        &self.root,
                        &view,
                        &source.relative,
                        target,
                        packages,
                    )
                })
                .max()
                .unwrap_or(Reach::No);
            if reach == Reach::Yes && !file.script_dependencies {
                selected.push((source, false));
            } else if reach != Reach::No
                || (expression
                    && folded_modules
                        .as_ref()
                        .is_some_and(|modules| modules[index]))
            {
                selected.push((source, true));
            }
        }
        Some(selected)
    }
}

/// 依存が宣言のファイルに解決され得るか。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Reach {
    No,
    /// 従来の解決では別のファイルだが、ディレクトリの package.json の入口、大文字小文字を区別しない
    /// ファイルシステム、拡張子を書いた指定子の完全な名前で、宣言のファイルを読み得る (Issue #733)。
    Possibly,
    /// 宣言のファイルに解決され得るか、解決先を決められない。
    Yes,
}

/// 依存が宣言のファイル `target` に解決され得るか。相対の指定子は、ファイル (拡張子の補完を
/// 含む)・ディレクトリの index の順に実際のファイルで解く。ディレクトリに package.json がある
/// (types・typings・main・typesVersions で何でも指せる) か、何も無ければ決められない。bare specifier
/// は `paths`・`baseUrl`・リポジトリの package で解く。registry の依存と決められず解決先も確かめ
/// られない依存も [`Reach::Yes`]。ほかのファイルに解決される指定子でも、import の指定子と
/// `/// <reference types>` のディレクトリに package.json がある (node10 は `proxy.js` より
/// ディレクトリの入口を選ぶ) か、TypeScript が読み得る名前が大文字小文字を区別せずに宣言のファイルに
/// 当たる (`./READER`・node10 の `./proxy.js` が読む `proxy.js.ts`) なら [`Reach::Possibly`]。
fn may_reach(
    dependency: &Dependency,
    root: &Path,
    view: &TreeView,
    importer: &str,
    target: &str,
    packages: Option<&PackageBoundary>,
) -> Reach {
    let relative = |specifier: &str, package_entry: bool| {
        let directory = matches!(specifier.rsplit('/').next(), Some("" | "." | ".."));
        let importer_directory = Path::new(importer).parent().unwrap_or(Path::new(""));
        // 途中で解析するディレクトリの外へ出て戻る指定子もあるので、最後の位置で決める。
        let Some(joined) = normalize_lexically(&root.join(importer_directory).join(specifier))
        else {
            return Reach::No;
        };
        // 解析するディレクトリの外のモジュールは、宣言のファイルではない。
        let Ok(inner) = joined.strip_prefix(root) else {
            return Reach::No;
        };
        if !matches!(
            resolve_module(root, &joined, directory, target),
            ModuleResolution::Elsewhere
        ) {
            return Reach::Yes;
        }
        let relative = normalize_workspace_separators(&inner.to_string_lossy());
        if (package_entry && directory_may_redirect(root, inner, view))
            || may_name(&relative, directory, target)
        {
            Reach::Possibly
        } else {
            Reach::No
        }
    };
    let bare = |specifier: &str| {
        if packages.is_none_or(|packages| packages.bare_may_reach(specifier, target)) {
            Reach::Yes
        } else {
            Reach::No
        }
    };
    match dependency {
        Dependency::Unknown => Reach::Yes,
        Dependency::Specifier(specifier) => {
            if specifier.starts_with("./")
                || specifier.starts_with("../")
                || matches!(specifier.as_str(), "." | "..")
            {
                relative(specifier, true)
            } else if specifier.starts_with('/') {
                Reach::Yes
            } else {
                bare(specifier)
            }
        }
        // reference の `path` はファイルの名前で、ディレクトリの package.json の入口を読まない。
        Dependency::ReferencePath(path) => {
            if path.starts_with('/') || path.contains('\\') {
                Reach::Yes
            } else if path.starts_with("./") || path.starts_with("../") {
                relative(path, false)
            } else {
                relative(&format!("./{path}"), false)
            }
        }
        Dependency::ReferenceTypes(types) => {
            if types.starts_with("./") || types.starts_with("../") {
                relative(types, true)
            } else if types.starts_with('/') {
                Reach::Yes
            } else {
                bare(types)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser::parse_source;

    #[test]
    fn outside_dependencies_cover_every_loading_form() {
        let source = br#"/// <reference path="../src/panel.tsx" />
/// <reference types="node" />
import * as m from "../src/panel";
import type { T } from "./types";
export * from "./barrel";
export { x } from "pkg/sub";
type A = typeof import("../src/a");
type B = import("../src/b").Props;
const c = import("./c");
import d = require("./d");
declare module "./e" {}
declare module "*.svg" {}
const f = require(name);
const g = require;
const h = import.meta.url;
const i = import(`./${name}`);
"#;
        let tree = parse_source(source, LangId::Typescript).unwrap();
        let dependencies = collect_dependencies(tree.root_node(), source);
        let specifier = |text: &str| Dependency::Specifier(text.to_owned());
        assert_eq!(
            dependencies,
            [
                specifier("../src/panel"),
                specifier("./types"),
                specifier("./barrel"),
                specifier("pkg/sub"),
                specifier("../src/a"),
                specifier("../src/b"),
                specifier("./c"),
                specifier("./d"),
                specifier("./e"),
                Dependency::Unknown,
                Dependency::Unknown,
                Dependency::Unknown,
                Dependency::Unknown,
                Dependency::ReferencePath("../src/panel.tsx".to_owned()),
                Dependency::ReferenceTypes("node".to_owned()),
            ]
        );
        assert_eq!(module_word("src/panel.tsx"), Some("panel"));
        assert_eq!(module_word("src/panel/index.tsx"), Some("panel"));
        assert_eq!(module_word("index.ts"), Some("index"));
        assert_eq!(module_word("src/panel.view.tsx"), Some("panel"));
    }

    #[test]
    fn jsdoc_imports_ignore_tags_quotes_and_line_breaks() {
        for (comment, expected) in [
            ("/** @typedef {typeof import(\"./reader\")} M */", true),
            ("/** @import * as NS from './reader' */", true),
            (
                "/**\n * @param {Parameters<typeof import\n *   (`./reader`).make>[0]} value\n */",
                true,
            ),
            ("/***@type {{a: import ('./reader').T}}*/", true),
            ("/** @type {typeof \\u0069mport('./reader')} */", true),
            ("/** @type {number} */", false),
            (
                "/** Imported, reimport and imports are other words. */",
                false,
            ),
            ("// @type {typeof import(\"./reader\")}", false),
            ("/* @type {typeof import(\"./reader\")} */", false),
            ("/**/", false),
        ] {
            let source = format!("{comment}\nexport const keys = 1;\n");
            let tree = parse_source(source.as_bytes(), LangId::Javascript).unwrap();
            assert!(!tree.root_node().has_error(), "{comment}");
            assert_eq!(
                jsdoc_may_import(tree.root_node(), source.as_bytes()),
                expected,
                "{comment}"
            );
        }
        // 構文の誤りのある木は、コメントを読み切れないので数える。
        let broken = "/** @type {number} */\nconst = ;\n";
        let tree = parse_source(broken.as_bytes(), LangId::Javascript).unwrap();
        assert!(jsdoc_may_import(tree.root_node(), broken.as_bytes()));
    }

    #[test]
    fn outside_scan_reads_jsdoc_imports_of_javascript_regardless_of_settings() {
        use super::super::repository_audit::source_language;
        use super::super::source_scan::ScanLimits;

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let scan = |files: &[(&str, &str)], allow_js: bool, parse_bytes: u64| {
            let sources = files
                .iter()
                .map(|(relative, text)| {
                    let path = root.join(relative);
                    std::fs::write(&path, text).unwrap();
                    OutsideSource {
                        path,
                        relative: (*relative).to_owned(),
                        lang: source_language(relative).flatten(),
                    }
                })
                .collect();
            let budget = Budget::new(ScanLimits {
                parse_bytes,
                ..ScanLimits::DEFAULT
            });
            OutsideScan::scan(&root, sources, Vec::new(), None, allow_js, &budget)
                .map(|scan| scan.jsdoc_imports)
        };
        let typedef = "/** @typedef {typeof import('./reader')} M */\nexport const keys = 1;\n";
        let limit = ScanLimits::DEFAULT.parse_bytes;
        for allow_js in [false, true] {
            assert_eq!(
                scan(&[("observer.mjs", typedef)], allow_js, limit),
                Some(true)
            );
            // TS の JSDoc は型検査されない。JSDoc の外の import、import の無い JSDoc、埋め込みの
            // ソースは数えない。
            assert_eq!(
                scan(
                    &[
                        ("types.ts", typedef),
                        (
                            "code.js",
                            "import { a } from './a';\n// import('./reader')\nexport const b = a;\n"
                        ),
                        ("plain.jsx", "/** @type {number} */\nexport const n = 1;\n"),
                        ("view.vue", typedef),
                    ],
                    allow_js,
                    limit
                ),
                Some(false),
                "allow_js={allow_js}"
            );
        }
        // 解析の予算を超えて読めない JS も、import が無いとは決めない (走査は続ける)。
        assert_eq!(scan(&[("observer.cjs", typedef)], false, 1), Some(true));
        // 印 (`/**`) の無い JS は解析しない。
        assert_eq!(
            scan(
                &[("code.js", "import { a } from './a';\nexport const b = a;\n")],
                false,
                0
            ),
            Some(false)
        );
    }

    #[test]
    fn outside_dependencies_reach_the_target_by_relative_paths() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        for (path, source) in [
            ("src/index.tsx", "export {};\n"),
            ("src/other.ts", "export {};\n"),
            ("lib/index.ts", "export {};\n"),
            ("ui/package.json", "{ \"types\": \"./components.tsx\" }\n"),
            ("ui/components.tsx", "export {};\n"),
            ("styles.css", "a {}\n"),
            ("proxy.js", "module.exports = {};\n"),
            ("proxy/package.json", r#"{"types":"../src/index.tsx"}"#),
            ("proxy/index.ts", "export {};\n"),
        ] {
            std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            std::fs::write(root.join(path), source).unwrap();
        }
        let view = crate::git_support::tree_view(&root);
        let reach_to = |dependency: Dependency, importer: &str, target: &str| {
            may_reach(&dependency, &root, &view, importer, target, None)
        };
        let reach = |dependency: Dependency, importer: &str| {
            reach_to(dependency, importer, "src/index.tsx")
        };
        let specifier = |text: &str| Dependency::Specifier(text.to_owned());
        // ファイル・ディレクトリの index・`.js` の読み替えで、宣言のファイルに当たる。
        assert_eq!(reach(specifier("."), "src/ignored-use.ts"), Reach::Yes);
        assert_eq!(reach(specifier("../src"), "generated/x.ts"), Reach::Yes);
        assert_eq!(
            reach(specifier("../src/index.js"), "generated/x.ts"),
            Reach::Yes
        );
        assert_eq!(
            reach(
                Dependency::ReferencePath("index.tsx".to_owned()),
                "src/types.d.ts"
            ),
            Reach::Yes
        );
        // ほかのファイルに解決されるものは届かない。
        assert_eq!(reach(specifier("./other"), "src/ignored-use.ts"), Reach::No);
        assert_eq!(reach(specifier("../lib"), "src/x.ts"), Reach::No);
        assert_eq!(reach(specifier("../styles.css"), "src/x.ts"), Reach::No);
        assert_eq!(reach(specifier("../../outside"), "src/x.ts"), Reach::No);
        // 解析するディレクトリの外へ一度出て戻る指定子は、最後の位置で決める。
        let name = root.file_name().unwrap().to_str().unwrap().to_owned();
        assert_eq!(
            reach(
                specifier(&format!("../../{name}/src/index")),
                "generated/exports.d.ts"
            ),
            Reach::Yes
        );
        assert_eq!(
            reach(
                specifier(&format!("../../{name}/src/other")),
                "generated/exports.d.ts"
            ),
            Reach::No
        );
        // package.json のあるディレクトリ (types・typings・main・typesVersions で何でも指せる) と、
        // 何も無い指定子は決められない。
        assert_eq!(
            reach(specifier("../ui"), "generated/gallery.tsx"),
            Reach::Yes
        );
        assert_eq!(reach(specifier("./missing"), "src/x.ts"), Reach::Yes);
        // 同名のファイルがあっても、package.json のあるディレクトリは読み得る (node10 は `proxy.js`
        // よりディレクトリの入口を選ぶ)。ファイルを明示した指定子と reference の `path` はファイルに解く。
        assert_eq!(reach(specifier("./proxy"), "x.ts"), Reach::Possibly);
        assert_eq!(
            reach(Dependency::ReferenceTypes("./proxy".to_owned()), "x.d.ts"),
            Reach::Possibly
        );
        assert_eq!(reach(specifier("./proxy/index.js"), "x.ts"), Reach::No);
        assert_eq!(
            reach(Dependency::ReferencePath("./proxy.js".to_owned()), "x.d.ts"),
            Reach::No
        );
        // 大文字小文字だけが違う名前 (区別するファイルシステムでは何も無いパス) と、node10 が
        // `./proxy.js` で読む `proxy.js.ts` も、宣言のファイルを読み得る。
        assert_ne!(reach(specifier("./INDEX"), "src/x.ts"), Reach::No);
        assert_eq!(
            reach_to(specifier("./proxy.js"), "x.ts", "proxy.js.ts"),
            Reach::Possibly
        );
        // bare specifier は、依存の判定の材料が無ければ解決先を決められない。
        assert_eq!(reach(specifier("react"), "generated/x.ts"), Reach::Yes);
        assert_eq!(reach(Dependency::Unknown, "generated/x.ts"), Reach::Yes);
        // 入口の指定を外すと、proxy は src/index.tsx に届かない。
        std::fs::write(root.join("proxy/package.json"), "{}").unwrap();
        assert_eq!(reach(specifier("./proxy"), "x.ts"), Reach::No);
    }

    #[test]
    fn outside_selection_keeps_new_reaches_for_checking_only() {
        use super::super::repository_audit::source_language;
        use super::super::source_scan::ScanLimits;

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        for (path, text) in [
            (
                "lib.ts",
                "export function spacing(): number { return 1; }\n",
            ),
            ("other.ts", "export const x = 1;\n"),
            ("proxy.js", "module.exports = {};\n"),
            ("proxy/package.json", r#"{"types":"../lib.ts"}"#),
            ("proxy/index.ts", "export {};\n"),
        ] {
            std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            std::fs::write(root.join(path), text).unwrap();
        }
        let outside = [
            ("named.ts", "export const n = spacing;\n"),
            (
                "redirect.ts",
                "import * as P from './proxy';\nexport { P };\n",
            ),
            ("folded.ts", "export const Lib = 1;\n"),
            ("script.js", "import * as L from './lib';\nexport { L };\n"),
            (
                "unrelated.ts",
                "import { x } from './other';\nexport { x };\n",
            ),
        ];
        let selected = |allow_js: bool| {
            let sources = outside
                .iter()
                .map(|(relative, text)| {
                    let path = root.join(relative);
                    std::fs::write(&path, text).unwrap();
                    OutsideSource {
                        path,
                        relative: (*relative).to_owned(),
                        lang: source_language(relative).flatten(),
                    }
                })
                .collect();
            let budget = Budget::new(ScanLimits::DEFAULT);
            let words = vec!["spacing".to_owned(), "lib".to_owned()];
            let scan = OutsideScan::scan(&root, sources, words, None, allow_js, &budget).unwrap();
            scan.selected("spacing", "lib.ts", None, &budget)
                .unwrap()
                .into_iter()
                .map(|(source, check_only)| (source.relative.clone(), check_only))
                .collect::<Vec<_>>()
        };
        // 名前の現れるファイルは従来どおり在庫に加える。package.json のあるディレクトリ・大文字小文字
        // だけが違うファイル名の語・allowJs の JS の依存で選んだファイルは、確かめるだけにする。
        let owned = |entries: &[(&str, bool)]| {
            entries
                .iter()
                .map(|(path, check_only)| ((*path).to_owned(), *check_only))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            selected(true),
            owned(&[
                ("named.ts", false),
                ("redirect.ts", true),
                ("folded.ts", true),
                ("script.js", true),
            ])
        );
        // allowJs が無ければ、JS の依存は TypeScript のプログラムに入らない。
        assert_eq!(
            selected(false),
            owned(&[
                ("named.ts", false),
                ("redirect.ts", true),
                ("folded.ts", true)
            ])
        );
    }
}
