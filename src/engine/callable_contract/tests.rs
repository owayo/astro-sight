use std::collections::HashSet;

use super::*;
use crate::engine::{parser, symbols};

/// 旧新のソースで、`所有する型.名前` の契約が同じだと確かめられるか。
fn is_unchanged(lang: LangId, old: &str, new: &str, qualified: &str) -> bool {
    compare(lang, old, new, qualified).contains_member(qualified)
}

fn compare(lang: LangId, old: &str, new: &str, qualified: &str) -> UnchangedContracts {
    let parse = |source: &str| {
        let tree = parser::parse_source(source.as_bytes(), lang).expect("parse");
        let root = tree.root_node();
        let symbols = symbols::extract_symbols_without_complexity(root, source.as_bytes(), lang)
            .expect("symbols");
        (tree, symbols)
    };
    let ((old_tree, old_symbols), (new_tree, new_symbols)) = (parse(old), parse(new));
    let name = qualified.rsplit('.').next().unwrap_or(qualified);
    UnchangedContracts::compare(
        lang,
        Side {
            root: old_tree.root_node(),
            source: old.as_bytes(),
            symbols: &old_symbols,
        },
        Side {
            root: new_tree.root_node(),
            source: new.as_bytes(),
            symbols: &new_symbols,
        },
        &HashSet::from([name]),
    )
}

/// 1 つの宣言と、その書き換え。
struct Case {
    lang: LangId,
    name: &'static str,
    source: &'static str,
    /// (変える前の綴り, 変えた後の綴り)。呼び出し方と戻り値は変わらない。
    same: &'static [(&'static str, &'static str)],
    /// 呼び出し方か戻り値が変わるか、変わらないと言い切れない。
    different: &'static [(&'static str, &'static str)],
}

fn check(cases: &[Case]) {
    for case in cases {
        let Case {
            lang, name, source, ..
        } = *case;
        assert!(
            is_unchanged(lang, source, source, name),
            "{lang}: {name} の契約を読み取れない:\n{source}"
        );
        for (expected, edits) in [(true, case.same), (false, case.different)] {
            for (from, to) in edits {
                assert!(source.contains(from), "{lang}: `{from}` が無い:\n{source}");
                let new = source.replacen(from, to, 1);
                for (old, new) in [(source, new.as_str()), (new.as_str(), source)] {
                    let tree = parser::parse_source(new.as_bytes(), lang).expect("parse");
                    assert!(
                        !tree.root_node().has_error(),
                        "{lang}: 構文エラー:\n{new}\n{}",
                        tree.root_node().to_sexp()
                    );
                    assert_eq!(
                        is_unchanged(lang, old, new, name),
                        expected,
                        "{lang}: {name}: `{from}` → `{to}`\n--- 旧\n{old}\n--- 新\n{new}"
                    );
                }
            }
        }
    }
}

#[test]
fn typescript_headers_are_compared_by_contract() {
    for lang in [LangId::Typescript, LangId::Tsx] {
        check(&[
            Case {
                lang,
                name: "convert",
                source: "import { Rate } from './rate';\n\nexport async function convert<T>(amount: number, rate: Rate = 'usd', ...rest: T[]): Promise<number> {\n  return amount;\n}\n",
                same: &[
                    (
                        "(amount: number, rate: Rate = 'usd', ...rest: T[])",
                        "(\n  amount: number, // left\n  rate: Rate = 'usd',\n  ...rest: T[]\n)",
                    ),
                    ("amount: number, rate", "amount:number,rate"),
                    ("amount: number", "amount /* left */: number"),
                    ("amount: number", "/** 数 */ amount: number"),
                    ("rest: T[])", "rest: T[],)"),
                    (
                        "): Promise<number> {",
                        ")\n  : Promise<\n    number\n  > { // note",
                    ),
                    ("'usd'", "\"usd\""),
                    ("<T>", "<\n  T,\n>"),
                    ("amount: number", "value: number"),
                    ("...rest", "...others"),
                    ("return amount;", "return amount + 1;"),
                    (
                        "import { Rate } from './rate';",
                        "import { Other, Rate } from \"./rate\";",
                    ),
                ],
                different: &[
                    ("amount: number", "amount: string"),
                    ("amount: number", "amount?: number"),
                    ("amount: number", "amount: number, extra: number"),
                    ("rate: Rate = 'usd'", "rate: Rate"),
                    ("rate: Rate = 'usd'", "rate: Rate = 'eur'"),
                    ("...rest: T[]", "rest: T[]"),
                    ("Promise<number>", "Promise<string>"),
                    (": Promise<number> {", " {"),
                    ("<T>", "<T, U>"),
                    ("<T>", "<T = string>"),
                    ("async function", "function"),
                    ("export async", "async"),
                    ("async function convert", "async function* convert"),
                    ("'./rate'", "'./other'"),
                    ("import { Rate }", "import { Other as Rate }"),
                    ("import { Rate } from './rate';", "type Rate = string;"),
                ],
            },
            // 引数を指す型と既定値は、名前を変えても同じ引数を指す。
            Case {
                lang,
                name: "isName",
                source: "function isName(value: unknown, other = value, make: (value: string) => void): value is string {\n  return typeof value === 'string';\n}\n",
                same: &[(
                    "(value: unknown, other = value, make: (value: string) => void): value is",
                    "(input: unknown, other = input, make: (input: string) => void): input is",
                )],
                different: &[
                    ("other = value", "other = isName"),
                    ("): value is string", "): other is string"),
                    ("): value is string", "): boolean"),
                ],
            },
            // 折り返した union と、型のメンバーの区切り。
            Case {
                lang,
                name: "open",
                source: "export function open(mode: 'read' | 'write', options: { depth: number, label?: string }): void {}\n",
                same: &[
                    (
                        "mode: 'read' | 'write'",
                        "mode:\n    | 'read'\n    | 'write'",
                    ),
                    (
                        "{ depth: number, label?: string }",
                        "{\n    depth: number;\n    label?: string;\n  }",
                    ),
                ],
                different: &[
                    ("'read' | 'write'", "'read'"),
                    ("'read' | 'write'", "'write' | 'read'"),
                    ("label?: string", "label: string"),
                    // 宣言ファイルから外す印と、次の行の診断を消す指示。
                    ("label?: string", "/** @internal */ label?: string"),
                    ("label?: string", "\n// @ts-expect-error\nlabel?: string"),
                ],
            },
            Case {
                lang,
                name: "Calc.add",
                source: "export class Calc<T> {\n  static add(this: void, { left, right }: Pair, extra: number): number {\n    return left + right;\n  }\n}\n",
                same: &[
                    ("static add", "public static add"),
                    ("static add", "static override add"),
                    (
                        "{ left, right }",
                        "{\n      left,\n      right: other,\n    }",
                    ),
                    ("add(this", "add (this"),
                    ("extra: number", "_extra: number"),
                ],
                different: &[
                    ("static add", "add"),
                    ("static add", "private static add"),
                    ("static add", "@cached()\n  static add"),
                    ("this: void", "this: Calc<string>"),
                    ("{ left, right }: Pair", "pair: Pair"),
                    ("extra: number", "@inject() extra: number"),
                    ("Calc<T>", "Calc<T extends string>"),
                    ("Calc<T>", "Total<T>"),
                    ("extra: number", "extra?: number"),
                ],
            },
            // 戻り値の型を書かない関数は、本体も同じときだけ。
            Case {
                lang,
                name: "area",
                source: "export function area(width: number, height: number) {\n  return width * height;\n}\n",
                same: &[(
                    "(width: number, height: number) {\n  return width * height;",
                    "(\n  w: number,\n  h: number,\n) {\n  // 面積\n  return w * h;",
                )],
                different: &[
                    ("width * height;", "String(width * height);"),
                    ("width * height;", "width * width;"),
                    (
                        "(width: number, height: number) {\n  return width * height;",
                        "(height: number, width: number) {\n  return width * height;",
                    ),
                ],
            },
            // `{ a }` は、変数の名前がそのまま戻り値のプロパティの名前になる。
            Case {
                lang,
                name: "pair",
                source: "export const pair = (left: number, { right, ...rest }: Row) => ({ left, right });\n",
                same: &[("(left: number,", "(\n  left: number,")],
                different: &[
                    (
                        "(left: number, { right, ...rest }: Row) => ({ left, right })",
                        "(first: number, { right, ...rest }: Row) => ({ first, right })",
                    ),
                    ("{ right, ...rest }", "{ right: rest, ...right }"),
                ],
            },
            Case {
                lang,
                name: "twice",
                source: "export const twice = async (value: number): Promise<number> => value * 2;\n",
                same: &[
                    ("value * 2", "value + value"),
                    ("value * 2", "{ return value * 2; }"),
                    (
                        "(value: number): Promise<number> => value * 2",
                        "(\n  n: number,\n): Promise<number> =>\n  n * 2",
                    ),
                ],
                different: &[
                    ("async (value", "(value"),
                    ("value: number", "value: string"),
                    ("const twice", "let twice"),
                    ("export const", "const"),
                    ("twice =", "twice: Twice ="),
                ],
            },
        ]);
    }
}

