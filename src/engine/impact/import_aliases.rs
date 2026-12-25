//! Kotlin・PHP・Zig の別名の import が変えた宣言を指しうるとき、別名の利用をその宣言の参照に加える。
//!
//! 参照の候補は変えた宣言と同じ綴りの識別子だけから集めるので、別名での利用は入らない。import の行の候補から
//! 別名を読み、ファイルを 1 回走査して利用を集める。別の宣言を指すと分かる import と位置だけを外す。

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::{ControlFlow, Range};
use std::path::Path;

use lru::LruCache;
use tree_sitter::{Node, Point};

use super::{FileContext, ci_key};
use crate::engine::parser;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::{LangId, normalize_identifier};

mod kotlin;
mod php;
mod zig;

pub(crate) use zig::imported_as as zig_imported_as;

/// 別名の利用をここで集める言語か。
pub(super) fn follows(lang: LangId) -> bool {
    match lang {
        LangId::Kotlin | LangId::Php | LangId::Zig => true,
        // 別の処理が別名を追う (`ts_const_aliases` と `python_imports::aliases`)。
        LangId::Javascript | LangId::Typescript | LangId::Tsx | LangId::Python => false,
        // 別名を付ける行そのものを影響に残す。
        LangId::Rust | LangId::CSharp => false,
        // 宣言に別名を付ける import が無い。
        LangId::C
        | LangId::Cpp
        | LangId::Go
        | LangId::Java
        | LangId::Swift
        | LangId::Bash
        | LangId::Ruby
        | LangId::Xojo => false,
    }
}

/// 別名と同じ綴りの識別子の使われ方。
#[derive(Clone, Copy)]
enum Position {
    /// `conv(1)` と `::conv`。
    Call,
    /// `price.conv(1)` と `price conv 1`。
    Member,
    /// 型と値。
    Name,
}

/// 取り込んだ宣言を使える位置。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Uses {
    call: bool,
    member: bool,
    name: bool,
}

impl Uses {
    fn allow(self, position: Position) -> bool {
        match position {
            Position::Call => self.call,
            Position::Member => self.member,
            Position::Name => self.name,
        }
    }

    /// `position` だけを含む値。
    fn only(position: Position) -> Self {
        Self {
            call: matches!(position, Position::Call),
            member: matches!(position, Position::Member),
            name: matches!(position, Position::Name),
        }
    }

    pub(crate) fn overlaps(self, other: Self) -> bool {
        self.call && other.call || self.member && other.member || self.name && other.name
    }
}

/// 変えた宣言。
pub(crate) struct Changed<'a> {
    lang: LangId,
    /// 宣言のあるファイル。
    path: &'a str,
    /// 言語の規則で正規化した名前。
    name: &'a str,
    /// この名前の変えた宣言の種類。
    kinds: Vec<&'a str>,
    /// 型のメンバーだけを変えたか (真)、ファイルの直下だけを変えたか (偽)。決められなければ `None`。
    member: Option<bool>,
    /// 旧新の宣言。
    signatures: Vec<&'a str>,
}

impl<'a> Changed<'a> {
    /// `in_type` は、変えた同名の宣言がどれも同じ型のメンバーだと分かるか。
    pub(super) fn new(context: &'a FileContext, name: &'a str, in_type: bool) -> Self {
        let kinds: Vec<_> = context
            .affected
            .iter()
            .filter(|symbol| {
                symbol.change_type == "modified" && ci_key(context.lang_id, &symbol.name) == name
            })
            .map(|symbol| symbol.kind.as_str())
            .collect();
        let member = match kinds.as_slice() {
            _ if in_type => Some(true),
            // 型の宣言は入れ子でもここに来るので、直下とは限らない。
            [kind] if !is_type(kind) => Some(false),
            _ => None,
        };
        let signatures = context
            .sig_changes
            .iter()
            .filter(|change| ci_key(context.lang_id, &change.name) == name)
            .flat_map(|change| [change.old_signature.as_str(), change.new_signature.as_str()])
            .collect();
        Self {
            lang: context.lang_id,
            path: &context.new_path,
            name,
            kinds,
            member,
            signatures,
        }
    }

