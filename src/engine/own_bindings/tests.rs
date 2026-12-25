use super::*;
use crate::engine::parser;

fn read_source(lang: LangId, name: &str, source: &str) -> (OwnBindings, Vec<Point>) {
    let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
    assert!(!tree.root_node().has_error(), "{lang}: {source}");
    let found = read(tree.root_node(), source.as_bytes(), lang, &|found| {
        found == name
    });
    let is_part = |c: char| c.is_alphanumeric() || c == '_';
    let sites = source
        .match_indices(name)
        .filter(|(start, word)| {
            !source[..*start].ends_with(is_part)
                && !source[start + word.len()..].starts_with(is_part)
        })
        .map(|(start, _)| {
            let before = &source[..start];
            let row = before.matches('\n').count();
            Point::new(row, start - before.rfind('\n').map_or(0, |end| end + 1))
        })
        .collect();
    (found, sites)
}

/// `source` に現れる `name` の判定 (出現順)。`.` = 関数もメソッドも指さない、m = 型に属さない関数を指さない、
/// u = 修飾の無い関数の名前、K = 決めずに残す。
fn sites(lang: LangId, name: &str, source: &str) -> String {
    let (found, sites) = read_source(lang, name, source);
    sites
        .iter()
        .map(|at| {
            if found.not_callable.contains(at) {
                '.'
            } else if found.not_free.contains(at) {
                'm'
            } else if found.unqualified.contains_key(at) {
                'u'
            } else {
                'K'
            }
        })
        .collect()
}

fn check(lang: LangId, cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        assert_eq!(
            sites(lang, "convert", source),
            *expected,
            "{lang}: {source}"
        );
    }
}

#[test]
fn c_names_are_hidden_by_variables_and_members() {
    check(
        LangId::C,
        &[
            ("struct row { int convert; };", "m"),
            ("struct row r = { .convert = 1 };", "m"),
            (
                "void f(struct row *r) { r->convert = convert; (*r).convert(1); run(&convert); }",
                "mKmK",
            ),
            // 引数は、関数の中だけ。
            ("int f(int convert) { return convert(1) + convert; }", "..."),
            (
                "int f(int convert) { return 0; }\nint g(void) { return convert(1); }",
                ".K",
            ),
            ("void g(int convert);\nvoid h(void) { convert(1); }", ".K"),
            (
                "int (*pick(int convert))(int) { return convert ? a : b; }",
                "..",
            ),
            // 変数は、宣言子の終わりからブロックの終わりまで。
            (
                "void f(void) { convert(1); { int convert = 2; convert++; } convert(3); }",
                "K..K",
            ),
            (
                "void f(void) { for (int convert = 0; convert < 3; convert++) {} convert(1); }",
                "...K",
            ),
            ("void f(void) { row_t *convert; convert->a = 1; }", ".."),
            (
                "void f(void) { row_t convert = make(); use(convert); }",
                "..",
            ),
            (
                "void f(void) { int (*convert)(int) = pick(); convert(1); }",
                "..",
            ),
            // 関数の宣言と、typedef した型の関数の宣言。
            (
                "void f(void) { extern int convert(int); convert(1); }",
                "KK",
            ),
            ("void f(void) { fn_t convert; convert(1); }", "KK"),
            // 外側の変数を、内側の関数の宣言が隠す。
            (
                "void f(int convert) { { extern int convert(int); convert(1); } { fn_t convert; convert(2); } use(convert); }",
                ".KKKK.",
            ),
            (
                "void f(int convert) {\n#ifdef X\n    extern int convert(int);\n#endif\n    use(convert);\n}",
                ".K.",
            ),
            // 無くなる構成のある宣言。
            (
                "void f(void) {\n#ifdef X\n    int convert = 0;\n#endif\n    convert(1);\n}",
                ".K",
            ),
            ("enum mode { convert };", "."),
            (
                "static int convert = 1;\nint f(void) { return convert; }",
                "..",
            ),
            // 直下の `static` 関数は、ファイルのどこでもそれを指す。
            (
                "static int convert(int x) { return x; }\nint f(void) { return convert(1) + run(&convert); }",
                "mmm",
            ),
            (
                "int convert(int x) { return x; }\nint f(void) { return convert(1); }",
                "KK",
            ),
            (
                "#ifdef X\nstatic int convert(int x) { return x; }\n#endif\nint f(void) { return convert(1); }",
                "KK",
            ),
        ],
    );
}