#[test]
fn javascript_headers_are_compared_by_contract() {
    check(&[
        Case {
            lang: LangId::Javascript,
            name: "total",
            source: "export function total(a, b = a, { rate, tax: t, fee = 1 }, [first, , last], ...rest) {\n  return a + b;\n}\n",
            same: &[
                ("(a, b = a,", "(\n  a,\n  b = a,"),
                ("...rest)", "...rest\n)"),
                ("(a, b = a,", "(x, y = x,"),
                ("tax: t", "tax: value"),
                ("{ rate,", "{ rate: r,"),
                ("fee = 1", "fee: cost = 1"),
                ("return a + b;", "return String(a);"),
            ],
            different: &[
                ("{ rate,", "{ price,"),
                ("tax: t", "vat: t"),
                ("fee = 1", "fee"),
                ("[first, , last]", "[first, last]"),
                ("b = a", "b"),
                ("b = a", "b = 1"),
                ("(a, b", "(a, c, b"),
                ("...rest", "rest"),
                ("function total", "async function total"),
                ("(a, b", "(/** @type {string} */ a, b"),
            ],
        },
        Case {
            lang: LangId::Javascript,
            name: "Calc.add",
            source: "class Calc {\n  static add(a, b) {\n    return a + b;\n  }\n}\nmodule.exports = { Calc };\n",
            same: &[("add(a, b)", "add(\n    a,\n    b,\n  )")],
            different: &[("static add", "add"), ("static add", "static *add")],
        },
        // 括弧の無い引数。
        Case {
            lang: LangId::Javascript,
            name: "twice",
            source: "export const twice = value => value * 2;\n",
            same: &[
                ("value => value * 2", "(value) => value * 2"),
                ("value => value * 2", "(n) => n + n"),
            ],
            different: &[
                ("value =>", "(value, extra) =>"),
                ("value =>", "() =>"),
                ("value =>", "({ value }) =>"),
            ],
        },
    ]);
}

#[test]
fn python_and_rust_headers_use_their_own_contracts() {
    check(&[
        Case {
            lang: LangId::Python,
            name: "Meter.scale",
            source: "from rates import Rate\n\n\nclass Meter:\n    def scale(self, value: int, rate: Rate = Rate.usd) -> int:\n        return value\n\n\nclass Gauge:\n    def scale(self, value):\n        return value\n",
            same: &[
                (
                    "(self, value: int, rate: Rate = Rate.usd)",
                    "(\n        self,\n        value: int,  # 数\n        rate: Rate = Rate.usd,\n    )",
                ),
                ("-> int:", "-> int:  # note"),
                ("return value", "return value + 1"),
                (
                    "from rates import Rate",
                    "import os\nfrom rates import Rate",
                ),
            ],
            different: &[
                ("value: int", "amount: int"),
                ("value: int", "value: str"),
                ("Rate.usd", "Rate.eur"),
                ("    def scale", "    @property\n    def scale"),
                ("def scale", "async def scale"),
                ("from rates import Rate", "from prices import Rate"),
            ],
        },
        Case {
            lang: LangId::Rust,
            name: "A.total",
            source: "use crate::Rate;\n\npub struct A;\npub struct B;\n\nimpl A {\n    pub fn total(&self, amount: u32, rate: Rate) -> u32 {\n        amount\n    }\n}\n\nimpl B {\n    pub fn total(&self) {}\n}\n",
            same: &[
                (
                    "(&self, amount: u32, rate: Rate)",
                    "(\n        &self,\n        amount: u32,\n        rate: Rate,\n    )",
                ),
                ("amount: u32, rate", "value: u32, _rate"),
                ("-> u32 {", "-> u32 { // note"),
            ],
            different: &[
                ("amount: u32", "amount: u64"),
                ("&self, amount", "self, amount"),
                (
                    "pub fn total(&self, amount",
                    "pub(crate) fn total(&self, amount",
                ),
                ("use crate::Rate;", "use crate::other::Rate;"),
            ],
        },
    ]);
}

