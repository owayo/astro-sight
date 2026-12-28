use std::collections::BTreeSet;
use std::path::Path;

use lru::LruCache;

use super::*;
use crate::engine::impact::ts_barrels::TsBarrelIndex;

fn read(lang: LangId, source: &str) -> Vec<Class> {
    let tree = parser::parse_source(source.as_bytes(), lang).unwrap();
    assert!(!tree.root_node().has_error(), "{source}");
    class_reader(lang).unwrap()(tree.root_node(), source.as_bytes())
}

/// `before` を `after` に変えたとき、引数の合わなくなった生成の呼び出しのある、`caller` の行。
fn broken_rows(lang: LangId, before: &str, after: &str, caller: &str) -> BTreeSet<usize> {
    let changes = changed_classes(lang, "rates", &read(lang, before), &read(lang, after));
    let index = Index::build(Path::new(""), &[], changes, []);
    let tree = parser::parse_source(caller.as_bytes(), lang).unwrap();
    assert!(!tree.root_node().has_error(), "{caller}");
    let file = CallerFile {
        root: tree.root_node(),
        source: caller.as_bytes(),
        lang,
        path: "caller",
    };
    let barrels = TsBarrelIndex::default();
    let mut facts = LruCache::unbounded();
    let mut modules = Modules {
        dir: "",
        barrels: &barrels,
        facts: &mut facts,
    };
    let sites = index.sites(&file, &mut modules);
    sites.into_iter().map(|site| site.row).collect()
}

/// 引数の並びを変えたときに、壊れる呼び出しと、壊れない呼び出し。
struct Case {
    params: [&'static str; 2],
    broken: &'static [&'static str],
    kept: &'static [&'static str],
}

/// `class` の `{params}` を変え、呼び出しを 1 つずつ確かめる。
fn check(lang: LangId, class: &str, caller: &str, cases: &[Case]) {
    for case in cases {
        let [before, after] = case.params.map(|params| class.replace("{params}", params));
        let calls = case.broken.iter().map(|call| (call, true));
        for (call, is_broken) in calls.chain(case.kept.iter().map(|call| (call, false))) {
            let caller = caller.replace("{call}", call);
            assert_eq!(
                !broken_rows(lang, &before, &after, &caller).is_empty(),
                is_broken,
                "{lang}: {:?} {call}",
                case.params
            );
        }
    }
}

#[test]
fn ruby_arguments_fill_required_parameters_first() {
    let class = "class Rates\n  def initialize({params})\n  end\nend\n";
    check(
        LangId::Ruby,
        class,
        "{call}\n",
        &[
            Case {
                params: ["a, b = 1, c", "a, c"],
                broken: &["Rates.new(1, 2, 3)", "Rates.new(*values)"],
                kept: &["Rates.new(1, 2)", "Rates.new(1)", "Rates.new(1, 2, 3, 4)"],
            },
            Case {
                params: ["a, *rest, last", "a, last"],
                broken: &["Rates.new(1, 2, 3)"],
                kept: &["Rates.new(1, 2)"],
            },
            Case {
                params: ["(a, b), c = 1", "c = 1, (a, b)"],
                broken: &["Rates.new([1, 2], 3)"],
                kept: &["Rates.new([1, 2])"],
            },
            Case {
                params: ["amount:, percent: 1", "amount:"],
                broken: &["Rates.new(amount: 1, percent: 2)", "Rates.new(**options)"],
                kept: &["Rates.new(amount: 1)", "Rates.new(percent: 1)"],
            },
            Case {
                params: ["amount:", "amount:, percent:"],
                broken: &[
                    "Rates.new(amount: 1)",
                    "Rates.new(:amount => 1)",
                    "Rates.new(amount:)",
                ],
                kept: &["Rates.new(amount: 1, percent: 2)", "Rates.new(1)"],
            },
            // 名前で受ける引数が無ければ、名前付きの引数は 1 つのハッシュになる。
            Case {
                params: ["options", "options, scale"],
                broken: &["Rates.new(a: 1, b: 2)", "Rates.new(1) { |x| x }"],
                kept: &["Rates.new(1, a: 1)", "Rates.new(1, 2, &block)"],
            },
            Case {
                params: ["options", "options, scale: 1"],
                broken: &["Rates.new(a: 1)", "Rates.new(**options)"],
                kept: &["Rates.new(1)", "Rates.new({ a: 1 })"],
            },
            Case {
                params: ["options", "options, scale = 1"],
                broken: &[],
                kept: &["Rates.new(a: 1)", "Rates.new(1)", "Rates.new(*values)"],
            },
            Case {
                params: ["*values", "..."],
                broken: &[],
                kept: &["Rates.new(1)", "Rates.new(*values)"],
            },
            Case {
                params: ["*values", "a = 1, b = 2"],
                broken: &["Rates.new(1, 2, 3)", "Rates.new(*values)"],
                kept: &["Rates.new(1, 2)"],
            },
            Case {
                params: ["**options", "a: 1, b: 2"],
                broken: &["Rates.new(c: 1)", "Rates.new(**options)"],
                kept: &["Rates.new(b: 1)", "Rates.new"],
            },
        ],
    );
    // 自分で定義した `new` に渡す引数は、`initialize` の引数とは限らない。
    let own =
        "class Rates\n  def self.new(*values) = super()\n  def initialize({params})\n  end\nend\n";
    let [before, after] = ["a", "a, b"].map(|params| own.replace("{params}", params));
    assert!(broken_rows(LangId::Ruby, &before, &after, "Rates.new(1)\n").is_empty());
}