#[test]
fn cpp_names_are_hidden_by_variables_but_not_by_functions() {
    check(
        LangId::Cpp,
        &[
            (
                "void f(Row& r, int convert) { r.convert(1); shop::convert(2); use(convert); }",
                ".mK.",
            ),
            ("int f(int a, int convert = 1) { return convert; }", ".."),
            (
                "void f() { auto [convert, b] = pair(); use(convert); }",
                "..",
            ),
            // 変えた関数を入れた変数かもしれない。
            (
                "void f() { auto convert = shop::convert; convert(1); }",
                ".KK",
            ),
            (
                "void f() { for (auto convert : xs) { use(convert); } convert(1); }",
                "..K",
            ),
            (
                "void f() { try {} catch (Error& convert) { use(convert); } convert(1); }",
                "..K",
            ),
            (
                "void f() { auto g = [convert = 1](int x) { return convert; }; convert(1); }",
                "..K",
            ),
            (
                "void f() { auto g = [](int convert) { return convert; }; convert(1); }",
                "..K",
            ),
            (
                "void f() { if (int convert = g(); convert) {} convert(1); }",
                "..K",
            ),
            ("template <int convert> int h() { return convert; }", ".."),
            // 引数の型の名前空間の関数も、多重定義も選ばれうる。
            (
                "namespace a { static int convert(Text x) { return 1; } int f(Money m) { return convert(m); } }",
                "KK",
            ),
            ("void f() { Row convert(Other); convert(1); }", "KK"),
        ],
    );
}

#[test]
fn java_methods_are_named_only_in_calls_and_references() {
    check(
        LangId::Java,
        &[
            (
                "class A { int convert; A(int convert) { this.convert = convert; } }",
                "....",
            ),
            (
                "class A { int f(A o) { int convert = o.convert; return convert() + o.convert(1) + A.super.convert(2) + convert; } }",
                "..KKK.",
            ),
            (
                "class A { Runnable g() { return this::convert; } Runnable h() { return convert::run; } }",
                "K.",
            ),
            (
                "class A { void f(int... convert) { for (int convert : xs) {} xs.map(convert -> convert + 1); } }",
                "....",
            ),
            (
                "class A { void f() { convert: for (;;) { break convert; } } }",
                "..",
            ),
            ("enum E { convert }", "."),
            // メソッドとして宣言するか、メソッドを作るもの。
            ("@Ann(convert = 1) class A {}", "K"),
            ("@interface Ann { int convert() default 1; }", "K"),
            ("record Row(int convert) {}", "K"),
            ("import static demo.Rates.convert;\nclass A {}", "K"),
        ],
    );
}

#[test]
fn csharp_names_are_hidden_by_variables_and_parameters() {
    check(
        LangId::CSharp,
        &[
            (
                "class A { public int convert { get; set; } }\nclass B { public int convert; }",
                "..",
            ),
            (
                "class A { int F(int convert) { return convert + convert(1); } int G() => convert(1); }",
                "...K",
            ),
            ("class A { int F(int convert) => convert; }", ".."),
            // 変数は、宣言したブロックの全体で効く。
            (
                "class A { int F() { var f = convert; { int convert = 2; convert++; } return convert(1); } }",
                "K..K",
            ),
            (
                "class A { void F() { foreach (var convert in xs) { G(convert); } convert(1); } }",
                "..K",
            ),
            (
                "class A { void F() { try { } catch (Exception convert) { G(convert); } convert(1); } }",
                "..K",
            ),
            (
                "class A { void F() { xs.Select(convert => convert + 1); xs.Select((convert, y) => convert); } }",
                "....",
            ),
            (
                "class A { void F() { int Local(int convert) { return convert; } convert(1); } }",
                "..K",
            ),
            (
                "class A { void F() { G(convert: 1); o.convert = 2; var x = new Row { convert = 3 }; } }",
                "...",
            ),
            (
                "class A { void F() { convert.Run(); } convert G(convert x) { return x; } }",
                "...",
            ),
            ("record R(int convert);", "."),
            ("enum E { convert }", "."),
            // 括弧の無い名前も、メソッドを指す。
            (
                "class A { void F() { xs.Select(convert); Func<int, int> f = o.convert; var n = nameof(convert); x?.convert(1); } }",
                "KKKK",
            ),
            (
                "class A { void F() { var convert = Rates.convert; convert(1); } }",
                ".KK",
            ),
            // 代入や計算の相手には、メソッドを書けない。
            (
                "class A { void F() { r.convert++; G(-r.convert); G(r.convert * 2); G(r.convert + 1); G(r.convert[0]); G(r.convert.Length); G(convert + 1); } }",
                ".......",
            ),
            (
                "class A { void F() { d += r.convert; G(d + r.convert); G(r.convert == d); G(r.convert!); G((r.convert)); } }",
                "KKKKK",
            ),
        ],
    );
}

#[test]
fn kotlin_functions_are_named_only_in_calls_and_references() {
    check(
        LangId::Kotlin,
        &[
            ("class Row(val convert: Int) {\n  val x = convert\n}", ".."),
            (
                "fun f(row: Row, convert: Int = 1) { val x = row.convert + convert\n row.convert = 2\n convert++ }",
                ".....",
            ),
            // 局所の変数は、呼び出しの形を隠さない。
            (
                "fun f() { val convert = row.convert\n convert(1)\n convert { }\n use(convert) }",
                "..uu.",
            ),
            (
                "fun f() { xs.map(::convert).map(row::convert).map { convert -> convert } }",
                "uK..",
            ),
            (
                "fun f() { g(convert = 1, other = convert)\n row convert 1\n convert or 2 }",
                "..K.",
            ),
            (
                "fun f() { row.convert(1)\n demo.convert(2)\n super.convert(3)\n row?.convert }",
                "KKK.",
            ),
            ("fun f() { println(\"$convert ${convert(1)}\") }", ".u"),
            ("import demo.convert\nfun convert(x: Int) = x", "KK"),
            ("enum class E { convert }", "."),
        ],
    );
}