#[test]
fn go_headers_are_compared_by_contract() {
    check(&[
        Case {
            lang: LangId::Go,
            name: "Total",
            source: "package calc\n\nimport \"example.com/m/rates\"\n\nfunc Total[K, V any](a int, b int, rate rates.Rate, rest ...V) (int, error) {\n\treturn a, nil\n}\n",
            same: &[
                (
                    "(a int, b int, rate rates.Rate, rest ...V)",
                    "(\n\ta int,\n\tb int,\n\trate rates.Rate,\n\trest ...V,\n)",
                ),
                ("a int, b int", "a, b int"),
                ("a int, b int", "x int, _ int"),
                (
                    "(a int, b int, rate rates.Rate, rest ...V)",
                    "(int, int, rates.Rate, ...V)",
                ),
                ("(int, error)", "(sum int, err error)"),
                ("[K, V any]", "[K any, V any]"),
                ("error) {", "error) { // note"),
                (
                    "import \"example.com/m/rates\"",
                    "import (\n\t\"fmt\"\n\n\t\"example.com/m/rates\"\n)",
                ),
            ],
            different: &[
                ("a int, b int", "a int"),
                ("a int, b int", "a, b int64"),
                ("a int, b int", "a *int, b int"),
                ("rest ...V", "rest []V"),
                ("(int, error)", "int"),
                ("(int, error)", "(error, int)"),
                ("[K, V any]", "[K comparable, V any]"),
                ("[K, V any]", "[K any]"),
                ("example.com/m/rates", "example.com/other/rates"),
                ("package calc", "package other"),
            ],
        },
        Case {
            lang: LangId::Go,
            name: "Rect.Area",
            source: "package calc\n\ntype Rect struct{ W int }\n\nfunc (r Rect) Area(scale int, each func(n int) int) int {\n\treturn r.W * scale\n}\n",
            same: &[
                ("(r Rect)", "(rect Rect)"),
                ("(r Rect)", "(Rect)"),
                (") int {\n", ") (int) {\n"),
                (") int {\n", ") (area int) {\n"),
                ("func(n int) int", "func(int) int"),
            ],
            different: &[
                ("(r Rect)", "(r *Rect)"),
                (") int {\n", ") {\n"),
                ("func(n int) int", "func(n int64) int"),
                ("type Rect struct{ W int }", "type Rect = Other"),
            ],
        },
    ]);
}

#[test]
fn java_headers_are_compared_by_contract() {
    check(&[
        Case {
            lang: LangId::Java,
            name: "Calc.total",
            source: "package p;\n\nimport java.util.List;\n\npublic class Calc {\n    public static <T> int total(int a, List<T> b, String... rest) throws IOException {\n        return a;\n    }\n\n    private int count;\n}\n",
            same: &[
                (
                    "(int a, List<T> b, String... rest)",
                    "(\n            int a,\n            List<T> b,\n            String... rest)",
                ),
                ("int a, ", "int a /* left */, "),
                ("throws IOException {", "throws IOException\n    {"),
                ("throws IOException {", "throws IOException { // note"),
                ("public static", "static public"),
                (
                    "public static",
                    "@SuppressWarnings(\"unused\")\n    public static",
                ),
                ("public static", "public static synchronized strictfp"),
                ("int a, ", "int value, "),
                (
                    "int a, List<T> b, String... rest",
                    "final int a, final List<T> b, final String... rest",
                ),
                (
                    "import java.util.List;",
                    "import java.util.List;\nimport java.util.Map;",
                ),
                ("private int count;", "private long count;"),
            ],
            different: &[
                ("int a, ", "long a, "),
                ("int a, ", ""),
                ("String... rest", "String[] rest"),
                ("<T> int", "<T extends Number> int"),
                ("<T> int", "<T> long"),
                ("throws IOException ", ""),
                ("throws IOException", "throws Exception"),
                ("public static", "public"),
                ("public static", "protected static"),
                ("public static", "public final static"),
                ("public static", "@Transactional\n    public static"),
                (
                    "public static",
                    "@Deprecated(since = \"2\")\n    public static",
                ),
                ("int a, ", "@NotNull int a, "),
                ("import java.util.List;", "import p.other.List;"),
                (
                    "import java.util.List;",
                    "import java.util.List;\nimport q.*;",
                ),
                (
                    "public static",
                    "@Deprecated\n    /** note */ @Cached\n    public static",
                ),
            ],
        },
        // 知らない注釈は、引数の名前を使うことがある。
        Case {
            lang: LangId::Java,
            name: "Orders.list",
            source: "class Orders {\n    @GetMapping(\"/orders\")\n    String list(@RequestParam int page) {\n        return \"\";\n    }\n}\n",
            same: &[(
                "(@RequestParam int page)",
                "(\n        @RequestParam int page\n    )",
            )],
            different: &[
                ("int page", "int number"),
                ("\"/orders\"", "\"/all\""),
                ("@RequestParam ", ""),
            ],
        },
        // 標準のものと同じ名前の、別の注釈。
        Case {
            lang: LangId::Java,
            name: "Calc.total",
            source: "import org.example.Deprecated;\n\nclass Calc {\n    int total(int a) {\n        return a;\n    }\n}\n",
            same: &[],
            different: &[("int total", "@Deprecated int total")],
        },
        // インターフェースのメソッドは、書かなくても public abstract。
        Case {
            lang: LangId::Java,
            name: "Shape.area",
            source: "interface Shape {\n    int area(int scale);\n}\n",
            same: &[
                ("int area", "public int area"),
                ("int area", "abstract public int area"),
                ("int scale", "final int s"),
            ],
            different: &[
                (
                    "int area(int scale);",
                    "default int area(int scale) { return 1; }",
                ),
                (
                    "int area(int scale);",
                    "static int area(int scale) { return 1; }",
                ),
                ("interface Shape", "interface Shape extends Base"),
            ],
        },
        // コンストラクター。
        Case {
            lang: LangId::Java,
            name: "Calc.Calc",
            source: "class Calc {\n    public Calc(int a, int b) {\n    }\n\n    public Calc(int a) {\n        this(a, 0);\n    }\n}\n",
            same: &[
                (
                    "Calc(int a, int b) {",
                    "Calc(\n            int x,\n            int y)\n    {",
                ),
                ("this(a, 0);", "this(a, 1);"),
            ],
            different: &[
                ("int a, int b", "int a, long b"),
                ("public Calc(int a) ", "Calc(int a) "),
            ],
        },
    ]);
}