#[test]
fn swift_arguments_keep_their_labels_and_order() {
    check(
        LangId::Swift,
        "struct Rates {\n    init({params}) {\n    }\n}\n",
        "let rates = {call}\n",
        &[
            Case {
                params: ["amount: Int", "value: Int"],
                broken: &["Rates(amount: 1)", "Rates.init(amount:)"],
                kept: &["Rates(value: 1)", "Rates(1)"],
            },
            Case {
                params: ["_ amount: Int", "amount: Int"],
                broken: &["Rates(1)"],
                kept: &["Rates(amount: 1)"],
            },
            Case {
                params: ["amount value: Int", "amount other: Int"],
                broken: &[],
                kept: &["Rates(amount: 1)", "Rates.init"],
            },
            Case {
                params: ["a: Int = 1, b: Int", "b: Int, a: Int = 1"],
                broken: &["Rates(a: 1, b: 2)"],
                kept: &["Rates(b: 2)"],
            },
            Case {
                params: ["_ values: Int...", "_ values: Int..., tax: Int = 1"],
                broken: &[],
                kept: &["Rates()", "Rates(1)", "Rates(1, 2, 3)"],
            },
            Case {
                params: ["_ values: Int...", "_ value: Int"],
                broken: &["Rates()", "Rates(1, 2)"],
                kept: &["Rates(1)"],
            },
            Case {
                params: [
                    "a: Int, done: () -> Void",
                    "a: Int, done: () -> Void, tax: Int = 1",
                ],
                broken: &[],
                kept: &["Rates(a: 1) { }", "Rates(a: 1, done: { })"],
            },
            Case {
                params: ["a: Int, done: () -> Void", "a: Int"],
                broken: &["Rates(a: 1) { }", "Rates(a: 1, done: { })"],
                kept: &["Rates(a: 1)"],
            },
            Case {
                params: ["amount: Int", "amount: inout Int"],
                broken: &["Rates(amount: 1)", "Rates<Int>(amount: 1)"],
                kept: &[],
            },
        ],
    );
    // 書いた `init` を消しても、プロパティから同じ引数の `init` が作られる。
    let stored =
        "struct Rates {\n    let amount: Int\n    var tax: Int = 1\n    static let zero = 0\n";
    let written = format!("{stored}    init(amount: Int, tax: Int = 1) {{\n    }}\n}}\n");
    let rows = |after: &str| {
        broken_rows(
            LangId::Swift,
            &written,
            after,
            "let a = Rates(amount: 1)\nlet b = Rates(amount: 1, tax: 2)\n",
        )
    };
    assert!(rows(&format!("{stored}}}\n")).is_empty());
    assert_eq!(rows(&format!("{stored}    let scale: Int\n}}\n")).len(), 2);
    assert_eq!(
        rows(&format!("{stored}    private var scale: Int\n}}\n")).len(),
        2
    );
}

