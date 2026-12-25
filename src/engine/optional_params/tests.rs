use super::*;
use crate::engine::parser;
use crate::engine::symbols::extract_symbols;

/// `before` の `convert` を `after` に変えたときの、変更前の引数の数。引数を足しただけでなければ `None`。
fn extended(lang: LangId, before: &str, after: &str) -> Option<usize> {
    let trees = [before, after].map(|source| {
        let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
        assert!(!tree.root_node().has_error(), "{lang}: {source}");
        tree
    });
    let symbols = [(&trees[0], before), (&trees[1], after)]
        .map(|(tree, source)| extract_symbols(tree.root_node(), source.as_bytes(), lang).unwrap());
    let side = |index: usize, source| Side {
        root: trees[index].root_node(),
        source,
        symbols: &symbols[index],
    };
    let new = side(1, after.as_bytes());
    let changed = new.symbols.iter().filter(|symbol| symbol.name == "convert");
    let functions = ExtendedFunctions::of(lang, new, changed, || Some(side(0, before.as_bytes())));
    functions.get("convert").map(|extended| extended.before)
}

/// `declaration` の `(` から `)` までの `@` に引数を書いて、旧新を比べる。
fn check(lang: LangId, declaration: &str, cases: &[(&str, &str, Option<usize>)]) {
    for (before, after, expected) in cases {
        let [old, new] = [before, after].map(|list| declaration.replace('@', list));
        assert_eq!(
            extended(lang, &old, &new),
            *expected,
            "{lang}: {old} -> {new}"
        );
    }
}

#[test]
fn only_added_optional_parameters_extend_a_function() {
    check(
        LangId::Javascript,
        "export function convert(@) { return 1; }",
        &[
            ("a", "a, b = 1", Some(1)),
            ("", "b = 1", Some(0)),
            ("{ a }, [c]", "{ a }, [c], b = 1, d = 2", Some(2)),
            // 折り返しと、最後のコンマ。
            ("a, c", "\n  a,\n  c,\n  b = 1,\n", Some(2)),
            ("a", "a, b", None),
            ("a", "b = 1, a", None),
            ("a", "c, b = 1", None),
            ("a = 1", "a = 2, b = 1", None),
            ("a, ...rest", "a, b = 1, ...rest", None),
            ("a", "a, ...rest", None),
            ("a, b = 1", "a", None),
        ],
    );
    check(
        LangId::Javascript,
        "export const convert = async (@) => 1;",
        &[("a", "a, b = 1", Some(1))],
    );
    check(
        LangId::Typescript,
        "export class Rates { convert(@): number { return 1; } }",
        &[
            ("a: number", "a: number, b = 1", Some(1)),
            ("a: number", "a: number, b?: string", Some(1)),
            ("a: number", "a: string, b = 1", None),
            ("a: number", "a: number, b: string", None),
        ],
    );
    check(
        LangId::Ruby,
        "def convert(@)\n  1\nend",
        &[
            ("a", "a, b = 1", Some(1)),
            ("a", "a, b: 1", Some(1)),
            ("a, c: 2", "a, c: 2, b: 1", Some(1)),
            ("a, &block", "a, b = 1, &block", Some(1)),
            ("a", "a, b:", None),
            ("a", "a, &block", None),
            ("a, *rest", "a, b = 1, *rest", None),
            ("a, **options", "a, b: 1, **options", None),
        ],
    );
    check(
        LangId::Kotlin,
        "fun convert(@): Int = 1",
        &[
            ("a: Int", "a: Int, b: Int = 1", Some(1)),
            ("a: Int = 0", "a: Int = 0, b: () -> Unit = {}", Some(1)),
            ("a: Int", "a: Int, b: Int", None),
            ("a: Int", "a: Long, b: Int = 1", None),
            ("vararg a: Int", "vararg a: Int, b: Int = 1", None),
        ],
    );
    check(
        LangId::Swift,
        "func convert(@) -> Int { 1 }",
        &[
            ("_ a: Int", "_ a: Int, b: Int = 1", Some(1)),
            (
                "_ a: Int",
                "_ a: Int, b: @escaping () -> Void = {}",
                Some(1),
            ),
            ("_ a: Int", "_ a: Int, b: Int", None),
            ("_ a: Int", "a: Int, b: Int = 1", None),
            ("_ a: Int...", "_ a: Int..., b: Int = 1", None),
            ("_ a: Int", "_ a: Int, b: ClosedRange<Int> = 1...3", Some(1)),
        ],
    );
    check(
        LangId::CSharp,
        "class Rates { public static int convert(@) => 1; }",
        &[
            ("int a", "int a, int b = 1", Some(1)),
            ("int a", "int a, int b", None),
            ("int a", "ref int a, int b = 1", None),
            ("params int[] a", "int b, params int[] a", None),
            ("this Row a", "this Row a, int b = 1", None),
        ],
    );
    check(
        LangId::Cpp,
        "template <class T> inline int convert(@) { return 1; }",
        &[
            ("const T &a", "const T &a, int b = 1", Some(1)),
            ("void", "int b = 1", Some(0)),
            ("int a", "int a, int b", None),
            ("int a, ...", "int a, int b = 1, ...", None),
        ],
    );
}