    /// `path` のファイルの、関数かメソッド `name` だけを変えたとき。`signatures` は旧新の宣言。
    pub(crate) fn callable(
        lang: LangId,
        path: &'a str,
        name: &'a str,
        member: Option<bool>,
        signatures: [&'a str; 2],
    ) -> Self {
        Self {
            lang,
            path,
            name,
            kinds: vec!["function"],
            member,
            signatures: signatures.to_vec(),
        }
    }

    /// `price.convert(1)` の形で呼べる関数でありうるか。旧新の宣言の、名前の前に受け手の型があるかを見る。
    fn may_have_receiver(&self) -> bool {
        self.signatures.is_empty()
            || self
                .signatures
                .iter()
                .any(|signature| names_receiver(signature, self.name))
    }
}

/// 宣言 `signature` で、`name` の前に `Int.` のような受け手の型があるか。
fn names_receiver(signature: &str, name: &str) -> bool {
    signature.match_indices(name).any(|(start, _)| {
        let before = signature[..start].trim_end_matches('`');
        before.trim_end().ends_with('.')
    })
}

/// 型の宣言の種類か。
fn is_type(kind: &str) -> bool {
    matches!(
        kind,
        "class" | "struct" | "enum" | "union" | "interface" | "trait" | "type"
    )
}

/// 構文解析したファイル (構文木、ソース、言語)。
pub(crate) type ParsedFile = (tree_sitter::Tree, parser::SourceBuf, LangId);

/// 変えたファイルと、import の先のファイルを読む。参照のあるファイルごとに解析し直さないよう、構文木は
/// 上限のあるキャッシュに置く。
pub(crate) struct Sources<'a> {
    dir: &'a Path,
    parsed: &'a mut LruCache<String, Option<ParsedFile>>,
}

impl<'a> Sources<'a> {
    pub(crate) fn new(dir: &'a Path, parsed: &'a mut LruCache<String, Option<ParsedFile>>) -> Self {
        Self { dir, parsed }
    }

    /// 変えたファイルを読む。読めなければ `None`。
    fn changed(&mut self, changed: &Changed<'_>) -> Option<&ParsedFile> {
        self.parse(&self.dir.join(changed.path))
    }

    fn parse(&mut self, path: &Path) -> Option<&ParsedFile> {
        let path = camino::Utf8Path::from_path(path)?;
        let parsed = self.parsed.get_or_insert(path.to_string(), || {
            let source = parser::read_file(path).ok()?;
            let (tree, lang) = parser::parse_file(path, &source).ok()?;
            Some((tree, source, lang))
        });
        parsed.as_ref()
    }
}

/// 別名を付けた import。
pub(crate) struct AliasImport<'a> {
    local: Cow<'a, str>,
    /// 別名の届く範囲。
    scope: Range<usize>,
    origin: Origin<'a>,
}