#[test]
fn kotlin_headers_are_compared_by_contract() {
    check(&[
        Case {
            lang: LangId::Kotlin,
            name: "total",
            source: "package p\n\nimport p.rates.Rate\n\nfun <T> List<T>.total(a: Int, rate: Rate = Rate.USD, vararg rest: String): Int {\n    return a\n}\n",
            same: &[
                (
                    "(a: Int, rate: Rate = Rate.USD, vararg rest: String)",
                    "(\n    a: Int,\n    rate: Rate = Rate.USD, // note\n    vararg rest: String,\n)",
                ),
                ("(a: Int", "( a : Int"),
                ("fun <T>", "public fun <T>"),
                ("fun <T>", "@Suppress(\"unused\")\nfun <T>"),
                ("Int {\n    return a\n}", "Int = a"),
                (
                    "Int {\n    return a\n}",
                    "Int { // note\n    return a + 1\n}",
                ),
            ],
            different: &[
                ("a: Int", "b: Int"),
                ("a: Int", "a: Long"),
                ("Rate.USD", "Rate.EUR"),
                (" = Rate.USD", ""),
                ("vararg rest", "rest"),
                ("): Int {\n    return a\n}", ") = a"),
                ("fun <T>", "internal fun <T>"),
                ("fun <T>", "inline fun <T>"),
                ("fun <T>", "suspend fun <T>"),
                (
                    "fun <T>",
                    "@Deprecated(\"old\", ReplaceWith(\"sum(a)\"))\nfun <T>",
                ),
                (
                    "fun <T>",
                    "@Deprecated(\"old\", level = DeprecationLevel.ERROR)\nfun <T>",
                ),
                ("fun <T>", "@JvmName(\"sum\")\nfun <T>"),
                ("List<T>.", "Set<T>."),
                ("import p.rates.Rate", "import q.rates.Rate"),
                ("import p.rates.Rate", "import q.rates.OtherRate as Rate"),
                ("package p\n", "package q\n"),
            ],
        },
        // 型を書かない式の本体は、戻り値の型を決める。
        Case {
            lang: LangId::Kotlin,
            name: "twice",
            source: "fun twice(a: Int) = a * 2\n",
            same: &[("(a: Int) = a * 2", "(\n    a: Int,\n) =\n    a * 2")],
            different: &[("= a * 2", "= a.toString()"), ("= a * 2", ": Int = a * 2")],
        },
        // `override` の公開範囲は、書かなければ基底と同じ。
        Case {
            lang: LangId::Kotlin,
            name: "Calc.total",
            source: "class Calc : Base() {\n    override fun total(a: Int): Int = a\n}\n",
            same: &[("Int = a", "Int = a + 1")],
            different: &[("override fun", "public override fun")],
        },
    ]);
}

#[test]
fn swift_headers_are_compared_by_contract() {
    check(&[
        Case {
            lang: LangId::Swift,
            name: "total",
            source: "import Rates\n\npublic func total(a: Int, _ b: inout Int, scale c: Double = 1, each: @escaping (Int) -> Void) throws -> Int {\n    return a\n}\n",
            same: &[
                (
                    "(a: Int, _ b: inout Int,",
                    "(\n    a: Int, // left\n    _ b: inout Int,",
                ),
                ("throws -> Int {", "throws\n    -> Int\n{ // note"),
                ("a: Int", "a lhs: Int"),
                ("_ b", "_ value"),
                ("scale c", "scale factor"),
                ("public func", "@inlinable\npublic func"),
                ("public func", "@inline(__always)\npublic func"),
            ],
            different: &[
                ("a: Int", "b a: Int"),
                ("a: Int", "_ a: Int"),
                ("a: Int", "a: Int64"),
                ("inout ", ""),
                ("Double = 1", "Double = 2"),
                ("Double = 1", "Double"),
                ("@escaping ", ""),
                ("throws ", ""),
                ("throws ->", "async throws ->"),
                ("-> Int {", "-> Int? {"),
                ("public func", "func"),
                ("public func", "@MainActor\npublic func"),
                ("public func", "@available(*, deprecated)\npublic func"),
                ("public func", "@available(macOS 14, *)\npublic func"),
                ("public func", "@available(*, unavailable)\npublic func"),
                ("import Rates", "import Other"),
            ],
        },
        Case {
            lang: LangId::Swift,
            name: "Box.sum",
            source: "struct Box {\n    func sum(_ a: Int) -> Int {\n        return a\n    }\n}\n",
            same: &[
                ("func sum", "internal func sum"),
                (
                    "struct Box {\n",
                    "struct Box {\n    #if DEBUG\n    var log = 1\n    #endif\n",
                ),
            ],
            different: &[
                ("func sum", "mutating func sum"),
                ("func sum", "static func sum"),
                ("func sum", "private func sum"),
                ("struct Box", "struct Box<T>"),
                (
                    "    func sum(_ a: Int) -> Int {\n        return a\n    }\n",
                    "    #if DEBUG\n    func sum(_ a: Int) -> Int {\n        return a\n    }\n    #endif\n",
                ),
            ],
        },
        // 公開範囲を書いた extension の中では、書かない宣言もその範囲になる。
        Case {
            lang: LangId::Swift,
            name: "Box.sum",
            source: "public extension Box {\n    static func sum(_ a: Int) -> Int {\n        return a\n    }\n}\n",
            same: &[],
            different: &[
                ("static func", "internal static func"),
                ("public extension", "extension"),
            ],
        },
    ]);
}

