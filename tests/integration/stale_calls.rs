//! 引数の並びを変えた関数の、差分のファイルに残った古い呼び出し。

use super::support::{TestRepo, cargo_bin};

/// 宣言と呼び出しの書き方 1 つ。どのファイルも、`{p}` を引数の並びに、`{a}` を呼び出しの引数に、`{n}` を
/// 呼び出しと関係の無い変更に置き換える。
struct Shape {
    files: &'static [(&'static str, &'static str)],
    /// 変える前・必須の引数を足した後・古い呼び出しも受ける形に変えた後の、引数の並び。
    parameters: [&'static str; 3],
    /// 古い呼び出しと、直した呼び出しの引数。
    arguments: [&'static str; 2],
    /// 古い呼び出しの行。
    stale: &'static [&'static str],
}

const SHAPES: &[Shape] = &[
    Shape {
        files: &[
            (
                "python/rates.py",
                "def convert({p}):\n    return amount\n\n\nclass Rates:\n    def total(self, {p}):\n        return amount\n\n    def show(self):\n        return self.total({a})\n\n\nprint(convert({a}))\n",
            ),
            (
                "python/report.py",
                "from rates import convert as conv\nimport rates\n\n\ndef show():\n    return conv({a}) + rates.convert({a})\n\n\ndef label():\n    return \"{n}\"\n",
            ),
            (
                "python/tax.py",
                "class Tax:\n    def __init__(self, {p}):\n        self.amount = amount\n\n\ndef make():\n    return Tax({a})\n",
            ),
        ],
        parameters: ["amount", "amount, rate", "amount, rate=1"],
        arguments: ["1", "1, 2"],
        stale: &[
            "python/rates.py:10",
            "python/rates.py:13",
            "python/report.py:6",
            "python/tax.py:7",
        ],
    },
    Shape {
        files: &[
            (
                "ts/rates.ts",
                "export function convert({p}): number {\n  return amount;\n}\n\nconst scale = ({p}): number => amount;\n\nexport class Rates {\n  total({p}): number {\n    return amount;\n  }\n\n  show(): number[] {\n    return [1].map(() => this.total({a}) + scale({a}));\n  }\n}\n",
            ),
            (
                "ts/report.ts",
                "import { convert } from './rates';\n\nexport function show(): number {\n  return convert({a});\n}\n\nexport function label(): string {\n  return '{n}';\n}\n",
            ),
        ],
        parameters: [
            "amount: number",
            "amount: number, rate: number",
            "amount: number, rate = 1",
        ],
        arguments: ["1", "1, 2"],
        stale: &["ts/rates.ts:13", "ts/report.ts:4"],
    },
    Shape {
        files: &[(
            "js/tax.js",
            "function tax({p}) {\n  return amount * rate;\n}\n\nmodule.exports = { tax };\ntax({a});\n",
        )],
        // 型を書かない引数は、値が無いときの扱いを書いていれば、渡さなくてもよい。
        parameters: ["amount", "amount, rate", "amount, rate = 1"],
        arguments: ["1", "1, 2"],
        stale: &["js/tax.js:6"],
    },
    Shape {
        files: &[
            (
                "ruby/rates.rb",
                "def convert({p})\n  amount\nend\n\nclass Rates\n  def total({p})\n    amount\n  end\n\n  def show\n    total({a})\n  end\n\n  def self.make({p})\n    amount\n  end\nend\n",
            ),
            (
                "ruby/report.rb",
                "require_relative 'rates'\n\ndef show\n  convert {a}\n  Rates.make({a})\nend\n\ndef label\n  '{n}'\nend\n",
            ),
        ],
        parameters: ["amount", "amount, rate", "amount, rate = 1"],
        arguments: ["1", "1, 2"],
        stale: &["ruby/rates.rb:11", "ruby/report.rb:4", "ruby/report.rb:5"],
    },
    Shape {
        files: &[
            ("go.mod", "module example.com/shop\n\ngo 1.22\n"),
            (
                "rates/rates.go",
                "package rates\n\ntype Rates struct{}\n\nfunc Convert({p}) int {\n\treturn amount\n}\n\nfunc (r *Rates) total({p}) int {\n\treturn amount\n}\n\nfunc (r *Rates) show() int {\n\treturn r.total({a})\n}\n",
            ),
            (
                "rates/same.go",
                "package rates\n\nfunc same() int {\n\treturn Convert({a})\n}\n\nfunc label() string {\n\treturn \"{n}\"\n}\n",
            ),
            (
                "app/report.go",
                "package app\n\nimport \"example.com/shop/rates\"\n\nfunc show() int {\n\treturn rates.Convert({a})\n}\n\nfunc label() string {\n\treturn \"{n}\"\n}\n",
            ),
        ],
        parameters: ["amount int", "amount, rate int", "amount int, rest ...int"],
        arguments: ["1", "1, 2"],
        stale: &["app/report.go:6", "rates/rates.go:14", "rates/same.go:4"],
    },
    Shape {
        files: &[
            (
                "java/Rates.java",
                "public class Rates {\n    Rates({p}) {}\n\n    static int convert({p}) {\n        return amount;\n    }\n\n    int show() {\n        return convert({a});\n    }\n}\n",
            ),
            (
                "java/Report.java",
                "public class Report {\n    int show() {\n        return Rates.convert({a});\n    }\n\n    Rates make() {\n        return new Rates({a});\n    }\n\n    String label() {\n        return \"{n}\";\n    }\n}\n",
            ),
        ],
        // コンストラクターの行は、前から 1 行ずつ確かめている。
        parameters: ["int amount", "int amount, int rate", "int value"],
        arguments: ["1", "1, 2"],
        stale: &[
            "java/Rates.java:9",
            "java/Report.java:3",
            "java/Report.java:7",
        ],
    },
    Shape {
        files: &[
            (
                "kotlin/Tax.kt",
                "package tax\n\nfun levy({p}): Int = amount\n\nclass Tax {\n    fun sum({p}): Int = amount\n\n    fun show(): Int = sum({a}) + this.sum({a})\n}\n",
            ),
            (
                "kotlin/Use.kt",
                "package app\n\nimport tax.levy\n\nfun use(): Int = levy({a})\n\nfun label(): String = \"{n}\"\n",
            ),
        ],
        parameters: [
            "amount: Int",
            "amount: Int, rate: Int",
            "amount: Int, rate: Int = 1",
        ],
        arguments: ["1", "1, 2"],
        stale: &["kotlin/Tax.kt:8", "kotlin/Use.kt:5"],
    },
    Shape {
        files: &[
            (
                "cs/Rates.cs",
                "public class Rates\n{\n    public static int Convert({p}) => amount;\n\n    public int Show() => Convert({a});\n}\n",
            ),
            (
                "cs/Report.cs",
                "public class Report\n{\n    public int Show() => Rates.Convert({a});\n\n    public string Label() => \"{n}\";\n}\n",
            ),
        ],
        parameters: [
            "int amount",
            "int amount, int rate",
            "int amount, int rate = 1",
        ],
        arguments: ["1", "1, rate: 2"],
        stale: &["cs/Rates.cs:5", "cs/Report.cs:3"],
    },
    Shape {
        files: &[
            (
                "php/rates.php",
                "<?php\n\nfunction convert({p})\n{\n    return $amount;\n}\n\nclass Rates\n{\n    private function total({p})\n    {\n        return $amount;\n    }\n\n    public function show()\n    {\n        return $this->total({a});\n    }\n}\n",
            ),
            (
                "php/report.php",
                "<?php\n\nrequire_once 'rates.php';\n\nfunction show()\n{\n    return convert({a});\n}\n\nfunction label()\n{\n    return '{n}';\n}\n",
            ),
        ],
        parameters: ["$amount", "$amount, $rate", "$amount, $rate = 1"],
        arguments: ["1", "1, 2"],
        stale: &["php/rates.php:17", "php/report.php:7"],
    },
    Shape {
        files: &[(
            "c/rates.c",
            "static int convert({p});\n\nint show(void)\n{\n    return convert({a});\n}\n\nstatic int convert({p})\n{\n    return amount;\n}\n",
        )],
        parameters: ["int amount", "int amount, int rate", "int amount, ..."],
        arguments: ["1", "1, 2"],
        stale: &["c/rates.c:5"],
    },
    Shape {
        files: &[
            (
                "Cargo.toml",
                "[package]\nname = \"shop\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("src/lib.rs", "pub mod rates;\npub mod report;\n"),
            (
                "src/rates.rs",
                "pub fn convert({p}) -> i32 {\n    amount\n}\n\npub struct Rates;\n\nimpl Rates {\n    fn total(&self, {p}) -> i32 {\n        amount\n    }\n\n    pub fn show(&self) -> i32 {\n        self.total({a})\n    }\n}\n",
            ),
            (
                "src/report.rs",
                "use crate::rates::convert;\n\npub fn show() -> i32 {\n    convert({a})\n}\n\npub fn label() -> &'static str {\n    \"{n}\"\n}\n",
            ),
        ],
        parameters: ["amount: i32", "amount: i32, rate: i32", "mut amount: i32"],
        arguments: ["1", "1, 2"],
        stale: &["src/rates.rs:13", "src/report.rs:4"],
    },
    Shape {
        files: &[
            (
                "swift/Rates.swift",
                "func convert({p}) -> Int {\n    return amount\n}\n\nclass Rates {\n    func total({p}) -> Int {\n        return amount\n    }\n\n    func show() -> Int {\n        return 1 + self.total({a})\n    }\n}\n",
            ),
            (
                "swift/Report.swift",
                "func show() -> Int {\n    return convert({a})\n}\n\nfunc label() -> String {\n    return \"{n}\"\n}\n",
            ),
        ],
        parameters: [
            "_ amount: Int",
            "_ amount: Int, rate: Int",
            "_ amount: Int, rate: Int = 1",
        ],
        arguments: ["1", "1, rate: 2"],
        stale: &["swift/Rates.swift:11", "swift/Report.swift:2"],
    },
    Shape {
        files: &[
            (
                "zig/rates.zig",
                "pub fn convert({p}) i32 {\n    return amount;\n}\n\npub fn show() i32 {\n    return convert({a});\n}\n",
            ),
            (
                "zig/report.zig",
                "const rates = @import(\"rates.zig\");\n\npub fn show() i32 {\n    return rates.convert({a});\n}\n\npub fn label() []const u8 {\n    return \"{n}\";\n}\n",
            ),
        ],
        parameters: [
            "amount: i32",
            "amount: i32, rate: i32",
            "comptime amount: i32",
        ],
        arguments: ["1", "1, 2"],
        stale: &["zig/report.zig:4", "zig/rates.zig:6"],
    },
];

fn write(repo: &TestRepo, path: &str, text: &str) {
    let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
    repo.create_dir_all(folder);
    repo.write(path, text);
}

/// どの書き方も、引数の並びを `parameters` 番目に、呼び出しを `arguments` 番目に変えたリポジトリ。
fn repository(parameters: usize, arguments: usize) -> TestRepo {
    let repo = TestRepo::new();
    repo.init_git();
    let put = |parameters: usize, arguments: usize, note: &str| {
        for shape in SHAPES {
            for (path, text) in shape.files {
                let text = text
                    .replace("{p}", shape.parameters[parameters])
                    .replace("{a}", shape.arguments[arguments])
                    .replace("{n}", note);
                write(&repo, path, &text);
            }
        }
    };
    put(0, 0, "before");
    repo.commit_all("before");
    put(parameters, arguments, "after");
    repo
}

/// `impact` の未解決の行。
fn unresolved(repo: &TestRepo) -> Vec<String> {
    unresolved_with(repo, false)
}

fn unresolved_with(repo: &TestRepo, staged: bool) -> Vec<String> {
    let output = cargo_bin()
        .args(["impact", "--git", "--dir"])
        .arg(repo.root())
        .args(staged.then_some("--staged"))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut rows: Vec<String> = stderr
        .lines()
        .filter_map(|line| line.trim().strip_prefix("→ "))
        .map(|row| row.split(' ').next().unwrap().to_owned())
        .collect();
    rows.sort();
    assert_eq!(output.status.code(), Some(i32::from(!rows.is_empty())));
    rows
}

/// `review --hook` の `impacts` の行。
fn hook(repo: &TestRepo, staged: bool) -> Vec<String> {
    hook_with_status(repo, staged).1
}

fn hook_with_status(repo: &TestRepo, staged: bool) -> (Option<i32>, Vec<String>) {
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .args(staged.then_some("--staged"))
        .output()
        .unwrap();
    if output.stderr.is_empty() {
        return (output.status.code(), Vec::new());
    }
    let json: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    let groups = json["impacts"].as_array().into_iter().flatten();
    let sites = groups.flat_map(|group| group["refs"].as_array().unwrap());
    let mut rows: Vec<String> = sites
        .map(|site| {
            let line = site["ln"].as_u64().unwrap() + 1;
            format!("{}:{line}", site["p"].as_str().unwrap())
        })
        .collect();
    rows.sort();
    rows.dedup();
    if !rows.is_empty() {
        assert_eq!(output.status.code(), Some(1));
    }
    (output.status.code(), rows)
}

/// `impact` と `review --hook` が、作業ツリーでも index でも、`expected` の行だけを止める。
pub(super) fn assert_rows(repo: &TestRepo, expected: &[&str]) {
    let mut expected = expected.to_vec();
    expected.sort_unstable();
    assert_eq!(unresolved(repo), expected);
    assert_eq!(hook(repo, false), expected);
    repo.stage_all();
    assert_eq!(hook(repo, true), expected, "staged");
}

#[test]
fn calls_with_the_old_arguments_are_reported_in_changed_files() {
    let expected: Vec<&str> = SHAPES
        .iter()
        .flat_map(|shape| shape.stale)
        .copied()
        .collect();
    assert_rows(&repository(1, 0), &expected);
}

#[test]
fn updated_calls_and_calls_the_new_parameters_accept_stay_resolved() {
    assert_rows(&repository(1, 1), &[]);
    assert_rows(&repository(2, 0), &[]);
}

pub(super) fn changed(files: &[(&str, &str, &str)]) -> TestRepo {
    let repo = TestRepo::new();
    repo.init_git();
    for (path, before, _) in files {
        write(&repo, path, before);
    }
    repo.commit_all("before");
    for (path, _, after) in files {
        write(&repo, path, after);
    }
    repo
}

/// `text` の `{d}` だけを変える。
fn assert_declaration(files: &[(&str, &str, [&str; 2])], expected: &[&str]) {
    let files: Vec<(&str, String, String)> = files
        .iter()
        .map(|(path, text, [before, after])| {
            (
                *path,
                text.replace("{d}", before),
                text.replace("{d}", after),
            )
        })
        .collect();
    let files: Vec<(&str, &str, &str)> = files
        .iter()
        .map(|(path, before, after)| (*path, before.as_str(), after.as_str()))
        .collect();
    assert_rows(&changed(&files), expected);
}

#[test]
fn rust_edited_calls_with_too_few_arguments() {
    let manifest = "[package]\nname = \"shop\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
    let lib = "mod scale;\nmod other;\nmod bill;\nmod alias;\nmod switched;\nmod renamed;\nmod removed;\npub use bill::cost;\n";
    let unary = "pub(crate) fn weigh(x: i32) -> i32 { x * 2 }\n";
    let binary = "pub(crate) fn weigh(x: i32, bias: i32) -> i32 { x * 2 + bias }\n";
    let bill = |expr: &str| format!("use crate::scale;\npub fn cost() -> i32 {{ {expr} }}\n");
    let before = bill("scale::weigh(4)");
    let repo = changed(&[
        ("Cargo.toml", manifest, manifest),
        ("src/lib.rs", lib, lib),
        ("src/scale.rs", unary, binary),
        ("src/other.rs", unary, unary),
        ("src/bill.rs", &before, &before),
        (
            "src/alias.rs",
            &before,
            &bill("use crate::other as scale; scale::weigh(8)"),
        ),
        ("src/switched.rs", &before, &bill("crate::other::weigh(8)")),
        (
            "src/renamed.rs",
            &before,
            "use crate::other as scale;\npub fn cost() -> i32 { scale::weigh(8) }\n",
        ),
        ("src/removed.rs", &before, &bill("8")),
    ]);
    let stale = &["src/bill.rs:2"][..];
    for (expr, expected) in [
        ("scale::weigh(4)", stale),
        ("scale::weigh(8)", stale),
        ("scale::weigh(8, 1)", &[]),
    ] {
        repo.write("src/bill.rs", bill(expr));
        for staged in [false, true] {
            if staged {
                repo.stage_all();
            }
            let case = format!("{expr}, staged={staged}");
            assert_eq!(unresolved_with(&repo, staged), expected, "{case}");
            let (code, rows) = hook_with_status(&repo, staged);
            assert_eq!(code, Some(i32::from(!expected.is_empty())), "{case}");
            assert_eq!(rows, expected, "{case}");
        }
    }
}

#[test]
fn a_call_is_read_by_its_own_lines() {
    let before = "def convert(a, b):\n    return a\n\n\ndef walk(a):\n    return walk(a - 1)\n\n\ndef show():\n    x = 1\n    return convert(1, 2)\n\n\nconvert(\n    1,\n    2,\n)\n";
    // 引数の行だけを直した呼び出しは出さない。再帰と、本体も変えた関数の中の呼び出しは出す。
    let after = "def convert(a, b, c):\n    return a\n\n\ndef walk(a, b):\n    return walk(a - 1)\n\n\ndef show():\n    x = 2\n    return convert(1, 2)\n\n\nconvert(\n    1,\n    2,\n    3,\n)\n";
    let repo = changed(&[
        ("a.py", before, after),
        // 渡した関数の本体だけを変えても、呼び出しを直したことにはならない。
        (
            "a.js",
            "function run(step) {\n  return step();\n}\n\nrun(() => {\n  log(0);\n  log(1);\n});\n",
            "function run(step, count) {\n  return step() * count;\n}\n\nrun(() => {\n  log(0);\n  log(2);\n});\n",
        ),
    ]);
    assert_rows(&repo, &["a.js:5", "a.py:11", "a.py:6"]);
}

#[test]
fn calls_that_may_not_reach_the_changed_function_stay_resolved() {
    assert_declaration(
        &[
            // デコレーターが引数を渡す。
            (
                "cli.py",
                "import click\n\n\n@click.command()\ndef main({d}):\n    return 1\n\n\nmain()\n",
                ["", "rate"],
            ),
            // 別の物のメソッド・引数で隠した名前・引数の展開・値として渡した関数。
            (
                "names.py",
                "def get(key{d}):\n    return key\n\n\ndef load(d, get):\n    return d.get(1) + get(1)\n\n\ndef pick(key{d}):\n    return key\n\n\ndef pass_on(*args):\n    return pick(*args), map(pick, args)\n",
                ["", ", other"],
            ),
            // 属性に入れ直した関数と、別のクラスの同じ名前のメソッド。
            (
                "owners.py",
                "class A:\n    def __init__(self):\n        self.run = str\n\n    def run(self, a{d}):\n        return a\n\n    def show(self, other):\n        return self.run(1) + other.sum(1)\n\n\nclass B:\n    def sum(self, a{d}):\n        return a\n",
                ["", ", b"],
            ),
            // 値が無いときの扱いを書いた引数。
            (
                "options.js",
                "function open(path{d}) {\n  options = options || {};\n  return options.mode;\n}\n\nopen(1);\n\nfunction send(path{d}) {\n  return other(path, options);\n}\n\nsend(1);\n",
                ["", ", options"],
            ),
            // 残したオーバーロードと、継承したオーバーロード。
            (
                "Base.java",
                "class Base {\n    int inherited(int a) { return a; }\n}\n{d}",
                ["", ""],
            ),
            (
                "Overloads.java",
                "class Overloads extends Base {\n    int own(int a) { return a; }\n    int own(int a, int b{d}) { return a; }\n    int inherited(int a{d}) { return a; }\n    int show() { return own(1) + inherited(1); }\n}\n",
                ["", ", int c"],
            ),
            // 受け手の付くラムダの中の名前は、渡した先の型のメンバーを指しうる。
            (
                "Build.kt",
                "class Build {\n    fun add(a: Int{d}) {}\n\n    fun show() = buildList<Int> { add(1) }\n}\n",
                ["", ", b: Int"],
            ),
            // ほかのファイルの extension にある、同じ名前のメソッド。
            (
                "Price.swift",
                "struct Price {\n    func total(_ a: Int{d}) -> Int { return a }\n    func show() -> Int { return total(1) }\n}\n",
                ["", ", _ b: Int"],
            ),
            (
                "More.swift",
                "extension Price {\n    func total(_ a: Double) -> Int { return 1 }\n}\n{d}",
                ["", ""],
            ),
            // 条件が合うときだけコンパイルする呼び出し。
            (
                "old.c",
                "static int read_one(int a{d}) { return a; }\n#ifdef OLD_API\nint show(void) { return read_one(1); }\n#endif\n",
                ["", ", int b"],
            ),
            // 属性マクロは、関数を書き換えられる。
            (
                "lib.rs",
                "#[wrap]\nfn convert(a: i32{d}) -> i32 { a }\n\npub fn show() -> i32 { convert(1) }\n",
                ["", ", b: i32"],
            ),
        ],
        &[],
    );
}