#[test]
fn php_functions_are_named_only_in_calls() {
    check(
        LangId::Php,
        &[
            (
                "<?php class Row { public int $convert = 0; const convert = 1; function __construct(private $convert) {} }",
                "...",
            ),
            (
                "<?php $a = $row->convert + $row?->convert + Row::$convert + Row::convert;",
                "....",
            ),
            (
                "<?php $row->convert(1); Row::convert(2); $row?->convert(3); convert(4); $f = convert(...);",
                "mmmuu",
            ),
            (
                "<?php \\Demo\\convert(1); Shop\\convert(2); namespace\\convert(3); $h = 'convert';",
                "KKKK",
            ),
            ("<?php f(convert: 1);", "."),
        ],
    );
}

#[test]
fn ruby_names_are_variables_only_after_an_assignment() {
    check(
        LangId::Ruby,
        &[
            (
                "convert = 1\n[convert, convert(2), convert()]\nconvert 3\nself.convert\n",
                "..KKKK",
            ),
            ("a = convert\nconvert = 1\nconvert\n", "K.."),
            (
                "def f(convert)\n  convert\nend\ndef g\n  convert\nend\n",
                "..K",
            ),
            (
                "def f(a, convert: 1, **rest)\n  convert\nend\ndef g(convert = 1, *b)\n  convert\nend\n",
                "....",
            ),
            // ブロックは外側の変数を引き継ぎ、中の変数は外に出ない。
            (
                "def f\n  [1].each { convert = 2; convert }\n  convert\nend\n",
                "..K",
            ),
            ("def f\n  convert = 1\n  [1].each { convert }\nend\n", ".."),
            ("xs.each { |convert| convert }\nconvert\n", "..K"),
            ("->(convert) { convert }\nconvert\n", "..K"),
            (
                "convert, b = 1, 2\nconvert\ndef f\n  convert ||= 1\n  convert\nend\n",
                "....",
            ),
            (
                "for convert in xs do end\nconvert\ndef f\n  begin\n  rescue => convert\n    convert\n  end\nend\n",
                "....",
            ),
            (
                "case row\nin {convert:}\n  convert\nend\ndef f\n  case row\n  in [convert, *]\n    convert\n  end\nend\n",
                "....",
            ),
            // シンボルとキー。
            (
                "class A\n  attr_reader :convert\n  attr_accessor :a, :convert\n  before :convert\nend\n",
                "..K",
            ),
            (
                "f(convert: 1)\nf(convert:)\nx = { convert: 1, :convert => 2 }\nrow[:convert]\n",
                ".K...",
            ),
            ("convert = 1\nf(convert:)\n", ".."),
            (
                "method(:convert)\nsend(:convert, 1)\nxs.map(&:convert)\nalias foo convert\n",
                "KKKK",
            ),
            // 直下の `def` は非公開のメソッドで、`self` のほかの受け手には呼べない。
            ("row.convert\nrow&.convert(1)\nrow.convert = 1\n", "mmm"),
        ],
    );
}

#[test]
fn ruby_instance_methods_call_the_methods_of_their_class() {
    check(
        LangId::Ruby,
        &[
            (
                "class A\n  def convert(x) = x\n  def run\n    convert(1)\n    convert\n    self.convert(2)\n    [1].map { convert(3) }\n  end\n  def self.build\n    convert(4)\n  end\n  convert(5)\nend\n",
                "mmmmKKK",
            ),
            (
                "class A\n  private def convert(x) = x\n  def run = convert(1)\nend\n",
                "mm",
            ),
            // 入れ子のクラスは、外側のクラスのメソッドを継がない。
            (
                "class A\n  def convert(x) = x\n  class B\n    def run\n      convert(1)\n    end\n  end\nend\n",
                "mK",
            ),
            (
                "class A\n  def self.convert(x) = x\n  def run\n    convert(1)\n  end\nend\n",
                "mK",
            ),
            (
                "class A\n  attr_reader :convert\nend\nclass B\n  def run\n    convert(1)\n  end\nend\n",
                ".K",
            ),
            (
                "class A\n  if RUBY_VERSION > '3'\n    def convert(x) = x\n  end\n  def run\n    convert(1)\n  end\nend\n",
                "mK",
            ),
        ],
    );
}