#[test]
fn csharp_headers_are_compared_by_contract() {
    check(&[
        Case {
            lang: LangId::CSharp,
            name: "Calc.Total",
            source: "using Lib.Rates;\n\nnamespace Lib\n{\n    public static class Calc\n    {\n        public static int Total<T>(this Rate a, ref int b, string c = \"x\", params int[] rest) where T : class\n        {\n            return b;\n        }\n    }\n}\n",
            same: &[
                (
                    "(this Rate a, ref int b, string c = \"x\", params int[] rest)",
                    "(\n            this Rate a,\n            ref int b, // note\n            string c = \"x\",\n            params int[] rest)",
                ),
                ("where T : class\n        {", "where T : class { // note"),
                (
                    "where T : class\n        {\n            return b;\n        }",
                    "where T : class => b;",
                ),
                ("return b;", "return b + 1;"),
                ("public static int", "static public int"),
                (
                    "public static int",
                    "[System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.AggressiveInlining)]\n        public static int",
                ),
            ],
            different: &[
                ("Rate a", "Rate x"),
                ("this Rate a", "Rate a"),
                ("ref int b", "out int b"),
                ("ref int b", "int b"),
                ("string c = \"x\"", "string c = \"y\""),
                ("string c = \"x\"", "string c"),
                ("params int[]", "int[]"),
                ("where T : class", "where T : struct"),
                ("public static int", "public static long"),
                ("public static int", "internal static int"),
                ("public static int", "public static async int"),
                (
                    "public static int",
                    "[System.Obsolete]\n        public static int",
                ),
                (
                    "public static int",
                    "[Obsolete(\"use Sum\", true)]\n        public static int",
                ),
                (
                    "public static int",
                    "[Conditional(\"DEBUG\")]\n        public static int",
                ),
                (
                    "public static int",
                    "[return: MaybeNull]\n        public static int",
                ),
                ("using Lib.Rates;", "using Other.Rates;"),
                ("namespace Lib\n", "namespace Other\n"),
            ],
        },
        // ファイル範囲の名前空間。
        Case {
            lang: LangId::CSharp,
            name: "Calc.Total",
            source: "namespace Lib;\n\nclass Calc\n{\n    int Total(int a) => a;\n}\n",
            same: &[
                ("int Total", "private int Total"),
                ("(int a) => a;", "(int a)\n        => a + 1;"),
            ],
            different: &[
                ("namespace Lib;", "namespace Other;"),
                ("int Total", "public int Total"),
            ],
        },
        Case {
            lang: LangId::CSharp,
            name: "IShape.Area",
            source: "interface IShape\n{\n    int Area(int scale);\n}\n",
            same: &[("int Area", "public int Area")],
            different: &[
                ("int Area", "private int Area"),
                ("int Area(int scale);", "int Area(int scale) => 1;"),
            ],
        },
    ]);
}

#[test]
fn php_headers_are_compared_by_contract() {
    check(&[
        Case {
            lang: LangId::Php,
            name: "Calc.total",
            source: "<?php\n\nnamespace Lib;\n\nuse Lib\\Rates\\Rate;\n\nclass Calc\n{\n    public static function total(int $a, ?Rate &$b = null, string ...$rest): int\n    {\n        return $a;\n    }\n}\n",
            same: &[
                (
                    "(int $a, ?Rate &$b = null, string ...$rest): int\n    {",
                    "(\n        int $a, // left\n        ?Rate &$b = null,\n        string ...$rest,\n    ): int {",
                ),
                ("): int\n", "): int // note\n"),
                ("public static", "static public"),
                ("public static", "static"),
                (
                    "public static",
                    "#[\\Override, \\ReturnTypeWillChange]\n    public static",
                ),
                ("int $a", "#[\\SensitiveParameter] int $a"),
                ("return $a;", "return $a + 1;"),
            ],
            different: &[
                ("int $a", "int $x"),
                ("int $a", "string $a"),
                ("?Rate &$b", "?Rate $b"),
                ("= null", "= 1"),
                ("...$rest", "$rest"),
                ("): int", "): ?int"),
                ("): int", ")"),
                ("public static", "public"),
                ("public static", "protected static"),
                ("public static", "final public static"),
                ("public static", "#[Route('/total')]\n    public static"),
                ("public static", "#[\\Deprecated]\n    public static"),
                // 名前空間の中では、`Lib\Override` を指す。
                ("public static", "#[Override]\n    public static"),
                ("use Lib\\Rates\\Rate;", "use Other\\Rate;"),
                ("namespace Lib;", "namespace Other;"),
            ],
        },
        Case {
            lang: LangId::Php,
            name: "helper",
            source: "<?php\nfunction helper($a, $b = 1) {\n    return $a;\n}\n",
            same: &[
                ("helper($a, $b = 1) {", "helper(\n    $a,\n    $b = 1\n)\n{"),
                ("helper($a", "helper(#[SensitiveParameter] $a"),
            ],
            different: &[
                ("function helper", "#[Deprecated]\nfunction helper"),
                ("function helper", "function &helper"),
                ("$b = 1", "$b"),
                (") {", "): int {"),
            ],
        },
    ]);
}

#[test]
fn ruby_headers_are_compared_by_contract() {
    check(&[
        Case {
            lang: LangId::Ruby,
            name: "Calc.total",
            source: "module Shop\n  class Calc\n    def total(a, b = a, *rest, (x, y), key:, opt: 1, **others, &block)\n      a\n    end\n  end\nend\n",
            same: &[
                (
                    "(a, b = a, *rest, (x, y), key:, opt: 1, **others, &block)",
                    "(\n      a,\n      b = a,\n      *rest,\n      (x, y),\n      key:,\n      opt: 1,\n      **others,\n      &block\n    ) # note",
                ),
                ("(a, b = a, *rest, (x, y),", "(c, d = c, *, (e, f),"),
                ("      a\n", "      b\n"),
            ],
            different: &[
                ("key:", "name:"),
                ("opt: 1", "opt:"),
                ("opt: 1", "opt: 2"),
                ("b = a", "b"),
                ("b = a", "b = 1"),
                ("*rest, ", ""),
                ("(x, y)", "(x, y, z)"),
                ("**others, ", ""),
                ("def total", "def self.total"),
                ("    def total", "    private\n\n    def total"),
                ("    def total", "    private def total"),
                ("    end\n  end", "    end\n    private :total\n  end"),
                ("class Calc", "class Calc < Base"),
                ("module Shop", "module Store"),
            ],
        },
        // 式で書いた本体と、括弧の無い引数。
        Case {
            lang: LangId::Ruby,
            name: "Calc.twice",
            source: "class Calc\n  def twice(a) = a * 2\nend\n",
            same: &[
                ("a * 2", "a + a"),
                ("def twice(a) = a * 2", "def twice(n) = n * 2"),
                ("def twice(a) = a * 2", "def twice(a)\n    a * 2\n  end"),
                ("def twice(a) = a * 2", "def twice a\n    a * 2\n  end"),
            ],
            different: &[
                ("twice(a) =", "twice(a, b) ="),
                ("twice(a) =", "twice(a:) ="),
                ("twice(a) =", "twice(*a) ="),
            ],
        },
        Case {
            lang: LangId::Ruby,
            name: "Box.level=",
            source: "class Box\n  def level=(value)\n    @level = value\n  end\nend\n",
            same: &[("(value)", "(value) # setter"), ("(value)", "(v)")],
            different: &[("level=(value)", "level=(value = 1)")],
        },
    ]);
}