/// import に書いた、宣言の場所。
enum Origin<'a> {
    Kotlin(kotlin::Origin<'a>),
    Php(php::Origin),
    Zig(zig::Origin<'a>),
}

impl<'a> AliasImport<'a> {
    /// 名前 `name` の宣言を取り込む import を読む。同じ名前で取り込むなら `None`。`ancestors` は、根から
    /// `name` の親まで。
    fn read(
        ancestors: &[Node<'_>],
        name: Node<'_>,
        source: &'a [u8],
        lang: LangId,
    ) -> Option<Self> {
        match lang {
            LangId::Kotlin => kotlin::read(ancestors, name, source),
            LangId::Php => php::read(ancestors, name, source),
            LangId::Zig => zig::read(ancestors, name, source),
            _ => None,
        }
    }

    /// ファイル `importer` のこの import が `changed` を取り込みうるなら、それを使える位置を返す。
    pub(crate) fn uses(
        &self,
        importer: &str,
        changed: &Changed<'_>,
        sources: &mut Sources<'_>,
    ) -> Option<Uses> {
        match &self.origin {
            Origin::Kotlin(origin) => origin.uses(changed, sources),
            Origin::Php(origin) => origin.uses(changed, sources),
            Origin::Zig(origin) => origin.uses(importer, changed, sources),
        }
    }

    /// 位置 `start` にある識別子 `text` が、この別名か。
    fn reaches(&self, text: &str, start: usize) -> bool {
        let is_same_name = match &self.origin {
            Origin::Php(origin) => origin.is_same_name(&self.local, text),
            Origin::Kotlin(_) | Origin::Zig(_) => self.local == text,
        };
        is_same_name && self.scope.contains(&start)
    }
}

/// 変えた宣言を取り込みうる、別名の import。
pub(crate) struct Alias<'a, 'tree> {
    /// import に書いた、変えた宣言の名前。
    pub(super) name: Node<'tree>,
    /// 変えた宣言の番号。
    pub(super) symbol: u32,
    /// 変えたファイルの番号と、その宣言を使える位置。
    pub(super) owners: Vec<(u32, Uses)>,
    import: AliasImport<'a>,
}

/// import の中の、変えた宣言と同じ綴りの識別子 `names` (位置と宣言の番号) から、別名の import を集める。
/// `owners` は、その import が取り込みうる変えたファイルを返す。
pub(crate) fn read<'a, 'tree>(
    root: Node<'tree>,
    source: &'a [u8],
    lang: LangId,
    names: impl IntoIterator<Item = (Point, u32)>,
    mut owners: impl FnMut(&AliasImport<'_>, u32) -> Vec<(u32, Uses)>,
) -> Vec<Alias<'a, 'tree>> {
    names
        .into_iter()
        .filter_map(|(point, symbol)| {
            let mut ancestors = path_to(root, point);
            let name = ancestors.pop()?;
            let import = AliasImport::read(&ancestors, name, source, lang)?;
            let owners = owners(&import, symbol);
            (!owners.is_empty()).then_some(Alias {
                name,
                symbol,
                owners,
                import,
            })
        })
        .collect()
}

/// `root` から、位置 `point` にある識別子までの道筋。
fn path_to(root: Node<'_>, point: Point) -> Vec<Node<'_>> {
    let mut cursor = root.walk();
    let mut path = vec![root];
    while cursor.goto_first_child_for_point(point).is_some() {
        path.push(cursor.node());
    }
    path
}

/// `aliases` の利用を探し、識別子と、変えたファイルと宣言の番号を `emit` に渡す。
pub(crate) fn visit_uses<'tree>(
    root: Node<'tree>,
    source: &[u8],
    lang: LangId,
    aliases: &[Alias<'_, 'tree>],
    mut emit: impl FnMut(Node<'tree>, u32, u32),
) {
    // PHP の関数と型の名前は、大文字と小文字を区別しない。
    let folded = |name: &str| name.to_ascii_lowercase();
    let mut by_name: HashMap<String, Vec<&Alias<'_, 'tree>>> = HashMap::new();
    for alias in aliases {
        let named = by_name.entry(folded(&alias.import.local)).or_default();
        named.push(alias);
    }
    let mut ancestors: Vec<Node<'tree>> = Vec::new();
    let mut type_parameters = kotlin::TypeParameters::default();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        let kind = node.kind();
        // import の行の別名は、宣言した名前。
        if kotlin::IMPORTS.contains(&kind) || php::IMPORTS.contains(&kind) {
            return ControlFlow::Continue(Walk::Skip);
        }
        if lang == LangId::Kotlin {
            type_parameters.enter(node, depth, source);
        }
        if IDENTIFIERS.contains(&kind)
            && let Some(&parent) = ancestors.last()
            && let Ok(text) = node.utf8_text(source)
            && let text = normalize_identifier(lang, text)
            && let Some(named) = by_name.get(&folded(&text))
            && let Some(position) = match lang {
                LangId::Kotlin => kotlin::position(node, parent, &text, &type_parameters),
                LangId::Php => php::position(node, parent),
                _ => zig::position(node, parent, ancestors.iter().rev().nth(1).copied()),
            }
        {
            let named = named.iter();
            for alias in named.filter(|alias| alias.import.reaches(&text, node.start_byte())) {
                for &(owner, uses) in &alias.owners {
                    if uses.allow(position) {
                        emit(node, owner, alias.symbol);
                    }
                }
            }
        }
        ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
}

/// Kotlin と PHP のファイルにある別名の利用を、1 回の走査で全部集める。import に書いた名前の位置ごとに、利用した
/// 位置の種類と識別子を返す。
pub(crate) fn uses_by_import<'tree>(
    root: Node<'tree>,
    source: &[u8],
    lang: LangId,
) -> HashMap<Point, Vec<(Uses, Node<'tree>)>> {
    const POSITIONS: [Position; 3] = [Position::Call, Position::Member, Position::Name];
    let mut names = Vec::new();
    let mut imports_end = 0;
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
        let kind = node.kind();
        if kotlin::IMPORTS.contains(&kind) || php::IMPORTS.contains(&kind) {
            imports_end = node.end_byte().max(imports_end);
        } else if IDENTIFIERS.contains(&kind) && node.start_byte() < imports_end {
            names.push(node.start_position());
        }
        ControlFlow::Continue(Walk::Descend)
    });
    let numbered = (0..).zip(&names).map(|(number, name)| (*name, number));
    let aliases = read(root, source, lang, numbered, |_, _| {
        let positions = POSITIONS.map(Uses::only);
        (0..).zip(positions).collect()
    });
    let mut found: HashMap<Point, Vec<(Uses, Node<'tree>)>> = HashMap::new();
    visit_uses(root, source, lang, &aliases, |node, position, name| {
        let uses = found.entry(names[name as usize]).or_default();
        uses.push((Uses::only(POSITIONS[position as usize]), node));
    });
    found
}

/// 別名を書ける識別子のノード。
const IDENTIFIERS: &[&str] = &[
    // Kotlin
    "simple_identifier",
    "type_identifier",
    "interpolated_identifier",
    // PHP
    "name",
    // Zig
    "identifier",
];

#[cfg(test)]
mod tests {
    use super::*;

    const FUNCTION: Uses = Uses {
        call: true,
        member: false,
        name: false,
    };
    const EXTENSION: Uses = Uses {
        member: true,
        ..FUNCTION
    };
    const KOTLIN_CLASS: Uses = Uses {
        name: true,
        ..FUNCTION
    };
    /// PHP の型と、Zig の宣言。
    const NAME: Uses = Uses {
        call: false,
        member: false,
        name: true,
    };

    /// `convert` を取り込む import の別名の利用が、`// hit` を付けた行だけにあるか。`uses` は、取り込んだ
    /// 宣言を使える位置。
    fn assert_hits(lang: LangId, uses: Uses, source: &str) {
        let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error(), "{source}");
        let mut names = Vec::new();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
            if IDENTIFIERS.contains(&node.kind())
                && node
                    .utf8_text(source.as_bytes())
                    .is_ok_and(|text| text.trim_matches('`').eq_ignore_ascii_case("convert"))
            {
                names.push((node.start_position(), 0));
            }
            ControlFlow::Continue(Walk::Descend)
        });
        let aliases = read(root, source.as_bytes(), lang, names, |_, _| vec![(0, uses)]);
        let mut actual = Vec::new();
        visit_uses(root, source.as_bytes(), lang, &aliases, |node, _, _| {
            actual.push(node.start_position().row);
        });
        actual.dedup();
        let expected: Vec<_> = source
            .lines()
            .enumerate()
            .filter(|(_, line)| line.ends_with("// hit"))
            .map(|(row, _)| row)
            .collect();
        assert_eq!(actual, expected, "{source}");
    }

    #[test]
    fn kotlin_function_aliases_are_called_or_referenced() {
        const IMPORT: &str = "package app\n\nimport demo.convert as conv\n\n";
        for body in [
            // 呼び出しと、関数の参照。
            "val a = conv(1) // hit\n",
            "val a = conv<Int>(1) // hit\n",
            "val a = conv { it } // hit\n",
            "val a = foo(1, conv(1)) // hit\n",
            "val a = \"${conv(1)}\" // hit\n",
            "val a = listOf(1).map(::conv) // hit\n",
            "val a = `conv`(1) // hit\n",
            "class B(x: Int = conv(1)) : Base(conv(2)) // hit\n",
            // 宣言した名前、名前付き引数、ラベル。
            "fun conv(conv: Int, y: Int): Int = y\n",
            "fun report() {\n    foo(conv = 1)\n    run conv@{ return@conv }\n}\n",
            "class A(val conv: Int) {\n    fun total(): Int = this.conv\n}\n",
            "enum class A { conv, other }\n",
            "object conv\n",
            "val f = { conv: Int -> conv }\n",
            "fun report(pair: P) {\n    val (conv, b) = pair\n    for (conv in 1..3) {}\n    try {} catch (conv: Exception) {}\n}\n",
            // 関数は、名前だけでは読めない。
            "fun report(conv: Int): Int = conv + 1\n",
            "fun report() {\n    var conv = 1\n    conv = 2\n    foo(conv, \"$conv\")\n}\n",
            "val a: conv = b\n",
        ] {
            assert_hits(LangId::Kotlin, FUNCTION, &format!("{IMPORT}{body}"));
        }
        let members =
            "val a = 1.conv(2)\nval b = c?.conv(2)\nval d = Int::conv\nval e = 1 conv 2\n";
        assert_hits(LangId::Kotlin, FUNCTION, &format!("{IMPORT}{members}"));
        // 受け手の型を持つ関数は、メンバーと同じ形で呼ぶ。
        let hits = members.replace('\n', " // hit\n");
        assert_hits(LangId::Kotlin, EXTENSION, &format!("{IMPORT}{hits}"));
        // `demo.convert.Unit` が取り込むのは `convert` ではない。同じ名前で取り込む形と、別名の無い形。
        for import in [
            "import demo.convert.Unit as conv",
            "import demo.convert as convert",
            "import demo.convert",
        ] {
            let source = format!("package app\n\n{import}\n\nval a = conv(convert(1))\n");
            assert_hits(LangId::Kotlin, KOTLIN_CLASS, &source);
        }
    }

    #[test]
    fn kotlin_class_aliases_are_types_and_values() {
        const IMPORT: &str = "package app\n\nimport demo.convert as R\n\n";
        for body in [
            "val a: R = b // hit\n",
            "val a = R(1) // hit\n",
            "val a = foo(R, R.RATE) // hit\n",
            "val a = \"$R\" // hit\n",
            "val a = R::class // hit\n",
            "val a = ::R // hit\n",
            "val a: List<R?> = b // hit\n",
            "val a = b as? R // hit\n",
            "val a = b is R // hit\n",
            "val a: R.Unit = b // hit\n",
            "class A : R(), Other // hit\n",
            "class A(val x: Unit = R) // hit\n",
            "@R(1) class A // hit\n",
            "fun R.total(): Int = 1 // hit\n",
            "fun <T : R> total(x: T): Int = 1 // hit\n",
            "typealias A = (R) -> Unit // hit\n",
            // ほかのパッケージの型と、メンバー。
            "val a: other.R = b.R\nval c = b.R(1)\n",
            // 名前だけの型は、型引数に隠れる。宣言の外では、また import を指す。
            "fun <R> first(x: List<R>): R = x as R\nval a: R = b // hit\n",
            "fun <R> first(block: R.() -> Unit) {}\n",
            "class Box<R>(val x: R) {\n    fun <T> get(y: T): R = x\n}\n\nclass Other {\n    val x: R = y // hit\n}\n",
            // 型引数は、入れ子の型の中には届かず、値にもならない。
            "class Box<R>(val x: R) {\n    class Entry(val y: R) // hit\n    companion object {\n        val z: R = b // hit\n    }\n}\n",
            "fun <R> first(x: R) = R.RATE // hit\n",
            "fun <R> first(x: R) = R(1) // hit\n",
            "fun <R> first(x: R) = R::class // hit\n",
            "fun <R> first(x: R, y: R.Unit) = y // hit\n",
        ] {
            assert_hits(LangId::Kotlin, KOTLIN_CLASS, &format!("{IMPORT}{body}"));
        }
    }

    #[test]
    fn php_aliases_follow_the_kind_of_use() {
        for (import, uses, body) in [
            (
                "use function Demo\\convert as conv;",
                FUNCTION,
                "$a = conv(1); // hit
$a = CONV(...); // hit
$a = fn($x) => conv($x); // hit
$conv = $conv(1);
$a = \\conv(1) + namespace\\conv(1) + Other\\conv(1);
$a = $b->conv(1) + $b?->conv(1) + $b->conv + B::conv(1);
foo(conv: 1);
$a = new conv(conv);
",
            ),
            (
                "use Demo\\convert as R;",
                NAME,
                "$a = new R(1); // hit
$a = r::make(R::RATE); // hit
$a = R::$rate . R::class; // hit
$a = $b instanceof R; // hit
#[R] // hit
class A extends B implements R { // hit
    use R; // hit
    const R = 1;
    public ?R $R; // hit
    function R(int|R $x): static { // hit
        try { foo(); } catch (B | R $e) { goto R; } // hit
        R: return $this->R;
    }
}
enum E { case R; }
$a = R(1) + \\R::make() + Other\\R::make() + R\\foo(1);
$a = B::R . B::R();
$a = foo(R: 1);
",
            ),
            (
                "use const Demo\\convert as R;",
                NAME,
                "$a = R + 1; // hit
$a = r;
$a = $R . B::R;
",
            ),
        ] {
            let source = format!("<?php\nnamespace App;\n\n{import}\n\n{body}");
            assert_hits(LangId::Php, uses, &source);
        }
        // グループの `use`、大文字と小文字だけが違う綴り、別名の無い形。
        for (import, hit) in [
            ("use function Demo\\{other, convert as conv};", true),
            ("use Demo\\{function convert as conv, Rates as R};", true),
            ("use function \\Demo\\CONVERT as conv;", true),
            ("USE FUNCTION Demo\\convert AS conv;", true),
            ("use function convert as conv;", true),
            (
                "use function Demo\\convert as Convert, Demo\\other as conv;",
                false,
            ),
            ("use function Demo\\convert\\other as conv;", false),
        ] {
            let tail = if hit { " // hit" } else { "" };
            let source = format!("<?php\n{import}\n$a = conv(1);{tail}\n");
            assert_hits(LangId::Php, FUNCTION, &source);
        }
        // 別名は、書いた名前空間の中だけで使える。
        let import = "use function Demo\\convert as conv;";
        for source in [
            format!("<?php\nnamespace A;\n{import}\nconv(1); // hit\nnamespace B;\nconv(1);\n"),
            format!(
                "<?php\nnamespace A {{\n    conv(1);\n}}\nnamespace B {{\n    {import}\n    conv(1); // hit\n}}\n"
            ),
        ] {
            assert_hits(LangId::Php, FUNCTION, &source);
        }
    }

    #[test]
    fn zig_aliases_are_read_in_the_scope_of_the_declaration() {
        const IMPORT: &str = "const conv = @import(\"rates.zig\").convert;\n";
        for body in [
            "pub const rate = conv(1); // hit\n",
            "const pick = &conv; // hit\n",
            "const taxed: conv = undefined; // hit\n",
            "const Pair = struct { conv, u32 }; // hit\n",
            "const pair = .{ conv, 1 }; // hit\n",
            "const rate = conv{ .conv = 1 }; // hit\n",
            "fn report(x: conv) conv { // hit\n    return conv.init(x); // hit\n}\n",
            "test \"rate\" {\n    conv += 1; // hit\n    _ = conv; // hit\n}\n",
            // メンバーとラベルの名前。
            "const rate = book.conv(1) + book.conv;\n",
            "const kind: Kind = .conv;\n",
            "const Book = struct { conv: u32 };\nconst Kind = enum { conv, other };\nconst Failed = error{conv};\n",
            "const Book = struct {\n    fn conv(x: u32) u32 {\n        return x;\n    }\n};\n",
            "fn report(items: []u32) void {\n    conv: for (items) |x| {\n        if (x == 0) break :conv;\n    }\n}\n",
        ] {
            assert_hits(LangId::Zig, NAME, &format!("{IMPORT}{body}"));
        }
        for source in [
            // 取り込みを選ぶ宣言。
            "const conv = if (fast) @import(\"fast.zig\").run else @import(\"rates.zig\").convert;\nconst rate = conv(1); // hit\n",
            "const conv = switch (kind) {\n    .fast => @import(\"rates.zig\").convert,\n    else => other,\n};\nconst rate = conv(1); // hit\n",
            // 関数と型の中の宣言は、その中だけに届く。
            "fn report() u32 {\n    const conv = @import(\"rates.zig\").convert;\n    return conv(1); // hit\n}\n\nfn other(conv: u32) u32 {\n    return conv;\n}\n",
            "const Book = struct {\n    const conv = @import(\"rates.zig\").convert;\n    const rate = conv(1); // hit\n};\nconst rate = conv(1);\n",
            // 別名にならない形。
            "const conv = @import(\"rates.zig\").convert.rate;\nconst rate = conv(1);\n",
            "const convert = @import(\"rates.zig\").convert;\nconst rate = conv(convert(1));\n",
            "const conv = if (@import(\"rates.zig\").convert) 1 else 2;\nconst rate = conv;\n",
        ] {
            assert_hits(LangId::Zig, NAME, source);
        }
    }

    #[test]
    fn receivers_are_read_from_the_declaration() {
        for (signature, receiver) in [
            ("fun Int.convert(percent: Int): Int", true),
            ("infix fun <T> List<T>.`convert`(index: Int): T", true),
            ("fun Int . convert(percent: Int): Int", true),
            ("fun convert(amount: Int): Int", false),
            ("fun <T> convert(amount: List<T>): Int", false),
        ] {
            assert_eq!(
                names_receiver(signature, "convert"),
                receiver,
                "{signature}"
            );
        }
    }

    /// 判定に使うノードとフィールドの名前が、それぞれの文法に実在すること。
    #[test]
    fn import_alias_node_kinds_exist_in_each_grammar() {
        for (lang, kinds, fields) in [
            (LangId::Kotlin, kotlin::node_kinds(), &[][..]),
            (
                LangId::Php,
                php::node_kinds(),
                &["alias", "function", "name", "prefix"],
            ),
            (
                LangId::Zig,
                zig::node_kinds(),
                &["condition", "member", "name", "object", "type"],
            ),
        ] {
            let language = lang.ts_language();
            for kind in kinds {
                assert_ne!(language.id_for_node_kind(kind, true), 0, "{lang}: {kind}");
            }
            for field in fields {
                assert!(
                    language.field_id_for_name(field).is_some(),
                    "{lang}: {field}"
                );
            }
        }
    }
}