#[test]
fn kotlin_arguments_include_trailing_lambdas_and_varargs() {
    check(
        LangId::Kotlin,
        "package demo\n\nclass Rates {\n    constructor({params}) {\n    }\n}\n",
        "package demo\n\nval rates = {call}\n",
        &[
            Case {
                params: [
                    "amount: Int, done: () -> Unit",
                    "amount: Int, done: () -> Unit, tax: Int = 1",
                ],
                broken: &[],
                kept: &["Rates(1) { }", "Rates(1, { })", "Rates(1, done = { })"],
            },
            Case {
                params: ["amount: Int, done: () -> Unit", "amount: Int"],
                broken: &["Rates(1) { }", "::Rates"],
                kept: &["Rates(1)"],
            },
            Case {
                params: ["vararg amounts: Int", "vararg amounts: Int, tax: Int = 1"],
                broken: &[],
                kept: &["Rates()", "Rates(1, 2)", "Rates(*values)"],
            },
            Case {
                params: ["vararg amounts: Int, tax: Int = 1", "vararg amounts: Int"],
                broken: &["Rates(1, tax = 2)"],
                kept: &["Rates(1, 2)"],
            },
            Case {
                params: ["amount: Int, tax: Int", "tax: Int, amount: Int"],
                broken: &["Rates(1, 2)"],
                kept: &["Rates(amount = 1, tax = 2)"],
            },
        ],
    );
    // 副から主への移動だけなら呼び出しは変わらない。どちらに書いても型の変更は検出する。
    let rows = |before: &str, after: &str| {
        broken_rows(LangId::Kotlin, before, after, "val rates = Rates(1)\n")
    };
    let secondary = "class Rates {\n    constructor(amount: Int) {\n    }\n}\n";
    assert!(rows(secondary, "class Rates(amount: Int)\n").is_empty());
    assert_eq!(rows(secondary, "class Rates(amount: String)\n").len(), 1);
    let primary = "class Rates(amount: Int)\n";
    assert_eq!(
        rows(primary, "class Rates(amount: String)\n"),
        BTreeSet::from([0])
    );
    assert!(rows(primary, "class Rates(\n    amount: Int,\n)\n").is_empty());
    let private = "class Rates {\n    private constructor(amount: Int) {\n    }\n}\n";
    assert_eq!(rows(secondary, private).len(), 1);
    assert!(rows(private, "class Rates {\n}\n").is_empty());
}