#[test]
fn zig_names_are_hidden_by_locals_and_own_functions() {
    check(
        LangId::Zig,
        &[
            ("const Row = struct { convert: u32 };", "."),
            (
                "fn f(convert: u32) u32 { return convert; }\nfn g() u32 { return convert(1); }",
                "..K",
            ),
            (
                "fn f() void { const convert: u32 = 1; use(convert); }\nfn g() void { convert(1); }",
                "..K",
            ),
            (
                "fn f() void { if (opt) |convert| { use(convert); } convert(1); }",
                "..K",
            ),
            (
                "fn f() void { for (xs) |convert| { use(convert); } while (it.next()) |convert| { use(convert); } }",
                "....",
            ),
            (
                "fn f() void { const r = Row{ .convert = 1 }; use(r.convert); rates.convert(1); }",
                ".KK",
            ),
            // 変えた関数の別名。
            (
                "fn f() void { const convert = rates.convert; convert(1); }",
                "KKK",
            ),
            (
                "const convert = @import(\"rates.zig\").convert;\nfn f() void { convert(1); }",
                "KKK",
            ),
            (
                "fn convert(x: u32) u32 { return x; }\nfn f() void { convert(1); use(convert); }",
                "...",
            ),
        ],
    );
}

#[test]
fn js_names_are_dropped_only_where_no_function_can_be() {
    let common = [
        // 変えた関数を渡される引数かもしれない。
        (
            "function f(convert) { return convert(1) + convert; }\nconvert(2);",
            "KK.K",
        ),
        (
            "const f = convert => convert;\nconst g = (a, convert = 1) => convert;",
            "KKKK",
        ),
        (
            "function f({ convert }) { return convert; }\nfunction g({ convert: c }) { return c; }",
            "KKK",
        ),
        (
            "for (const convert of xs) { use(convert); }\ntry {} catch (convert) { use(convert); }",
            "KKKK",
        ),
        // リテラルと、自前の関数。
        ("{ const convert = 1; use(convert); }\nconvert(1);", "..K"),
        (
            "function f() { var convert = 1; if (a) { use(convert); } }\nconvert(1);",
            "..K",
        ),
        ("const convert = (x) => x;\nconvert(1);", ".."),
        (
            "if (a) { function convert(x) {} convert(1); }\nconvert(2);",
            "..K",
        ),
        ("function convert(x) {}\nconvert(1);", "mm"),
        ("const convert = a * 2;\nuse(convert);", ".."),
        ("const convert = a || 2;\nuse(convert);", "KK"),
        ("convert(1);\nconst convert = (x) => x;", "K."),
        // 後から代入する変数。関数を入れた `let` は、別の判定で決める。
        (
            "let convert = 1;\nconvert += a;\nconvert = convert * 3;\nconvert = 2;\nuse(convert);",
            "......",
        ),
        ("let convert = null;\nconvert = pick();\nconvert(1);", ".KK"),
        (
            "let convert = 1;\nfunction f() { convert ||= pick(); }\nuse(convert);",
            ".KK",
        ),
        (
            "let convert = 1;\n[convert] = [other];\nuse(convert);",
            ".KK",
        ),
        (
            "let convert = 1;\nfor (convert of xs) {}\nuse(convert);",
            ".KK",
        ),
        ("let convert = 1;\neval(text);\nuse(convert);", ".K"),
        (
            "var convert = 1;\nvar convert = pick();\nuse(convert);",
            ".KK",
        ),
        ("let convert = () => 1;\nconvert(1);", "KK"),
        (
            "function convert(x) {}\nconvert = other;\nconvert(1);",
            "KKK",
        ),
        // 変えた関数の別名。
        ("const convert = pick();\nconvert(1);", "KK"),
        ("const { convert } = require('./rates');\nconvert(1);", "KK"),
        (
            "const convert = require('./rates').convert;\nconvert(1);",
            "KKK",
        ),
        (
            "const convert = (x) => rates.convert(x);\nconvert(1);",
            "KKK",
        ),
        // 外側の変数を、変えた関数かもしれない内側の宣言が隠す。
        (
            "function f() { const convert = 1; { const { convert } = rates; convert(1); } use(convert); }",
            ".KK.",
        ),
        (
            "function f() { const convert = 1; { const convert = rates.convert; convert(1); } use(convert); }",
            ".KKK.",
        ),
        // 計算の相手と、リテラルの代入の相手。
        (
            "use(row.convert * 2, -row.convert, xs[row.convert], `${convert}`, convert < 3);\nrow.convert++;\nrow.convert += 1;\nrow.convert = 2;",
            "........",
        ),
        (
            "use(!convert, typeof convert, convert === other, convert || 1);\nrow.convert = other;\nrow.convert ||= other;",
            "KKKKKK",
        ),
        // キーは、リテラルを書いたときだけ。
        (
            "const o = { convert: 1 };\nconst p = { convert };\nconst q = { convert: () => 1 };\nexport { convert };",
            ".KKK",
        ),
        (
            "const copy = { convert: 1, other: pick() };\nuse(copy.convert);",
            "..",
        ),
        ("const api = { convert };\napi.convert(1);", "KK"),
        (
            "const row = { convert: 1 };\nrow.convert = pick();\nuse(row.convert);",
            ".KK",
        ),
        (
            "const row = { convert: 1 };\nrow[key] = pick();\nuse(row.convert);",
            ".K",
        ),
        (
            "let row = { convert: 1 };\nrow = pick();\nuse(row.convert);",
            ".K",
        ),
        (
            "const row = { convert: 1 };\nfill(row);\nrow.convert(1);",
            ".K",
        ),
        (
            "const row = { convert: null };\nfill(row);\nuse(row.convert);",
            ".K",
        ),
        (
            "const copy = { convert: 1, ...rates };\nuse(copy.convert);",
            ".K",
        ),
        (
            "function f(row) { row.convert(1); this.convert(2); make().convert(3); }",
            "KKK",
        ),
    ];
    for lang in [LangId::Javascript, LangId::Typescript, LangId::Tsx] {
        check(lang, &common);
    }
    for lang in [LangId::Typescript, LangId::Tsx] {
        check(
            lang,
            &[
                // 関数の入らない型。
                (
                    "function f(convert: number, b: string) { use(convert); }",
                    "..",
                ),
                ("const f = (convert: 'a' | 1 | null) => convert;", ".."),
                ("const f = (convert?: readonly string[]) => convert;", ".."),
                ("let convert: number = pick();\nuse(convert);", ".."),
                (
                    "let convert = 1;\n(convert as any) = other;\nuse(convert);",
                    ".KK",
                ),
                (
                    "const convert = 1;\nenum convert { A }\nuse(convert);",
                    ".KK",
                ),
                // 関数の入りうる型と、クラスのメンバーも作る引数。
                (
                    "const f = (convert: Row) => convert;\nconst g = (convert: () => void) => convert;\nconst h = (convert: any) => convert;",
                    "KKKKKK",
                ),
                (
                    "class K { constructor(private convert: number) { use(convert); } }",
                    "KK",
                ),
                // メンバーの型が、同じファイルで分かる。宣言そのものは、別の判定で決める。
                (
                    "interface Row { convert: number }\nfunction f(row: Row) { use(row.convert); }",
                    "K.",
                ),
                (
                    "type Row = { convert: number | null };\nconst row: Row = pick();\nuse(row.convert);",
                    "K.",
                ),
                (
                    "interface Row { convert(x: number): void }\nfunction f(row: Row) { row.convert(1); }",
                    "KK",
                ),
                (
                    "import { Row } from './row';\nfunction f(row: Row) { use(row.convert); }",
                    "K",
                ),
                (
                    "interface Row { convert: number }\nfunction f(row: Row) { { const row = pick(); row.convert(1); } }",
                    "KK",
                ),
            ],
        );
    }
}