#[test]
fn c_headers_are_compared_by_contract() {
    for lang in [LangId::C, LangId::Cpp] {
        check(&[Case {
            lang,
            name: "total",
            source: "#include \"rates.h\"\n\ntypedef int rate_t;\n\nstatic inline const int *total(int a, rate_t *b, char c[8], int (*each)(int))\n{\n    return b;\n}\n",
            same: &[
                (
                    "(int a, rate_t *b, char c[8], int (*each)(int))\n{",
                    "(int a, /* left */\n      rate_t *b,\n      char c[8],\n      int (*each)(int)) { // note",
                ),
                (" *total(", " *\ntotal("),
                ("int a, rate_t *b, char c[8]", "int x, rate_t *y, char z[8]"),
                (
                    "(int a, rate_t *b, char c[8], int (*each)(int))",
                    "(int, rate_t *, char [8], int (*)(int))",
                ),
                ("int a, ", "const int a, "),
                ("static inline", "inline static"),
                ("return b;", "return 0;"),
            ],
            different: &[
                ("int a, ", "long a, "),
                ("int a, ", ""),
                ("rate_t *b", "rate_t b"),
                ("rate_t *b", "const rate_t *b"),
                ("rate_t *b", "rate_t *const b"),
                ("c[8]", "c[9]"),
                ("(*each)(int)", "(*each)(long)"),
                ("const int *total", "int *total"),
                ("static inline", "static"),
                ("typedef int rate_t;", "typedef long rate_t;"),
                ("#include \"rates.h\"", "#include \"other.h\""),
            ],
        }]);
    }
    // 型を後ろに書く古い定義は比べない。
    let old = "int total(a, b) int a; int b; { return a; }\n";
    assert!(!is_unchanged(LangId::C, old, old, "total"));
    // マクロで書いた引数の名前は、型かもしれない。
    check(&[Case {
        lang: LangId::C,
        name: "run",
        source: "int run(int argc, void *UNUSED(data)) { return argc; }\n",
        same: &[("int argc,", "int count,")],
        different: &[("UNUSED(data)", "OTHER(data)")],
    }]);
}

#[test]
fn cpp_headers_are_compared_by_contract() {
    check(&[
        Case {
            lang: LangId::Cpp,
            name: "twice",
            source: "namespace lib {\n\ntemplate <typename T, int N = 2>\ninline T twice(const T& a, int count = N, T&& other = T(), Args&&... rest)\n{\n    return a;\n}\n\n}  // namespace lib\n",
            same: &[
                (
                    "(const T& a, int count = N, T&& other = T(), Args&&... rest)\n{",
                    "(\n    const T& a,\n    int count = N,\n    T&& other = T(),\n    Args&&... rest) {",
                ),
                ("const T& a, int count", "const T& x, int"),
                ("int count = N", "const int count = N"),
                ("inline T twice", "[[maybe_unused]] inline T twice"),
                ("int count = N", "[[maybe_unused]] int count = N"),
                ("return a;", "return a + a;"),
            ],
            different: &[
                ("const T& a", "T& a"),
                ("const T& a", "T a"),
                ("T&& other", "T& other"),
                ("count = N", "count = 3"),
                ("int N = 2", "int N = 3"),
                ("typename T,", "typename T, typename U,"),
                ("inline T twice", "constexpr T twice"),
                ("inline T twice", "[[noreturn]] inline T twice"),
                ("inline T twice", "[[nodiscard]] inline T twice"),
                ("rest)\n{", "rest) noexcept\n{"),
                ("inline T twice", "inline T* twice"),
                (
                    "inline T twice(const T& a, int count = N, T&& other = T(), Args&&... rest)",
                    "inline auto twice(const T& a, int count = N, T&& other = T(), Args&&... rest) -> T",
                ),
                ("namespace lib {", "namespace other {"),
            ],
        },
        Case {
            lang: LangId::Cpp,
            name: "Shape.area",
            source: "class Shape : public Base {\npublic:\n    virtual int area(int scale) const { return size_ * scale; }\n\nprivate:\n    int size_;\n};\n",
            same: &[
                ("int scale", "int s"),
                ("const {", "const override {"),
                ("const {", "const\n    {"),
            ],
            different: &[
                (") const {", ") {"),
                ("virtual int", "int"),
                ("const {", "const final {"),
                ("const {", "const noexcept {"),
                ("public:\n    virtual", "protected:\n    virtual"),
            ],
        },
        // 型を書かない戻り値は、本体が決める。
        Case {
            lang: LangId::Cpp,
            name: "make",
            source: "inline auto make(int a) { return a; }\n",
            same: &[(
                "(int a) { return a; }",
                "(\n    int b)\n{\n    return b;\n}",
            )],
            different: &[("return a;", "return 1.0;")],
        },
        // コンストラクターの初期化子は、本体の一部。
        Case {
            lang: LangId::Cpp,
            name: "Shape.Shape",
            source: "class Shape {\npublic:\n    explicit Shape(int size) : size_(size) {}\n    int size_;\n};\n",
            same: &[
                (": size_(size)", "\n        : size_(size * 2)"),
                ("(int size) : size_(size)", "(int s) : size_(s)"),
            ],
            different: &[("explicit ", ""), ("int size)", "long size)")],
        },
    ]);
}

#[test]
fn zig_and_shell_headers_are_compared_by_contract() {
    check(&[
        Case {
            lang: LangId::Zig,
            name: "total",
            source: "const Rate = @import(\"rates.zig\").Rate;\n\npub fn total(comptime T: type, a: T, b: *const Rate, len: usize) callconv(.C) Rate {\n    return a;\n}\n",
            same: &[
                (
                    "(comptime T: type, a: T, b: *const Rate, len: usize)",
                    "(\n    comptime T: type,\n    a: T, // left\n    b: *const Rate,\n    len: usize,\n)",
                ),
                ("(comptime T: type, a: T,", "(comptime V: type, x: V,"),
                ("Rate {\n", "Rate { // note\n"),
                ("return a;", "return b;"),
            ],
            different: &[
                ("a: T", "a: u8"),
                ("comptime T", "T"),
                ("*const Rate", "*Rate"),
                (") Rate {", ") !Rate {"),
                ("(.C)", "(.Inline)"),
                ("pub fn", "fn"),
                ("pub fn", "pub inline fn"),
                ("\"rates.zig\"", "\"other.zig\""),
            ],
        },
        // エラーの種類を書かない戻り値は、本体が決める。
        Case {
            lang: LangId::Zig,
            name: "S.load",
            source: "pub const S = struct {\n    pub fn load(self: S) !u8 {\n        return error.Missing;\n    }\n};\n",
            same: &[("(self: S)", "(\n        s: S,\n    )")],
            different: &[
                ("error.Missing", "error.Denied"),
                ("struct {\n", "packed struct {\n"),
            ],
        },
        Case {
            lang: LangId::Bash,
            name: "total",
            source: "total() {\n  echo \"$1\"\n}\n",
            same: &[
                ("total() {", "function total {"),
                ("total() {", "function total() {"),
                ("total() {", "total()\n{ # note"),
                ("echo \"$1\"", "echo \"$2\""),
            ],
            different: &[
                ("{\n  echo \"$1\"\n}", "(\n  echo \"$1\"\n)"),
                ("}\n", "} >&2\n"),
            ],
        },
    ]);
}