#[test]
fn php_arguments_pass_by_name_and_drop_extra_values() {
    check(
        LangId::Php,
        "<?php\nclass Rates\n{\n    public function __construct({params}) {}\n}\n",
        "<?php\n{call};\n",
        &[
            Case {
                params: ["$amount", "$value"],
                broken: &["new Rates(amount: 1)", "new Rates(...$values)"],
                kept: &["new Rates(1)", "new Rates"],
            },
            Case {
                params: ["$amount, $percent = 1", "$amount"],
                broken: &["new Rates(1, 2)", "new Rates(1, percent: 2)"],
                // もともと捨てていた引数は、減らしても変わらない。
                kept: &["new Rates(1)"],
            },
            Case {
                params: ["$amount", "$percent, $amount"],
                broken: &["new Rates(1)", "new Rates(amount: 1)"],
                kept: &["new Rates(1, 2)", "new Rates(amount: 1, percent: 2)"],
            },
            Case {
                params: ["$amount", "$amount, $percent = 1"],
                broken: &[],
                kept: &["new Rates(1)", "new Rates(1, 2)", "new Rates(...$values)"],
            },
            Case {
                params: ["$amount", "$amount, ...$rest"],
                broken: &[],
                kept: &["new Rates(1)", "new Rates(1, 2, 3)", "new Rates(1, tax: 2)"],
            },
            Case {
                params: ["int $amount", "string $amount"],
                broken: &["new Rates(1)", "Rates::__construct(1)"],
                kept: &[],
            },
            // 前の型をどれも受ける型と、型を外す変更。
            Case {
                params: ["int $amount, $tax", "?int $amount, mixed $tax"],
                broken: &[],
                kept: &["new Rates(1, 2)"],
            },
            Case {
                params: ["int|string $amount", "string | int | null $amount"],
                broken: &[],
                kept: &["new Rates(1)"],
            },
            Case {
                params: ["int $amount", "float $amount"],
                broken: &[],
                kept: &["new Rates(1)"],
            },
            Case {
                params: ["?int $amount", "int $amount"],
                broken: &["new Rates(1)"],
                kept: &[],
            },
            Case {
                params: ["private int $amount", "$amount"],
                broken: &[],
                kept: &["new Rates(1)"],
            },
            Case {
                params: ["$amount", "&$amount"],
                broken: &["new Rates(1)"],
                kept: &[],
            },
        ],
    );
    // コンストラクターの名前も、大文字と小文字を区別しない。
    let class = |params: &str, modifier: &str| {
        format!("<?php\nclass Rates {{ {modifier} function __CONSTRUCT({params}) {{}} }}\n")
    };
    let rows = |after: &str| {
        let before = class("$amount", "public");
        broken_rows(LangId::Php, &before, after, "<?php\nnew Rates(1);\n")
    };
    assert_eq!(rows(&class("$amount, $percent", "public")).len(), 1);
    assert_eq!(rows(&class("$amount", "private")).len(), 1);
    // トレイトの `__construct` の引数は分からない。
    assert_eq!(rows("<?php\nclass Rates { use Priced; }\n").len(), 1);
    // `parent::__construct` は、変更したクラスにたどり着くものだけを見る。
    let caller = r"<?php
class Far extends Middle { function __construct() { parent::__construct(1); } }
class Middle extends Rates { }
class Own extends Rates { function __construct() {} }
class Sub extends Own { function __construct() { parent::__construct(1); } }
class Error extends Exception { function __construct() { parent::__construct(1); } }
";
    let changed = class("$amount, $percent", "public");
    let rows = broken_rows(LangId::Php, &class("$amount", "public"), &changed, caller);
    assert_eq!(rows, BTreeSet::from([1]));
}

#[test]
fn javascript_arguments_may_be_missing_or_extra() {
    check(
        LangId::Javascript,
        "export class Rates { constructor({params}) {} }\n",
        "import { Rates } from './rates';\n{call};\n",
        &[
            Case {
                params: ["a, b", "a, b, c"],
                // 省いた `b` は前と同じで、新しい `c` が足りない。
                broken: &["new Rates(1)", "new Rates(1, 2)", "new Rates(...x)"],
                kept: &["new Rates(1, 2, 3)", "new Rates(1, 2, 3, 4)"],
            },
            Case {
                params: ["a, b", "a, value"],
                broken: &[],
                kept: &[
                    "new Rates()",
                    "new Rates(1)",
                    "new Rates(1, 2)",
                    "new Rates(...x)",
                ],
            },
            Case {
                params: ["a, b", "a"],
                broken: &["new Rates(1, 2)"],
                kept: &["new Rates(1)", "new Rates"],
            },
            Case {
                params: ["a, b", "b, a"],
                broken: &["new Rates(1)", "new Rates(1, 2)"],
                kept: &["new Rates()"],
            },
            Case {
                params: ["{ a }, [b]", "{ a, c }, [b], ...rest"],
                broken: &[],
                kept: &["new Rates({}, [])", "new Rates({}, [], 1)"],
            },
            Case {
                params: ["{ a } = {}", "b, { a } = {}"],
                broken: &["new Rates({})", "new Rates()", "new Rates(1, {}, 2)"],
                // 前は捨てられていた引数まで渡していれば、変えた後の並びに合わせた呼び出し。
                kept: &["new Rates(1, {})"],
            },
        ],
    );
}