#[test]
fn rust_weak_keywords_are_not_names_in_macros_and_attributes() {
    let call = |arguments: &str| format!("fn f() {{ {arguments} }}");
    let attribute = |arguments: &str| format!("struct S {{\n    #[{arguments}]\n    a: u8,\n}}");
    let rule = |rule: &str| format!("macro_rules! m {{\n    {rule};\n}}");
    for (name, source, expected) in [
        // 関数の名前。
        (
            "union",
            call("assert_eq!(sets::union(1), xs.map(union));"),
            "KK",
        ),
        ("default", call("vec![T::default(), default()];"), "KK"),
        ("gen", call("m!(gen, gen(1), x = gen);"), "KKK"),
        ("union", call("assert!(left.union(right));"), "m"),
        ("default", rule("($x:expr) => { $crate::default($x) }"), "K"),
        (
            "default",
            attribute("builder(default = T::default())"),
            ".K",
        ),
        ("union", attribute("case(sets::union(1), x = union)"), "KK"),
        // キーワードと、`match` や `select!` の腕。
        ("union", call("m! { union Raw { a: u8 } }"), "."),
        (
            "union",
            rule("($name:ident) => { union $name { a: u8 } }"),
            ".",
        ),
        (
            "default",
            call("m! { default impl T for U {} default unsafe fn f() {} }"),
            "..",
        ),
        (
            "gen",
            call("m! { gen { yield 1 } gen move { yield 1 } }"),
            "..",
        ),
        (
            "default",
            call("select! { default => 1, default(x) => 2 }"),
            "..",
        ),
        // `macro_rules!` の規則の左辺。
        ("default", rule("(default) => { 1 }"), "."),
        ("union", rule("($(union $x:expr),*) => { 1 }"), "."),
        // 属性の項目の名前。
        ("default", attribute("serde(default, rename = \"x\")"), "."),
        (
            "default",
            attribute("cfg_attr(x, serde(rename = \"x\", default))"),
            ".",
        ),
        ("default", attribute("clap(default = 1)"), "."),
    ] {
        assert_eq!(sites(LangId::Rust, name, &source), expected, "{source}");
    }
    // ほかの名前は、ここでは決めない。
    let source = "fn f() { m! { convert => 1 } }";
    assert_eq!(sites(LangId::Rust, "convert", source), "K");
}

/// 修飾の無い `convert` ごとに、`place` の関数を指しうるか。
fn reaches(lang: LangId, source: &str, place: &str) -> Vec<bool> {
    let (found, sites) = read_source(lang, "convert", source);
    let changed = ChangedFunction {
        name: "convert",
        is_free: true,
        place: Some(place),
    };
    sites
        .into_iter()
        .filter(|at| found.unqualified.contains_key(at))
        .map(|at| !found.excludes(changed, at))
        .collect()
}