/// 呼び出す側の警告を止める注釈は、足すときだけ害が無い。
#[test]
fn quieting_annotations_may_be_added_but_not_removed() {
    for (lang, name, plain, quiet) in [
        (
            LangId::Swift,
            "total",
            "public func total(_ a: Int) -> Int {\n    return a\n}\n",
            "@discardableResult\npublic func total(\n    _ a: Int\n) -> Int {\n    return a\n}\n",
        ),
        (
            LangId::Java,
            "Calc.total",
            "class Calc {\n    static <T> int total(T... a) {\n        return 1;\n    }\n}\n",
            "class Calc {\n    @SafeVarargs\n    static <T> int total(final T... a) {\n        return 1;\n    }\n}\n",
        ),
    ] {
        for (old, new, expected) in [
            (plain, quiet, true),
            (quiet, quiet, true),
            (quiet, plain, false),
        ] {
            assert_eq!(
                is_unchanged(lang, old, new, name),
                expected,
                "{lang}: {new}"
            );
        }
    }
}

/// 警告を出す注釈の付け外しは変化とみなすが、付いたままの宣言の書き方の変更は、ほかの宣言と同じに比べる。
#[test]
fn headers_with_warning_annotations_are_still_compared() {
    check(&[
        Case {
            lang: LangId::Java,
            name: "Calc.total",
            source: "class Calc {\n    @Deprecated(since = \"2\")\n    public int total(int a) {\n        return a;\n    }\n}\n",
            same: &[
                ("(int a) {", "(\n            int value)\n    {"),
                ("(since = \"2\")", "( since=\"2\" )"),
            ],
            different: &[
                ("int a", "long a"),
                ("since = \"2\"", "forRemoval = true"),
                ("class Calc {", "@interface Deprecated {}\n\nclass Calc {"),
            ],
        },
        Case {
            lang: LangId::Swift,
            name: "total",
            source: "@available(*, deprecated, message: \"use sum\")\nfunc total(_ a: Int) -> Int {\n    return a\n}\n",
            same: &[("_ a: Int", "_ value: Int")],
            different: &[("deprecated, message", "unavailable, message")],
        },
        Case {
            lang: LangId::Cpp,
            name: "total",
            source: "[[nodiscard]] inline int total(int a)\n{\n    return a;\n}\n",
            same: &[("(int a)\n{", "(int value) {")],
            different: &[("nodiscard", "deprecated")],
        },
    ]);
}

/// 同じ名前の宣言は、囲む宣言と並ぶ順が 1 対 1 に対応するときだけ比べる。
#[test]
fn same_named_declarations_are_paired_by_owner_and_order() {
    let lang = LangId::Java;
    let source = |first: &str, second: &str, third: &str| {
        format!(
            "class A {{\n    int f({first}) {{ return 1; }}\n    int f({second}) {{ return 2; }}\n}}\n\nclass B {{\n    int f({third}) {{ return 3; }}\n}}\n"
        )
    };
    let old = source("int a", "int a, int b", "int a");
    let result = |new: &str| {
        let unchanged = compare(lang, &old, new, "f");
        (
            unchanged.contains_member("A.f"),
            unchanged.contains_member("B.f"),
            unchanged.contains_name("f"),
        )
    };
    for (new, expected) in [
        (
            source("int x", "\n int a,\n int b", "final int a"),
            (true, true, true),
        ),
        // 片方の型だけを変えたら、名前だけで引く側には変わっていないと言わない。
        (
            source("int x", "int a, int b", "long a"),
            (true, false, false),
        ),
        (
            source("int a", "int a, long b", "int a"),
            (false, true, false),
        ),
        (
            source("int a, int b", "int a", "int a"),
            (false, true, false),
        ),
        // オーバーロードを足すと、呼び出しの解決が変わりうる。
        (
            source("int x", "int a, int b", "int a").replacen(
                "class B {\n",
                "class B {\n    int f() { return 0; }\n",
                1,
            ),
            (true, false, false),
        ),
        // 別の型に、同じ名前のメソッドを足した。
        (
            format!(
                "{}class C {{\n    int f() {{ return 0; }}\n}}\n",
                source("int x", "int a, int b", "int a")
            ),
            (true, true, false),
        ),
        (old.replace("class B", "class D"), (true, false, false)),
    ] {
        assert_eq!(result(&new), expected, "{new}");
    }
}

/// 型に属さない関数と、同じ名前のメソッドを取り違えない。
#[test]
fn functions_are_not_confused_with_methods_of_the_same_name() {
    let old = "export class A {\n  total(a: number): number { return a; }\n}\nexport function total(a: number): number { return a; }\n";
    let function = "export function total(a: number)";
    let new = old
        .replace(function, "export function total(\n  value: number,\n)")
        .replace("  total(a: number)", "  total(a: string)");
    let unchanged = compare(LangId::Typescript, old, &new, "total");
    assert!(unchanged.contains_member("total"));
    assert!(!unchanged.contains_member("A.total"));
    assert!(!unchanged.contains_name("total"));
}