#[test]
fn typescript_overloads_hide_the_implementation() {
    let class = |overload: &str, implementation: &str| {
        format!(
            "export class Rates {{\n  constructor(amount: string);\n  constructor({overload});\n  constructor({implementation}) {{}}\n}}\n"
        )
    };
    let rows = |before: &str, after: &str, call: &str| {
        let caller = format!("import {{ Rates }} from './rates';\n{call};\n");
        !broken_rows(LangId::Typescript, before, after, &caller).is_empty()
    };
    let before = class("amount: number, tax: number", "amount: any, tax?: any");
    let after = class(
        "amount: number, tax: number",
        "amount: any, tax?: any, scale = 1",
    );
    assert!(!rows(&before, &after, "new Rates(1, 2)"));
    let after = class("amount: number, tax: string", "amount: any, tax?: any");
    assert!(rows(&before, &after, "new Rates(1, 2)"));
    assert!(!rows(&before, &after, "new Rates('1')"));
    check(
        LangId::Typescript,
        "export default class Rates<T> { constructor({params}) {} }\n",
        "import Fees from './rates';\n{call};\n",
        &[
            Case {
                params: ["a: number, b?: number", "a: number, b: number"],
                broken: &["new Fees(1)", "new Fees<string>(1)"],
                kept: &["new Fees(1, 2)", "new Fees()", "new Fees(1, 2, 3)"],
            },
            Case {
                params: ["a: T, ...b: number[]", "a:T, ...b : number[]"],
                broken: &[],
                kept: &["new Fees(1, 2)"],
            },
            Case {
                params: ["private a: number", "public readonly a: number"],
                broken: &[],
                kept: &["new Fees(1)"],
            },
        ],
    );
    let access = |modifier: &str| {
        format!("export class Rates {{ {modifier} constructor(a: number) {{}} }}\n")
    };
    assert!(rows(&access(""), &access("protected"), "new Rates(1)"));
    assert!(!rows(
        &access(""),
        &access("protected"),
        "class Sub extends Rates { constructor() { super(1); } }"
    ));
    assert!(!rows(
        &access("private"),
        &access("private").replace("a: number", "b: string"),
        "new Rates(1)"
    ));
}

#[test]
fn csharp_record_deconstruction_is_independent_of_constructor_overloads() {
    let before = "namespace Shop; public record struct Rate(int A, int B);";
    let caller = r#"using Shop;
class Report {
    void Read(Rate input) {
        Rate point = new(1, 2);
        var (a, b) = point;
        (int x, int y) = input;
        (x, y) = new Shop.Rate(1, 2);
        var (u, v, _) = point;
        var copy = point;
        copy.Deconstruct(out x, out y);
    }
    void Other() {
        var point = new Other.Rate(1, 2);
        var (a, b) = point;
    }
}"#;
    let rows = |body: &str| {
        let after = format!(
            "namespace Shop; public record struct Rate(int A, int B, int C = 0) {{ {body} }}"
        );
        broken_rows(LangId::CSharp, before, &after, caller)
    };
    let expected = BTreeSet::from([4, 5, 6, 9]);
    assert_eq!(rows(""), expected);
    assert_eq!(
        rows("public Rate(int A, int B) : this(A, B, 0) {}"),
        expected
    );
    assert_eq!(rows("public void Deconstruct(int a, int b) {}"), expected);
    assert!(rows("public void Deconstruct(out int a, out int b) => (a, b) = (A, B);").is_empty());
    assert_eq!(
        broken_rows(
            LangId::CSharp,
            before,
            "namespace Shop; public record struct Rate(int A, int B, params int[] Rest);",
            "var price = new Shop.Rate(1, 2);\nvar (_, tax) = price;",
        ),
        BTreeSet::from([1])
    );
    assert_eq!(
        broken_rows(
            LangId::CSharp,
            before,
            "namespace Shop; public record struct Rate(int A, int B, int C);",
            "using Price = Shop.Rate;\nvar price = new Price(1, 2, 3);\nvar (_, tax) = price;",
        ),
        BTreeSet::from([2])
    );
}