#[test]
fn unqualified_calls_reach_imported_functions() {
    for (source, place, expected) in [
        ("package demo.shop\nfun f() = convert(1)", "demo.shop", true),
        ("package demo.web\nfun f() = convert(1)", "demo.shop", false),
        ("fun f() = convert(1)", "demo.shop", false),
        (
            "package demo.web\nimport demo.shop.convert\nfun f() = convert(1)",
            "demo.shop",
            true,
        ),
        (
            "package demo.web\nimport demo.shop.*\nfun f() = convert(1)",
            "demo.shop",
            true,
        ),
        // 別名と、別のパッケージの同じ名前。
        (
            "package demo.web\nimport demo.shop.convert as conv\nfun f() = convert(1)",
            "demo.shop",
            false,
        ),
        (
            "package demo.web\nimport demo.other.convert\nimport demo.other.*\nfun f() = convert(1)",
            "demo.shop",
            false,
        ),
    ] {
        assert_eq!(
            reaches(LangId::Kotlin, source, place),
            [expected],
            "{source}"
        );
    }
    for (source, place, expected) in [
        (
            "<?php namespace Demo\\Shop; convert(1);",
            "demo\\shop",
            &[true][..],
        ),
        (
            "<?php namespace Demo\\Web; convert(1);",
            "demo\\shop",
            &[false],
        ),
        ("<?php convert(1);", "demo\\shop", &[false]),
        (
            "<?php namespace Demo\\Web; use function Demo\\Shop\\convert; convert(1);",
            "demo\\shop",
            &[true],
        ),
        (
            "<?php namespace Demo\\Web; use function Demo\\Shop\\{other, convert}; convert(1);",
            "demo\\shop",
            &[true],
        ),
        (
            "<?php namespace Demo\\Web; use function Demo\\Shop\\convert as conv; convert(1);",
            "demo\\shop",
            &[false],
        ),
        // 名前空間の無い関数は、同じ名前の自前の関数が無ければ呼ばれる。
        ("<?php namespace Demo\\Web; convert(1);", "", &[true]),
        (
            "<?php namespace Demo\\Web; function convert($x) {} convert(1);",
            "",
            &[false],
        ),
        (
            "<?php namespace Demo\\Web; if (!function_exists('convert')) { function convert($x) {} } convert(1);",
            "",
            &[true],
        ),
        // 自前の関数が効くのは、同じ名前空間の中だけ。
        (
            "<?php namespace A { function convert($x) {} convert(1); } namespace B { convert(2); }",
            "",
            &[false, true],
        ),
    ] {
        assert_eq!(reaches(LangId::Php, source, place), expected, "{source}");
    }
}

/// PHP の関数の名前は大文字と小文字を区別しないので、変えた関数と綴りが違っても届くと見る。
#[test]
fn php_imports_match_in_any_case() {
    let source = "<?php namespace Web; use function Shop\\ConvertAll; convertAll(1);";
    let tree = parser::parse_source(source.as_bytes(), LangId::Php).unwrap();
    let is_wanted = |name: &str| name == "convertAll";
    let found = read(tree.root_node(), source.as_bytes(), LangId::Php, &is_wanted);
    let at = Point::new(0, source.find("convertAll").unwrap());
    assert!(found.unqualified.contains_key(&at));
    for (place, expected) in [("shop", false), ("other", true)] {
        let changed = ChangedFunction {
            name: "convertAll",
            is_free: true,
            place: Some(place),
        };
        assert_eq!(found.excludes(changed, at), expected, "{place}");
    }
}

/// `before` を `after` に変えたときの、`convert` を宣言した所。
fn home(lang: LangId, before: &str, after: &str) -> Option<Home> {
    let trees = [before, after].map(|source| {
        let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
        assert!(!tree.root_node().has_error(), "{lang}: {source}");
        tree
    });
    let symbols = [(&trees[0], before), (&trees[1], after)].map(|(tree, source)| {
        crate::engine::symbols::extract_symbols(tree.root_node(), source.as_bytes(), lang).unwrap()
    });
    let side = |index: usize, source| Side {
        root: trees[index].root_node(),
        source,
        symbols: &symbols[index],
    };
    let new = side(1, after.as_bytes());
    let changed = new.symbols.iter().filter(|symbol| symbol.name == "convert");
    let functions = ChangedFunctions::of(lang, new, changed, || Some(side(0, before.as_bytes())));
    functions.0.get("convert").cloned()
}