/// 表のほかに直接書いた種別と欄も、使う言語の文法に実在すること。
#[test]
fn names_written_outside_the_tables_exist_in_the_grammars() {
    const JS: &[LangId] = &[LangId::Javascript, LangId::Typescript, LangId::Tsx];
    const TS: &[LangId] = &[LangId::Typescript, LangId::Tsx];
    const C_FAMILY: &[LangId] = &[LangId::C, LangId::Cpp];
    type Names = &'static [&'static str];
    // (言語, 名前のある種別, 綴りがそのまま種別になる語, 欄)
    let used: &[(&[LangId], Names, Names, Names)] = &[
        (
            JS,
            &[
                "export_statement",
                "import_specifier",
                "namespace_import",
                "object_assignment_pattern",
                "pair_pattern",
                "shorthand_property_identifier",
                "shorthand_property_identifier_pattern",
                "string",
            ],
            &["set"],
            &[
                "alias",
                "declaration",
                "left",
                "parameter",
                "parameters",
                "right",
                "source",
            ],
        ),
        (
            TS,
            &[
                "array_pattern",
                "import_require_clause",
                "interface_body",
                "intersection_type",
                "object_pattern",
                "object_type",
                "required_parameter",
                "template_literal_type",
                "union_type",
            ],
            &["readonly"],
            &["pattern", "return_type", "type"],
        ),
        (
            &[LangId::Go],
            &[
                "dot",
                "parameter_declaration",
                "parameter_list",
                "type_parameter_declaration",
                "variadic_parameter_declaration",
            ],
            &[],
            &["name", "path", "result", "type"],
        ),
        (
            &[LangId::Java],
            &["asterisk", "variable_declarator"],
            &["final"],
            &["name", "parameters"],
        ),
        (
            &[LangId::Kotlin],
            &["modifiers", "simple_identifier"],
            &["=", ":"],
            &[],
        ),
        (
            &[LangId::Swift],
            &["parameter", "simple_identifier", "visibility_modifier"],
            &["extension"],
            &["name"],
        ),
        (&[LangId::CSharp], &["attribute"], &[], &["parameters"]),
        (
            &[LangId::Php],
            &["attribute", "attribute_group"],
            &[],
            &["parameters"],
        ),
        (
            C_FAMILY,
            &[
                "function_declarator",
                "identifier",
                "parenthesized_declarator",
                "primitive_type",
                "sized_type_specifier",
                "type_qualifier",
            ],
            &[],
            &["declarator", "parameters", "type"],
        ),
        (
            &[LangId::Cpp],
            &[
                "field_initializer_list",
                "placeholder_type_specifier",
                "qualified_identifier",
                "reference_declarator",
                "trailing_return_type",
                "variadic_declarator",
                "virtual_specifier",
            ],
            &["namespace"],
            &["name"],
        ),
        (
            &[LangId::Zig],
            &["error_union_type", "parameters"],
            &[],
            &["error", "member", "name", "type"],
        ),
        (
            &[LangId::Ruby],
            &[
                "block_parameter",
                "destructured_parameter",
                "hash_splat_parameter",
                "method_parameters",
                "optional_parameter",
                "splat_parameter",
            ],
            &[],
            &["method", "name", "parameters"],
        ),
        (
            &[LangId::Python],
            &["identifier", "wildcard_import"],
            &[],
            &["parameters", "return_type", "type", "value"],
        ),
    ];
    for (langs, named, words, fields) in used {
        for lang in *langs {
            let language = lang.ts_language();
            for (kinds, is_named) in [(named, true), (words, false)] {
                for kind in *kinds {
                    let id = language.id_for_node_kind(kind, is_named);
                    assert_ne!(id, 0, "{lang}: 実在しないノード名 \"{kind}\"");
                }
            }
            for field in *fields {
                assert!(
                    language.field_id_for_name(field).is_some(),
                    "{lang}: 欄 `{field}` が文法に無い"
                );
            }
        }
    }
}

/// 名前で引けない宣言・構文エラー・同じ名前の値の宣言があれば、変わっていないとは言わない。
#[test]
fn unreadable_declarations_are_never_unchanged() {
    let lang = LangId::Typescript;
    let old = "export function total(a: number): number { return a; }\n";
    let wrapped = "export function total(\n  a: number,\n): number { return a; }\n";
    assert!(is_unchanged(lang, old, wrapped, "total"));
    for new in [
        format!("{wrapped}const broken = ;\n"),
        format!("{wrapped}namespace n {{ const total = 1; }}\n"),
        "export const total = (a: number): number => a;\n".to_owned(),
        "export const total = 1;\n".to_owned(),
        "export function other(a: number): number { return a; }\n".to_owned(),
    ] {
        assert!(!is_unchanged(lang, old, &new, "total"), "{new}");
        assert!(!is_unchanged(lang, &new, old, "total"), "{new}");
    }
}

/// 公開する文と、宣言そのものの名前を差し替える文が変われば、見出しが同じでも別のものを指す。
#[test]
fn rebinding_the_declared_name_is_a_change() {
    let old = "function total(a) {\n  return a;\n}\nmodule.exports = { total };\n";
    let wrapped = old.replace("(a)", "(\n  a,\n)");
    assert!(is_unchanged(LangId::Javascript, old, &wrapped, "total"));
    for exported in [
        "module.exports = { sum: total };",
        "module.exports = { total: other };",
        "module.exports = { total };\ntotal = deprecate(total);",
    ] {
        let new = wrapped.replace("module.exports = { total };", exported);
        assert!(
            !is_unchanged(LangId::Javascript, old, &new, "total"),
            "{new}"
        );
    }
    // 関数の中の同じ名前は、宣言の指す先を変えない。
    let new = format!("{wrapped}function run() {{\n  const total = 1;\n  return total;\n}}\n");
    assert!(!is_unchanged(LangId::Javascript, old, &new, "total"));
    let new = format!("{wrapped}function run(total) {{\n  total = 1;\n}}\n");
    assert!(is_unchanged(LangId::Javascript, old, &new, "total"));
}

/// 何千段の入れ子でも、祖先を辿り直さずに終わる。
#[test]
fn deeply_nested_declarations_are_compared_iteratively() {
    // 入れ子の関数にすると、比較ではなくシンボルの抽出に時間がかかる。
    let depth = 3_000;
    let nested = |inner: &str| {
        format!(
            "{}{inner}{}",
            "if (ready) {\n".repeat(depth),
            "}\n".repeat(depth)
        )
    };
    let union = (0..depth).map(|i| format!("'{i}'")).collect::<Vec<_>>();
    let old = nested(&format!(
        "function total(a: {}): number {{ return 1; }}\n",
        union.join(" | ")
    ));
    let new = old.replace("total(a:", "total(\n  b:\n    |");
    assert!(is_unchanged(LangId::Typescript, &old, &new, "total"));
    let changed = new.replace("'7'", "'8'");
    assert!(!is_unchanged(LangId::Typescript, &old, &changed, "total"));
}