#[test]
fn csharp_record_deconstruction_resolves_members_and_expressions() {
    let before = "public record Rect(int W, int H);";
    let after = "public record Rect(int W, int H, int Page);";
    let caller = r#"class Canvas {
    Rect first;
    void Draw(Rect[] boxes, Other box) {
        var (a, b) = first;
        var (c, d) = this.box;
        var (e, f) = Box;
        var (g, h) = Build();
        var (i, j) = boxes[0];
        var (k, l) = first with { W = 9 };
        var (m, n) = box;
        var (o, p, _) = this.box;
    }
    void Local(Other value) { var box = value; var (x, y) = box; }
    void Field() { var (x, y) = box; }
    Rect left, box;
    Rect Box { get; set; }
    Rect Build() => box;
    class Nested {
        Other box;
        void Read() { var (x, y) = box; }
    }
    void Again() { var (x, y) = this.Build(); }
}
class Another {
    Other Box { get; set; }
    void Read() { var (x, y) = Box; }
}"#;
    assert_eq!(
        broken_rows(LangId::CSharp, before, after, caller),
        BTreeSet::from([3, 4, 5, 6, 7, 8, 13, 21])
    );
}

#[test]
fn csharp_record_positional_patterns_track_the_matched_type() {
    check(
        LangId::CSharp,
        "namespace Shapes; public record Rect({params});",
        r#"using Shapes;
using Box = Shapes.Rect;
class Canvas {
    void Draw(Rect box, Rect[] boxes, Other.Rect other, Other.Rect[] others, object item) {
        {call}
    }
}"#,
        &[Case {
            params: ["int W, int H", "int W, int H, int Page"],
            broken: &[
                "if (item is Box(var w, var h)) {}",
                "if (item is Shapes.Rect(_, _)) {}",
                "if (item is Rect(> 0, _) { H: > 0 }) {}",
                "if (item is not Rect(_, _)) {}",
                "if (item is Rect(var w, var h) && w > h) {}",
                "if (box is (var w, var h)) {}",
                "if (box is var (w, h)) {}",
                "var area = item switch { Rect(var w, var h) => w * h, _ => 0 };",
                "var area = box switch { (var w, var h) => w * h, _ => 0 };",
                "var ok = item switch { Rect(_, _) => true, _ => false };",
                "switch (item) { case Rect(var w, var h): break; }",
                "switch (box) { case (var w, var h): break; }",
                "foreach ((int w, int h) in boxes) {}",
                "var local = new Rect[1]; foreach (var (w, h) in local) {}",
                "box?.Deconstruct(out _, out _);",
            ],
            kept: &[
                "if (item is Other.Rect(var w, var h)) {}",
                "if (item is Rect { W: 2, H: 3 }) {}",
                "if (other is (var w, var h)) {}",
                "var area = item switch { Rect(var w, var h, _) => w * h, _ => 0 };",
                "var ok = item switch { Rect(_, _, _) => true, _ => false };",
                "foreach (var (w, h) in others) {}",
                "foreach (var value in boxes) {}",
                "other?.Deconstruct(out _, out _);",
                "box?.Other(out _, out _);",
                "box?.Deconstruct(1, 2);",
                "Rect(1, 2);",
            ],
        }],
    );
}

#[test]
fn csharp_arguments_check_names_modifiers_and_params() {
    check(
        LangId::CSharp,
        "namespace Demo;\npublic class Rates\n{\n    public Rates({params}) { }\n}\n",
        "namespace Demo;\nclass Report { object rates = {call}; }\n",
        &[
            Case {
                params: ["int amount", "int value"],
                broken: &["new Rates(amount: 1)"],
                kept: &["new Rates(1)", "new Rates(value: 1)", "new Rates { }"],
            },
            Case {
                params: [
                    "params int[] amounts",
                    "int scale = 1, params int[] amounts",
                ],
                broken: &["new Rates(1)", "new Rates(1, 2, 3)"],
                kept: &["new Rates()"],
            },
            Case {
                params: ["int a, params int[] rest", "int a, params int[] others"],
                broken: &["new Rates(1, rest: null)"],
                kept: &["new Rates(1)", "new Rates(1, 2, 3)"],
            },
            Case {
                params: ["int amount", "ref int amount"],
                broken: &["new Rates(1)"],
                kept: &[],
            },
            Case {
                params: ["List<int> amounts", "List< int > amounts"],
                broken: &[],
                kept: &["new Rates(null)"],
            },
        ],
    );
}