#[test]
fn changed_functions_know_where_they_are_declared() {
    let free = |place: Option<&str>| {
        Some(Home {
            is_free: true,
            place: place.map(str::to_owned),
        })
    };
    let member = Some(Home {
        is_free: false,
        place: None,
    });
    for (lang, declaration, expected) in [
        (LangId::C, "int convert(int A) { return 0; }", free(None)),
        (
            LangId::C,
            "#ifdef X\nint convert(int A) { return 0; }\n#endif",
            free(None),
        ),
        (
            LangId::Cpp,
            "namespace shop { template <class T> int convert(T A) { return 0; } }",
            free(None),
        ),
        (
            LangId::Cpp,
            "int Rates::convert(int A) { return 0; }",
            member.clone(),
        ),
        (
            LangId::Cpp,
            "struct Rates { int convert(int A) { return 0; } };",
            member.clone(),
        ),
        (
            LangId::Java,
            "class Rates { int convert(int A) { return 0; } }",
            member.clone(),
        ),
        (
            LangId::CSharp,
            "class Rates { int Run() => 0; int convert(int A) => 0; }",
            member.clone(),
        ),
        (
            LangId::Kotlin,
            "package demo.shop\nfun convert(A: Int) = 0",
            free(Some("demo.shop")),
        ),
        // パッケージの無い関数は、名前だけで取り込める。
        (LangId::Kotlin, "fun convert(A: Int) = 0", free(None)),
        (
            LangId::Kotlin,
            "package demo.shop\nobject Rates {\n  fun convert(A: Int) = 0\n}",
            member.clone(),
        ),
        (
            LangId::Php,
            "<?php namespace Demo\\Shop; function convert($A) {}",
            free(Some("demo\\shop")),
        ),
        (LangId::Php, "<?php function convert($A) {}", free(Some(""))),
        (
            LangId::Php,
            "<?php namespace A { function other() {} } namespace B { function convert($A) {} }",
            free(Some("b")),
        ),
        (
            LangId::Php,
            "<?php class Rates { function convert($A) {} }",
            member.clone(),
        ),
        (LangId::Ruby, "def convert(A) = 0", free(None)),
        (
            LangId::Ruby,
            "class Rates\n  def convert(A) = 0\nend",
            member.clone(),
        ),
        (
            LangId::Typescript,
            "export function convert(A: number) {}",
            free(None),
        ),
        (
            LangId::Typescript,
            "export const convert = (A: number) => 0;",
            free(None),
        ),
        (
            LangId::Typescript,
            "export class Rates { convert(A: number) {} }",
            member.clone(),
        ),
        (LangId::Swift, "func convert(_ A: Int) {}", free(None)),
        (
            LangId::Swift,
            "struct Rates { func convert(_ A: Int) {} }",
            member,
        ),
    ] {
        // Ruby の引数は、大文字で始められない。
        let [before, after] = ["value", "count"].map(|name| declaration.replace('A', name));
        assert_eq!(
            home(lang, &before, &after),
            expected,
            "{lang}: {declaration}"
        );
    }
    // 旧新の片方だけが関数か、置き場所が違えば、外す根拠にしない。
    for (lang, before, after, expected) in [
        (
            LangId::Kotlin,
            "val convert = 1",
            "fun convert(a: Int) = a",
            None,
        ),
        (
            LangId::Typescript,
            "export const convert = 1;",
            "export const convert = (a: number) => a;",
            None,
        ),
        (
            LangId::Swift,
            "enum Kind { case convert }",
            "enum Kind { static func convert(_ a: Int) {} }",
            None,
        ),
        (
            LangId::Kotlin,
            "package demo.shop\nfun convert(a: Int) = a",
            "package demo.web\nfun convert(a: Int) = a",
            free(None),
        ),
    ] {
        assert_eq!(home(lang, before, after), expected, "{before}");
    }
}