/// 引数の並びのほかが変わったか、呼び出しの指す先が決まらない宣言は、引数を足しただけとみなさない。
#[test]
fn other_changes_do_not_extend_a_function() {
    for (lang, before, after) in [
        (
            LangId::Javascript,
            "function convert(a) {}",
            "async function convert(a, b = 1) {}",
        ),
        (
            LangId::Typescript,
            "function convert(a: number): number { return 1; }",
            "function convert(a: number, b = 1): string { return ''; }",
        ),
        (
            LangId::Typescript,
            "class K { @once convert(a) {} }",
            "class K { @twice convert(a, b = 1) {} }",
        ),
        (
            LangId::Ruby,
            "def self.convert(a) = 1",
            "def convert(a, b = 1) = 1",
        ),
        // 戻り値の型を、本体から決める。
        (
            LangId::Kotlin,
            "fun convert(a: Int) = a",
            "fun convert(a: Int, b: Double = 1.0) = a * b",
        ),
        (
            LangId::Cpp,
            "auto convert(int a) { return a; }",
            "auto convert(int a, double b = 1) { return a * b; }",
        ),
        // 別の宣言が、代わりになりうる。
        (
            LangId::Kotlin,
            "open class K {\n  open fun convert(a: Int): Int = a\n}",
            "open class K {\n  open fun convert(a: Int, b: Int = 1): Int = a\n}",
        ),
        (
            LangId::Kotlin,
            "interface K {\n  fun convert(a: Int): Int\n}",
            "interface K {\n  fun convert(a: Int, b: Int = 1): Int\n}",
        ),
        (
            LangId::Swift,
            "class K: Base { override func convert(_ a: Int) {} }",
            "class K: Base { override func convert(_ a: Int, b: Int = 1) {} }",
        ),
        (
            LangId::CSharp,
            "class K { public virtual int convert(int a) => a; }",
            "class K { public virtual int convert(int a, int b = 1) => a; }",
        ),
        (
            LangId::CSharp,
            "partial class K { public int convert(int a) => a; }",
            "partial class K { public int convert(int a, int b = 1) => a; }",
        ),
        (
            LangId::Cpp,
            "struct K { virtual int convert(int a) { return a; } };",
            "struct K { virtual int convert(int a, int b = 1) { return a; } };",
        ),
        (
            LangId::Cpp,
            "extern \"C\" { int convert(int a) { return a; } }",
            "extern \"C\" { int convert(int a, int b = 1) { return a; } }",
        ),
        // 同じ名前の宣言が 2 つある。
        (
            LangId::Kotlin,
            "fun convert(a: Int): Int = a\nfun convert(a: String): Int = 1",
            "fun convert(a: Int, b: Int = 1): Int = a\nfun convert(a: String): Int = 1",
        ),
    ] {
        assert_eq!(extended(lang, before, after), None, "{lang}: {after}");
    }
}