/// コンストラクターを書いていないクラスは、言語が用意するもので作る。
#[test]
fn unwritten_constructors_take_what_the_language_provides() {
    let cases = [
        (
            LangId::Python,
            "class Rates:\n    pass\n",
            "class Rates:\n    def __init__(self, amount):\n        pass\n",
            "Rates()\nRates(1)\n",
        ),
        (
            LangId::CSharp,
            "class Rates { }\n",
            "class Rates { public Rates(int amount) { } }\n",
            "class A { object a = new Rates { }; }\nclass B { object b = new Rates(1); }\n",
        ),
        (
            LangId::Kotlin,
            "class Rates\n",
            "class Rates {\n    constructor(amount: Int) {\n    }\n}\n",
            "val a = Rates()\nval b = Rates(1)\n",
        ),
        (
            LangId::Ruby,
            "class Rates\nend\n",
            "class Rates\n  def initialize(amount)\n  end\nend\n",
            "Rates.new\nRates.new(1)\n",
        ),
        // プロパティを足すと、作られる `init` の引数が増える。
        (
            LangId::Swift,
            "struct Rates {\n    let amount: Int\n}\n",
            "struct Rates {\n    let amount: Int\n    let tax: Int\n    var scale: Int?\n}\n",
            "let a = Rates(amount: 1)\nlet b = Rates(amount: 1, tax: 2)\n",
        ),
        // 拡張に書いた `init` は、プロパティから作られる `init` を消さない。
        (
            LangId::Swift,
            "struct Rates {\n    let amount: Int\n}\nextension Rates {\n    init(_ text: String) {\n    }\n}\n",
            "struct Rates {\n    let amount: Int\n}\nextension Rates {\n    init(text: String) {\n    }\n}\n",
            "let a = Rates(\"1\")\nlet b = Rates(amount: 1)\n",
        ),
    ];
    for (lang, before, after, caller) in cases {
        let rows = broken_rows(lang, before, after, caller);
        assert_eq!(rows, BTreeSet::from([0]), "{lang}: {before}");
        assert!(broken_rows(lang, before, before, caller).is_empty());
    }
    // 別のファイルの基底から継承するコンストラクターは、変わったか分からない。
    let inherited = "class Rates(Base):\n    pass\n";
    let written = "class Rates(Base):\n    def __init__(self, amount):\n        pass\n";
    assert!(broken_rows(LangId::Python, inherited, written, "Rates()\n").is_empty());
}