/// 規則に書いた種別と欄が、使う言語の文法に実在すること。
#[test]
fn node_kinds_exist_in_the_grammars() {
    type Names = &'static [&'static str];
    let used: &[(&[LangId], &[Names], Names)] = &[
        (
            &[LangId::C, LangId::Cpp],
            &[
                c::SCOPES,
                c::CONDITIONS,
                c::VALUE_TYPES,
                &[
                    "declaration",
                    "enumerator",
                    "field_identifier",
                    "function_declarator",
                    "function_definition",
                    "identifier",
                    "parameter_declaration",
                    "parenthesized_declarator",
                    "pointer_declarator",
                    "storage_class_specifier",
                ],
            ],
            &["declarator", "name", "parameters", "type", "value"],
        ),
        (
            &[LangId::Cpp],
            &[
                c::PARAMETERS,
                &[
                    "catch_clause",
                    "for_range_loop",
                    "lambda_capture_initializer",
                    "lambda_expression",
                    "qualified_identifier",
                    "reference_declarator",
                    "structured_binding_declarator",
                    "template_declaration",
                    "template_function",
                ],
            ],
            &["left", "right"],
        ),
        (
            &[LangId::Java],
            &[&[
                "annotation_type_element_declaration",
                "element_value_pair",
                "formal_parameter",
                "identifier",
                "import_declaration",
                "method_declaration",
                "method_invocation",
                "method_reference",
                "record_declaration",
                "scoped_identifier",
            ]],
            &["key", "name"],
        ),
        (
            &[LangId::CSharp],
            &[
                csharp::FUNCTIONS,
                csharp::STATEMENTS,
                csharp::MEMBERS,
                &[
                    "alias_qualified_name",
                    "argument",
                    "assignment_expression",
                    "binary_expression",
                    "block",
                    "catch_declaration",
                    "element_access_expression",
                    "foreach_statement",
                    "generic_name",
                    "identifier",
                    "implicit_parameter",
                    "integer_literal",
                    "local_declaration_statement",
                    "member_access_expression",
                    "member_binding_expression",
                    "parameter",
                    "postfix_unary_expression",
                    "prefix_unary_expression",
                    "qualified_name",
                    "real_literal",
                    "string_literal",
                    "switch_section",
                    "using_directive",
                    "variable_declarator",
                ],
            ],
            &["expression", "left", "name", "operator", "returns", "type"],
        ),
        (
            &[LangId::Kotlin],
            &[&[
                "call_expression",
                "callable_reference",
                "function_declaration",
                "identifier",
                "import_alias",
                "import_header",
                "import_list",
                "infix_expression",
                "interpolated_identifier",
                "navigation_suffix",
                "package_header",
                "simple_identifier",
                "source_file",
            ]],
            &[],
        ),
        (
            &[LangId::Php],
            &[&[
                "argument",
                "class_constant_access_expression",
                "compound_statement",
                "const_element",
                "function_call_expression",
                "function_definition",
                "member_access_expression",
                "member_call_expression",
                "method_declaration",
                "name",
                "namespace_definition",
                "namespace_name",
                "namespace_use_clause",
                "namespace_use_declaration",
                "namespace_use_group",
                "nullsafe_member_access_expression",
                "nullsafe_member_call_expression",
                "program",
                "qualified_name",
                "scoped_call_expression",
                "variable_name",
            ]],
            &["alias", "function", "name"],
        ),
        (
            &[LangId::Ruby],
            &[
                ruby::VARIABLE_SCOPES,
                ruby::CLOSED_SCOPES,
                ruby::PARAMETER_LISTS,
                ruby::NAMED_PARAMETERS,
                ruby::ASSIGNED_LISTS,
                &[
                    "alias",
                    "argument_list",
                    "as_pattern",
                    "assignment",
                    "body_statement",
                    "call",
                    "element_reference",
                    "for",
                    "hash_key_symbol",
                    "identifier",
                    "in_clause",
                    "keyword_pattern",
                    "match_pattern",
                    "operator_assignment",
                    "pair",
                    "self",
                    "simple_symbol",
                    "test_pattern",
                    "undef",
                ],
            ],
            &[
                "key", "left", "method", "name", "object", "pattern", "receiver", "value",
            ],
        ),
        (
            &[LangId::Zig],
            &[&[
                "assignment_expression",
                "block",
                "container_field",
                "field_expression",
                "function_declaration",
                "identifier",
                "parameters",
                "payload",
                "source_file",
                "variable_declaration",
            ]],
            &["left", "member", "name", "object"],
        ),
        (
            &[LangId::Javascript, LangId::Typescript, LangId::Tsx],
            &[
                js::FUNCTIONS,
                js::BLOCKS,
                js::CREATED,
                &[
                    "assignment_expression",
                    "augmented_assignment_expression",
                    "binary_expression",
                    "catch_clause",
                    "class_declaration",
                    "export_specifier",
                    "identifier",
                    "import_clause",
                    "import_specifier",
                    "member_expression",
                    "namespace_import",
                    "pair",
                    "property_identifier",
                    "shorthand_property_identifier",
                    "subscript_expression",
                    "template_substitution",
                    "unary_expression",
                    "update_expression",
                    "variable_declaration",
                    "variable_declarator",
                ],
            ],
            &[
                "index",
                "key",
                "kind",
                "left",
                "name",
                "object",
                "operator",
                "parameter",
                "parameters",
                "right",
                "value",
            ],
        ),
        (
            &[LangId::Typescript, LangId::Tsx],
            &[&[
                "accessibility_modifier",
                "array_type",
                "interface_declaration",
                "literal_type",
                "parenthesized_type",
                "predefined_type",
                "property_signature",
                "readonly_type",
                "tuple_type",
                "type_alias_declaration",
                "type_annotation",
                "type_identifier",
                "union_type",
            ]],
            &["body", "pattern", "type"],
        ),
    ];
    for langs in [
        &[LangId::C, LangId::Cpp][..],
        &[LangId::Kotlin],
        &[LangId::Swift],
        &[LangId::Php],
        &[LangId::Ruby],
        &[LangId::Javascript, LangId::Typescript, LangId::Tsx],
    ] {
        let exists = |lang: &LangId, kind| lang.ts_language().id_for_node_kind(kind, true) != 0;
        let kinds = file_level_kinds(langs[0]);
        assert!(!kinds.is_empty());
        for kind in kinds {
            let exists = langs.iter().any(|lang| exists(lang, kind));
            assert!(exists, "{langs:?}: 実在しないノード名 \"{kind}\"");
        }
    }
    for (langs, kinds, fields) in used {
        for lang in *langs {
            let language = lang.ts_language();
            for kind in kinds.iter().copied().flatten() {
                let id = language.id_for_node_kind(kind, true);
                assert_ne!(id, 0, "{lang}: 実在しないノード名 \"{kind}\"");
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