/// `source` に現れる `convert` の使い方 (出現順)。数 = 実引数の数、k = 名前の付いた実引数もある、c = 標準の
/// メソッドに渡した、. = 呼びも渡しもしない、R = 宣言、K = そのほか。
fn sites(lang: LangId, source: &str) -> String {
    let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
    assert!(!tree.root_node().has_error(), "{lang}: {source}");
    let found = read(tree.root_node(), source.as_bytes(), lang, &|name| {
        name == "convert"
    });
    let definitions = || found.definitions.values().flatten();
    source
        .match_indices("convert")
        .map(|(start, _)| {
            let before = &source[..start];
            let row = before.matches('\n').count();
            let column = start - before.rfind('\n').map_or(0, |end| end + 1);
            let at = Point::new(row, column);
            if let Some(call) = found.calls.get(&at) {
                let keywords = if call.has_keywords { "k" } else { "" };
                format!("{}{keywords}", call.arguments)
            } else if found.callbacks.contains_key(&at) {
                "c".to_owned()
            } else if found.harmless.contains(&at) {
                ".".to_owned()
            } else if definitions().any(|definition| definition.at == at) {
                "R".to_owned()
            } else {
                "K".to_owned()
            }
        })
        .collect()
}

#[test]
fn plain_calls_are_told_apart_from_values() {
    for (lang, source, expected) in [
        (
            LangId::Javascript,
            "convert(1); rates?.convert(1, 2); convert(); convert(...xs); convert`x`; new convert(1);",
            "120KKK",
        ),
        (
            LangId::Javascript,
            "xs.map(convert); xs.reduce(rates.convert, 0); Array.from(xs, convert); run(convert); convert.bind(null);",
            "cccKK",
        ),
        (
            LangId::Javascript,
            "module.exports = { convert }; exports.convert = convert; const { convert } = rates; const api = { convert };",
            "....K",
        ),
        (
            LangId::Ruby,
            "convert(1)\nconvert 1, 2\nself.convert\nconvert\nconvert(a: 1, b: 2)\nconvert(1, b: 2)\nconvert(*xs)\nconvert(1, &blk)\n",
            "12001k2kK1",
        ),
        (
            LangId::Ruby,
            "private :convert\nmethod(:convert)\nalias other convert\n",
            ".KK",
        ),
        (
            LangId::Kotlin,
            "fun f() {\n  convert(1)\n  a.convert(1, b = 2)\n  convert(1) { }\n  convert { }\n  convert(*xs)\n  run(::convert)\n}",
            "12KKKK",
        ),
        (
            LangId::Swift,
            "func f() {\n  convert(1)\n  a?.convert(1, b: 2)\n  convert(1) { }\n  run(convert)\n  let g = convert(_:b:)\n}",
            "12KKK",
        ),
        (
            LangId::CSharp,
            "class A { void F() { convert(1); r?.convert(1, b: 2); convert<int>(1); G(nameof(convert), nameof(r.convert)); G(convert); } }",
            "121..K",
        ),
        // 式木になるラムダでは、省略した引数がエラーになる。
        (
            LangId::CSharp,
            "class A { void F() { xs.Select(x => convert(x)); xs.Select(x => { return convert(x); }); var q = from x in xs select convert(x); } }",
            "K1K",
        ),
        (
            LangId::Cpp,
            "int convert(int a);\nvoid f() { convert(1); n::convert(1); n::convert<int>(1); s->convert(1, 2); run(&convert); convert(args...); int convert = 1; }",
            "R1112KKK",
        ),
    ] {
        assert_eq!(sites(lang, source), expected, "{lang}: {source}");
    }
}