/// 判定に使うノード・フィールド・字句の名前が、それぞれの文法に実在すること。
#[test]
fn constructor_node_names_exist_in_every_grammar() {
    let javascript = "class class_declaration class_heritage method_definition formal_parameters identifier object_pattern array_pattern assignment_pattern rest_pattern new_expression call_expression super arguments spread_element parenthesized_expression member_expression variable_declarator assignment_expression expression_statement export_statement export_clause import_statement pair_pattern function_declaration function_expression generator_function generator_function_declaration arrow_function await_expression string object";
    let javascript_fields = "name body parameters left right constructor arguments function property object value declaration source key alias";
    let typescript = "abstract_class_declaration extends_clause implements_clause method_signature required_parameter optional_parameter accessibility_modifier internal_module module import_require_clause";
    let cases: [(LangId, &str, &str, &str); 9] = [
        (
            LangId::Python,
            "class_definition function_definition decorated_definition decorator expression_statement assignment augmented_assignment call attribute identifier subscript keyword_argument list_splat dictionary_splat generator_expression keyword_separator positional_separator list_splat_pattern dictionary_splat_pattern default_parameter typed_default_parameter lambda for_statement for_in_clause as_pattern named_expression import_statement import_from_statement wildcard_import",
            "name body parameters superclasses function arguments object attribute value left right type alias module_name",
            "",
        ),
        (
            LangId::Javascript,
            javascript,
            javascript_fields,
            "static default =",
        ),
        (
            LangId::Typescript,
            javascript,
            javascript_fields,
            "static default =",
        ),
        (LangId::Tsx, typescript, "pattern type value source", ""),
        (
            LangId::Php,
            "relative_scope namespace_definition namespace_name namespace_use_declaration namespace_use_group name qualified_name relative_name class_declaration trait_declaration interface_declaration enum_declaration anonymous_class anonymous_function base_clause method_declaration use_declaration visibility_modifier variadic_parameter object_creation_expression scoped_call_expression arguments variadic_unpacking",
            "name body parameters default_value alias scope type reference_modifier",
            "function const",
        ),
        (
            LangId::CSharp,
            "file_scoped_namespace_declaration namespace_declaration class_declaration struct_declaration record_declaration interface_declaration constructor_declaration constructor_initializer base_list primary_constructor_base_type modifier parameter_list parameter argument_list object_creation_expression implicit_object_creation_expression nullable_type using_directive variable_declarator property_declaration method_declaration local_function_statement arrow_expression_clause return_statement lambda_expression anonymous_method_expression block identifier implicit_type local_declaration_statement field_declaration global_statement declaration_expression tuple_expression assignment_expression parenthesized_expression cast_expression invocation_expression member_access_expression with_expression element_access_expression array_type array_creation_expression foreach_statement recursive_pattern declaration_pattern positional_pattern_clause parenthesized_variable_designation is_pattern_expression switch_expression_arm switch_section is_expression negated_pattern constant_pattern binary_expression conditional_access_expression member_binding_expression preproc_if type_parameter_list predefined_type",
            "name body parameters type returns type_parameters left right function arguments expression pattern value condition",
            "this struct = out :",
        ),
        (
            LangId::Swift,
            "class_declaration init_declaration parameter modifiers inheritance_specifier property_declaration value_binding_pattern type_annotation function_body computed_property lambda_literal call_expression constructor_expression value_arguments navigation_expression prefix_expression simple_identifier",
            "name body external_name default_value computed_value value constructed_type reference_specifier",
            "struct class actor",
        ),
        (
            LangId::Ruby,
            "class module singleton_class method singleton_method superclass constant scope_resolution identifier optional_parameter keyword_parameter splat_parameter hash_splat_parameter forward_parameter destructured_parameter lambda call super splat_argument hash_splat_argument forward_argument block_argument pair",
            "name body parameters superclass method receiver arguments value key",
            "",
        ),
        (
            LangId::Kotlin,
            "package_header identifier import_list import_alias class_declaration object_declaration companion_object class_body enum_class_body secondary_constructor primary_constructor function_value_parameters parameter class_parameter parameter_modifiers modifiers simple_identifier type_identifier user_type delegation_specifier constructor_invocation constructor_delegation_call call_expression navigation_expression callable_reference annotated_lambda value_arguments spread_expression function_body lambda_literal",
            "",
            "interface = * this",
        ),
    ];
    for (lang, kinds, fields, tokens) in cases {
        let language = lang.ts_language();
        for kind in kinds.split_whitespace() {
            assert_ne!(language.id_for_node_kind(kind, true), 0, "{lang}: {kind}");
        }
        for field in fields.split_whitespace() {
            assert!(
                language.field_id_for_name(field).is_some(),
                "{lang}: {field}"
            );
        }
        for token in tokens.split_whitespace() {
            assert_ne!(
                language.id_for_node_kind(token, false),
                0,
                "{lang}: {token}"
            );
        }
    }
}

/// 同じファイルの継承が循環しても、たどり終える。
#[test]
fn cyclic_inheritance_terminates() {
    let before = "class Rates(Base):\n    def __init__(self, amount):\n        pass\n\n\nclass Base(Rates):\n    pass\n";
    let after = "class Rates(Base):\n    pass\n\n\nclass Base(Rates):\n    pass\n";
    let classes = [before, after].map(|source| read(LangId::Python, source));
    let changes = changed_classes(LangId::Python, "rates.py", &classes[0], &classes[1]);
    assert!(changes[0].current.is_none());
}
