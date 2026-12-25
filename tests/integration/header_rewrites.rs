//! 関数・メソッドの見出しを、呼び出し方と戻り値を変えずに書き換えた変更 (Issue #870)。
//!
//! 折り返し・コメント・`{` の位置・修飾子の順・名前で渡せない言語の引数名・害の無い注釈・式で書いた本体
//! だけの変更では、`impact` の未解決の影響も `review --hook` の `api.mod` も出さない。型・並び・必須の
//! 引数・戻り値・知らない注釈の変更は、同じ差分に混ざっていても出す。

use std::collections::BTreeSet;

use super::support::*;

/// どちらに出るはずの変更か。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Expected {
    /// 呼び出し側は変わらない。
    Nothing,
    /// 影響と `api.mod` の両方。
    Both,
    Impact,
    Api,
}
use Expected::{Api, Both, Impact, Nothing};

/// 1 つの宣言の旧新と、それを使う行。`(変える前, 変えた後, 使う行, 出るはずの所)`。
type Rewrite = (&'static str, &'static str, &'static str, Expected);

struct Language {
    /// 宣言を並べるファイルと、その前後。
    module: (&'static str, &'static str, &'static str),
    /// 使う行を並べるファイルと、その前後。
    caller: (&'static str, &'static str, &'static str),
    rewrites: &'static [Rewrite],
}

/// 使う行が呼ぶ名前。`rates.convert(1)` なら `convert`。
fn called_name(call: &str) -> &str {
    let (callee, _) = call.rsplit_once('(').unwrap();
    callee
        .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()
        .unwrap()
}

const LANGUAGES: &[Language] = &[
    Language {
        module: ("ts/rates.ts", "", ""),
        caller: ("ts/report.ts", "import * as rates from './rates';\n", ""),
        rewrites: &[
            (
                "export function tsWrapped(a: number, b: number): number {\n  return a + b;\n}\n",
                "export function tsWrapped(\n  a: number,\n  b: number,\n): number {\n  return a + b;\n}\n",
                "rates.tsWrapped(1, 2);",
                Nothing,
            ),
            (
                "export function tsSpaced(a: number, b: number): number {\n  return a + b;\n}\n",
                "export function tsSpaced ( a:number /* 左 */, b:number, )\n  : number\n{ // 合計\n  return a + b;\n}\n",
                "rates.tsSpaced(1, 2);",
                Nothing,
            ),
            (
                "export function tsRenamed(a: number, b: number) {\n  return a + b;\n}\n",
                "export function tsRenamed(left: number, right: number) {\n  return left + right;\n}\n",
                "rates.tsRenamed(1, 2);",
                Nothing,
            ),
            (
                "export const tsArrow = (a: number): number => a * 2;\n",
                "export const tsArrow = (\n  value: number,\n): number => value + value;\n",
                "rates.tsArrow(1);",
                Nothing,
            ),
            (
                "export function tsRetyped(a: number): number {\n  return a;\n}\n",
                "export function tsRetyped(\n  a: string,\n): number {\n  return Number(a);\n}\n",
                "rates.tsRetyped(1);",
                Both,
            ),
            (
                "export const tsExtended = (a: number): number => a;\n",
                "export const tsExtended = (a: number, b: number): number => a + b;\n",
                "rates.tsExtended(1);",
                Both,
            ),
            // 戻り値の型を書かず、折り返すのと一緒に本体も変えた。
            (
                "export function tsInferred(a: number) {\n  return a;\n}\n",
                "export function tsInferred(\n  a: number,\n) {\n  return String(a);\n}\n",
                "rates.tsInferred(1);",
                Both,
            ),
        ],
    },
    Language {
        module: ("js/rates.js", "", ""),
        caller: ("js/report.js", "import * as rates from './rates.js';\n", ""),
        rewrites: &[
            (
                "export function jsWrapped(a, b) {\n  return a + b;\n}\n",
                "export function jsWrapped(\n  a,\n  b,\n) {\n  return a - b;\n}\n",
                "rates.jsWrapped(1, 2);",
                Nothing,
            ),
            (
                "export function jsRenamed(a, { rate: r }) {\n  return a * r;\n}\n",
                "export function jsRenamed(value, { rate: percent }) {\n  return value * percent;\n}\n",
                "rates.jsRenamed(1, { rate: 2 });",
                Nothing,
            ),
            (
                "export function jsKeyed(a, { rate: r }) {\n  return a * r;\n}\n",
                "export function jsKeyed(a, { percent: r }) {\n  return a * r;\n}\n",
                "rates.jsKeyed(1, { rate: 2 });",
                Both,
            ),
        ],
    },
    Language {
        module: (
            "go/rates/rates.go",
            "package rates\n\ntype Rect struct{ W int }\n\n",
            "",
        ),
        caller: (
            "go/main.go",
            "package main\n\nimport \"example.com/shop/go/rates\"\n\nfunc main() {\n",
            "}\n",
        ),
        rewrites: &[
            (
                "func GoWrapped(a int, b int) int {\n\treturn a + b\n}\n",
                "func GoWrapped(\n\ta int,\n\tb int,\n) int {\n\treturn a + b\n}\n",
                "\trates.GoWrapped(1, 2)",
                Nothing,
            ),
            (
                "func GoGrouped(a int, b int) int {\n\treturn a + b\n}\n",
                "func GoGrouped(x, y int) (sum int) { // 合計\n\treturn x + y\n}\n",
                "\trates.GoGrouped(1, 2)",
                Nothing,
            ),
            (
                "func (r Rect) GoReceiver(scale int) int {\n\treturn r.W * scale\n}\n",
                "func (rect Rect) GoReceiver(_ int) int {\n\treturn rect.W\n}\n",
                "\trates.Rect{W: 1}.GoReceiver(2)",
                Nothing,
            ),
            (
                "func GoRetyped(a int, b int) int {\n\treturn a + b\n}\n",
                "func GoRetyped(a, b int64) int {\n\treturn int(a + b)\n}\n",
                "\trates.GoRetyped(1, 2)",
                Both,
            ),
        ],
    },
    Language {
        module: (
            "java/shop/Rates.java",
            "package shop;\n\npublic class Rates {\n",
            "}\n",
        ),
        caller: (
            "java/app/Report.java",
            "package app;\n\nimport shop.Rates;\n\nclass Report {\n    void run() {\n",
            "    }\n}\n",
        ),
        rewrites: &[
            (
                "    public static int javaWrapped(int a, int b) {\n        return a + b;\n    }\n",
                "    public static int javaWrapped(\n            int a, // 左\n            int b)\n    {\n        return a + b;\n    }\n",
                "        Rates.javaWrapped(1, 2);",
                Nothing,
            ),
            (
                "    public static int javaBraced(int a, int b) {\n        return a + b;\n    }\n",
                "    public static int javaBraced(int a, int b)\n    {\n        return a + b;\n    }\n",
                "        Rates.javaBraced(1, 2);",
                Nothing,
            ),
            (
                "    public static int javaRenamed(int a, int b) {\n        return a + b;\n    }\n",
                "    static public synchronized int javaRenamed(final int x, final int y) {\n        return x + y;\n    }\n",
                "        Rates.javaRenamed(1, 2);",
                Nothing,
            ),
            (
                "    public static int javaAnnotated(int a) {\n        return a;\n    }\n",
                "    @SuppressWarnings(\"unused\")\n    public static int javaAnnotated(int a) {\n        return a;\n    }\n",
                "        Rates.javaAnnotated(1);",
                Nothing,
            ),
            // 呼び出す側に警告が出る。警告をエラーにするビルドでは通らない。
            (
                "    public static int javaDeprecated(int a) {\n        return a;\n    }\n",
                "    @Deprecated\n    public static int javaDeprecated(int a) {\n        return a;\n    }\n",
                "        Rates.javaDeprecated(1);",
                Api,
            ),
            (
                "    public static int javaCached(int a) {\n        return a;\n    }\n",
                "    @Cached\n    public static int javaCached(int a) {\n        return a;\n    }\n",
                "        Rates.javaCached(1);",
                Api,
            ),
            (
                "    public static int javaThrowing(int a) {\n        return a;\n    }\n",
                "    public static int javaThrowing(int a) throws Exception {\n        return a;\n    }\n",
                "        Rates.javaThrowing(1);",
                Both,
            ),
            (
                "    public static int\n    javaReturned(int a) {\n        return a;\n    }\n",
                "    public static long\n    javaReturned(int a) {\n        return a;\n    }\n",
                "        Rates.javaReturned(1);",
                Both,
            ),
        ],
    },
    Language {
        module: ("kotlin/shop/Rates.kt", "package shop\n\n", ""),
        caller: (
            "kotlin/app/Report.kt",
            "package app\n\nimport shop.*\n\nfun run() {\n",
            "}\n",
        ),
        rewrites: &[
            (
                "fun kotlinWrapped(a: Int, b: Int): Int {\n    return a + b\n}\n",
                "public fun kotlinWrapped(\n    a: Int,\n    b: Int,\n): Int {\n    return a + b\n}\n",
                "    kotlinWrapped(1, 2)",
                Nothing,
            ),
            (
                "fun kotlinExpression(a: Int): Int = a * 2\n",
                "fun kotlinExpression(a: Int): Int = a + a\n",
                "    kotlinExpression(1)",
                Nothing,
            ),
            (
                "fun kotlinBlock(a: Int): Int = a * 2\n",
                "fun kotlinBlock(a: Int): Int {\n    return a * 2\n}\n",
                "    kotlinBlock(1)",
                Nothing,
            ),
            // 呼び出す側は `a = 1` と書ける。
            (
                "fun kotlinNamed(a: Int): Int {\n    return a\n}\n",
                "fun kotlinNamed(value: Int): Int {\n    return value\n}\n",
                "    kotlinNamed(a = 1)",
                Both,
            ),
            // 型を書かない式の本体は、戻り値の型を決める。
            (
                "fun kotlinInferred(a: Int) = a * 2\n",
                "fun kotlinInferred(a: Int) = a.toString()\n",
                "    kotlinInferred(1)",
                Impact,
            ),
            (
                "fun <T>\nkotlinBound(a: T): Int {\n    return 1\n}\n",
                "fun <T : Number>\nkotlinBound(a: T): Int {\n    return 1\n}\n",
                "    kotlinBound(1)",
                Both,
            ),
        ],
    },
    Language {
        module: (
            "csharp/Rates.cs",
            "namespace Shop\n{\n    public static class Rates\n    {\n",
            "    }\n}\n",
        ),
        caller: (
            "csharp/Report.cs",
            "using Shop;\n\nclass Report\n{\n    void Run()\n    {\n",
            "    }\n}\n",
        ),
        rewrites: &[
            (
                "        public static int CsWrapped(int a, int b)\n        {\n            return a + b;\n        }\n",
                "        static public int CsWrapped(\n            int a,\n            int b) { // 合計\n            return a + b;\n        }\n",
                "        Rates.CsWrapped(1, 2);",
                Nothing,
            ),
            (
                "        public static int CsExpression(int a) => a * 2;\n",
                "        public static int CsExpression(int a) => a + a;\n",
                "        Rates.CsExpression(1);",
                Nothing,
            ),
            (
                "        public static int CsBlock(int a) => a * 2;\n",
                "        public static int CsBlock(int a)\n        {\n            return a * 2;\n        }\n",
                "        Rates.CsBlock(1);",
                Nothing,
            ),
            (
                "        public static int CsObsolete(int a)\n        {\n            return a;\n        }\n",
                "        [System.Obsolete(\"use CsWrapped\")]\n        public static int CsObsolete(int a)\n        {\n            return a;\n        }\n",
                "        Rates.CsObsolete(1);",
                Api,
            ),
            (
                "        public static int CsNamed(int a)\n        {\n            return a;\n        }\n",
                "        public static int CsNamed(int value)\n        {\n            return value;\n        }\n",
                "        Rates.CsNamed(a: 1);",
                Both,
            ),
            (
                "        public static int\n            CsReturned(int a)\n        {\n            return a;\n        }\n",
                "        public static long\n            CsReturned(int a)\n        {\n            return a;\n        }\n",
                "        Rates.CsReturned(1);",
                Both,
            ),
            (
                "        public static int\n            CsOrdered(int a)\n        {\n            return a;\n        }\n",
                "        [System.Diagnostics.DebuggerHidden]\n        static public int\n            CsOrdered(int a)\n        {\n            return a;\n        }\n",
                "        Rates.CsOrdered(1);",
                Nothing,
            ),
        ],
    },
    Language {
        module: (
            "php/Rates.php",
            "<?php\n\nnamespace Shop;\n\nclass Rates\n{\n",
            "}\n",
        ),
        caller: ("php/report.php", "<?php\n\nuse Shop\\Rates;\n\n", ""),
        rewrites: &[
            (
                "    public static function phpWrapped(int $a, int $b): int\n    {\n        return $a + $b;\n    }\n",
                "    static function phpWrapped(\n        int $a,\n        int $b,\n    ): int { // 合計\n        return $a + $b;\n    }\n",
                "Rates::phpWrapped(1, 2);",
                Nothing,
            ),
            (
                "    public static function phpAnnotated(int $a): int\n    {\n        return $a;\n    }\n",
                "    #[\\ReturnTypeWillChange]\n    static public function phpAnnotated(int $a): int\n    {\n        return $a;\n    }\n",
                "Rates::phpAnnotated(1);",
                Nothing,
            ),
            // 呼び出す側は `a: 1` と書ける。
            (
                "    public static function phpNamed(int $a): int\n    {\n        return $a;\n    }\n",
                "    public static function phpNamed(int $value): int\n    {\n        return $value;\n    }\n",
                "Rates::phpNamed(a: 1);",
                Both,
            ),
            (
                "    public static function phpReference(int $a): int\n    {\n        return $a;\n    }\n",
                "    public static function phpReference(\n        int &$a\n    ): int {\n        return $a;\n    }\n",
                "Rates::phpReference(1);",
                Both,
            ),
        ],
    },
    Language {
        module: ("ruby/rates.rb", "class Rates\n", "end\n"),
        caller: (
            "ruby/report.rb",
            "require_relative 'rates'\n\nrates = Rates.new\n",
            "",
        ),
        rewrites: &[
            (
                "  def ruby_joined(\n    a,\n    b\n  )\n    a + b\n  end\n\n",
                "  def ruby_joined(x, y) # 合計\n    x + y\n  end\n\n",
                "rates.ruby_joined(1, 2)",
                Nothing,
            ),
            (
                "  def ruby_endless(a) = a * 2\n\n",
                "  def ruby_endless(a) = a + a\n\n",
                "rates.ruby_endless(1)",
                Nothing,
            ),
            (
                "  def ruby_keyword(a, rate:)\n    a * rate\n  end\n\n",
                "  def ruby_keyword(a, percent:)\n    a * percent\n  end\n\n",
                "rates.ruby_keyword(1, rate: 2)",
                Both,
            ),
            (
                "  def ruby_private(a)\n    a\n  end\n\n",
                "  private def ruby_private(a)\n    a\n  end\n\n",
                "rates.ruby_private(1)",
                Both,
            ),
        ],
    },
    Language {
        module: ("swift/Rates.swift", "", ""),
        caller: ("swift/Report.swift", "func run() {\n", "}\n"),
        rewrites: &[
            (
                "public func swiftInner(a: Int, _ b: Int) -> Int {\n    return a + b\n}\n",
                "@discardableResult\npublic func swiftInner(\n    a left: Int,\n    _ right: Int\n) -> Int {\n    return left + right\n}\n",
                "    swiftInner(a: 1, 2)",
                Nothing,
            ),
            (
                "func swiftInternal(_ a: Int) -> Int {\n    return a\n}\n",
                "internal func swiftInternal(_ value: Int) -> Int { // 値\n    return value\n}\n",
                "    swiftInternal(1)",
                Nothing,
            ),
            (
                "public func swiftLabel(a: Int) -> Int {\n    return a\n}\n",
                "public func swiftLabel(b: Int) -> Int {\n    return b\n}\n",
                "    swiftLabel(a: 1)",
                Both,
            ),
        ],
    },
    Language {
        module: ("c/rates.c", "", ""),
        caller: (
            "c/report.c",
            "#include \"rates.h\"\n\nvoid run(void) {\n",
            "}\n",
        ),
        rewrites: &[
            (
                "int c_braced(int a, int b)\n{\n    return a + b;\n}\n",
                "int\nc_braced(const int x,\n         const int y) {\n    return x + y;\n}\n",
                "    c_braced(1, 2);",
                Nothing,
            ),
            (
                "int c_pointer(int *a)\n{\n    return *a;\n}\n",
                "int c_pointer(const int *a) {\n    return *a;\n}\n",
                "    c_pointer(0);",
                Both,
            ),
            // 戻り値の型だけを前の行に置いた宣言。
            (
                "int\nc_returned(int a)\n{\n    return a;\n}\n",
                "long\nc_returned(int a)\n{\n    return a;\n}\n",
                "    c_returned(1);",
                Both,
            ),
            (
                "extern inline int\nc_ordered(int a)\n{\n    return a;\n}\n",
                "inline extern int /* 値 */\nc_ordered(int a)\n{\n    return a;\n}\n",
                "    c_ordered(1);",
                Nothing,
            ),
        ],
    },
    Language {
        module: ("cpp/rates.hpp", "#pragma once\n\n", ""),
        caller: (
            "cpp/report.cpp",
            "#include \"rates.hpp\"\n\nvoid run() {\n",
            "}\n",
        ),
        rewrites: &[
            (
                "inline int cpp_used(int a, int b = 1)\n{\n    return a + b;\n}\n",
                "[[maybe_unused]] inline int cpp_used(int x, int = 1) {\n    return x;\n}\n",
                "    cpp_used(1);",
                Nothing,
            ),
            // 関数の型と、オーバーライドできる形が変わる。
            (
                "inline int cpp_noexcept(int a)\n{\n    return a;\n}\n",
                "inline int cpp_noexcept(int a) noexcept\n{\n    return a;\n}\n",
                "    cpp_noexcept(1);",
                Both,
            ),
            (
                "inline const Rate &\ncpp_returned(int a)\n{\n    return shared;\n}\n",
                "inline Rate &\ncpp_returned(int a)\n{\n    return shared;\n}\n",
                "    cpp_returned(1);",
                Both,
            ),
            (
                "inline int\ncpp_checked(int a)\n{\n    return a;\n}\n",
                "[[nodiscard]]\ninline int\ncpp_checked(int a)\n{\n    return a;\n}\n",
                "    cpp_checked(1);",
                Api,
            ),
        ],
    },
    Language {
        module: ("zig/rates.zig", "", ""),
        caller: (
            "zig/report.zig",
            "const rates = @import(\"rates.zig\");\n\npub fn run() void {\n",
            "}\n",
        ),
        rewrites: &[
            (
                "pub fn zigWrapped(comptime T: type, a: T) T {\n    return a;\n}\n",
                "pub fn zigWrapped(\n    comptime Value: type,\n    a: Value,\n) Value {\n    return a;\n}\n",
                "    _ = rates.zigWrapped(u32, 1);",
                Nothing,
            ),
            (
                "pub fn zigRetyped(a: u32) u32 {\n    return a;\n}\n",
                "pub fn zigRetyped(\n    a: u64,\n) u32 {\n    return @intCast(a);\n}\n",
                "    _ = rates.zigRetyped(1);",
                Both,
            ),
        ],
    },
    // 同じ名前のメソッドが、同じファイルの別のクラスにもある。
    Language {
        module: ("python/rates.py", "", ""),
        caller: (
            "python/report.py",
            "from rates import A, B, python_named\n\n",
            "",
        ),
        rewrites: &[
            (
                "class A:\n    def python_same(self, a):\n        return a\n\n\nclass B:\n    def python_same(self, a):\n        return a\n\n\n",
                "class A:\n    def python_same(\n        self,\n        a,\n    ):  # 値\n        return a\n\n\nclass B:\n    def python_same(self, a):  # 値\n        return a\n\n\n",
                "A().python_same(1)",
                Nothing,
            ),
            // 呼び出す側は `a=1` と書ける。
            (
                "def python_named(a):\n    return a\n",
                "def python_named(value):\n    return value\n",
                "python_named(a=1)",
                Both,
            ),
        ],
    },
];

/// 言語ごとのファイルを作り、`changed` なら変えた後の宣言を書く。
fn write_modules(repo: &TestRepo, changed: bool) {
    for language in LANGUAGES {
        let (path, head, tail) = language.module;
        let declarations: String = language
            .rewrites
            .iter()
            .map(|(old, new, _, _)| if changed { *new } else { *old })
            .collect();
        repo.create_dir_all(std::path::Path::new(path).parent().unwrap());
        repo.write(path, format!("{head}{declarations}{tail}"));
    }
}

fn rewritten_repo() -> TestRepo {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write(".gitattributes", "* -text\n");
    repo.write("go.mod", "module example.com/shop\n\ngo 1.22\n");
    write_modules(&repo, false);
    for language in LANGUAGES {
        let (path, head, tail) = language.caller;
        let calls: String = language
            .rewrites
            .iter()
            .map(|(_, _, call, _)| format!("{call}\n"))
            .collect();
        repo.create_dir_all(std::path::Path::new(path).parent().unwrap());
        repo.write(path, format!("{head}{calls}{tail}"));
    }
    repo.commit_all("base");
    write_modules(&repo, true);
    repo
}

fn expected_names(kinds: &[Expected]) -> BTreeSet<String> {
    LANGUAGES
        .iter()
        .flat_map(|language| language.rewrites)
        .filter(|(_, _, _, expected)| kinds.contains(expected))
        .map(|(_, _, call, _)| called_name(call).to_owned())
        .collect()
}

/// `review --hook` の、影響の名前と `api.mod` の名前 (所有する型を除く)。
fn hook_names(repo: &TestRepo, source: &[&str]) -> (BTreeSet<String>, BTreeSet<String>) {
    let output = cargo_bin()
        .args(["review", "--hook", "--dir"])
        .arg(repo.root())
        .args(source)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let code = output.status.code();
    if stderr.trim().is_empty() {
        assert_eq!(code, Some(0));
        return Default::default();
    }
    let json: serde_json::Value = serde_json::from_str(&stderr).expect(&stderr);
    let blocks = !json["blocking_categories"].as_array().unwrap().is_empty();
    assert_eq!(code, Some(i32::from(blocks)), "{stderr}");
    let list = |value: &serde_json::Value| value.as_array().cloned().unwrap_or_default();
    let impacts = list(&json["impacts"])
        .iter()
        .flat_map(|impact| list(&impact["syms"]))
        .filter_map(|name| name.as_str().map(str::to_owned))
        .collect();
    let modified = list(&json["api"]["mod"])
        .iter()
        .filter_map(|change| change["n"].as_str())
        .map(|name| name.rsplit('.').next().unwrap().to_owned())
        .collect();
    (impacts, modified)
}

/// `impact` の終了コードと、未解決に挙がった名前。
fn unresolved_names(repo: &TestRepo) -> (Option<i32>, BTreeSet<String>) {
    let output = cargo_bin()
        .args(["impact", "--git", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    let names = String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter_map(|line| line.trim().strip_prefix("→ "))
        .filter_map(|row| row.split_once('['))
        .flat_map(|(_, names)| names.trim_end_matches(']').split(", "))
        .map(str::to_owned)
        .collect();
    (output.status.code(), names)
}

#[test]
fn header_rewrites_reach_neither_impacts_nor_api_changes() {
    let repo = rewritten_repo();
    let impacts = expected_names(&[Both, Impact]);
    let modified = expected_names(&[Both, Api]);
    assert!(impacts.len() > 10 && modified.len() > 10, "対照が足りない");
    assert_eq!(unresolved_names(&repo), (Some(1), impacts.clone()));
    assert_eq!(
        hook_names(&repo, &["--git"]),
        (impacts.clone(), modified.clone())
    );

    // 変えた宣言は、影響の起点として残す。
    let context = repo.run_json("context", &["--git"]);
    let affected: BTreeSet<&str> = context["changes"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|change| change["affected_symbols"].as_array().unwrap())
        .filter_map(|symbol| symbol["name"].as_str())
        .collect();
    for name in expected_names(&[Nothing]) {
        assert!(affected.contains(name.as_str()), "{name}");
    }

    repo.stage_all();
    assert_eq!(
        hook_names(&repo, &["--git", "--staged"]),
        (impacts, modified)
    );
}

/// 見出しの書き換えだけの差分は、何も出さずに通る。
#[test]
fn header_rewrites_alone_pass_the_hook() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.create_dir_all("src/p");
    let java = "package p;\n\npublic class Calc {\n    public static int total(int a, int b) {\n        return a + b;\n    }\n}\n";
    repo.write("src/p/Calc.java", java);
    repo.write(
        "src/p/Use.java",
        "package p;\n\nclass Use {\n    int run() {\n        return Calc.total(1, 2);\n    }\n}\n",
    );
    repo.write(
        "rates.ts",
        "export function convert(amount: number, rate: number): number {\n  return amount * rate;\n}\n",
    );
    repo.write(
        "report.ts",
        "import { convert } from './rates';\n\nexport const shown: number = convert(1, 2);\n",
    );
    repo.commit_all("base");
    repo.write("src/p/Calc.java", java.replace("int b) {", "int b)\n    {"));
    repo.write(
        "rates.ts",
        "export function convert(\n  amount: number,\n  rate: number,\n): number {\n  return amount * rate;\n}\n",
    );
    assert_eq!(unresolved_names(&repo), (Some(0), BTreeSet::new()));
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    let json: serde_json::Value = serde_json::from_str(&stderr).expect(&stderr);
    assert!(json["impacts"].is_null() && json["api"].is_null(), "{json}");
}

/// 1 つのファイルだけを変えたリポジトリで、影響と `api.mod` に出る名前。
fn names_after(files: &[(&str, &str)], path: &str, new: &str) -> (Vec<String>, Vec<String>) {
    let repo = TestRepo::new();
    repo.init_git();
    for (path, text) in files {
        if let Some(parent) = std::path::Path::new(path).parent() {
            repo.create_dir_all(parent);
        }
        repo.write(path, text);
    }
    repo.commit_all("base");
    repo.write(path, new);
    let (impacts, modified) = hook_names(&repo, &["--git"]);
    (
        impacts.into_iter().collect(),
        modified.into_iter().collect(),
    )
}

/// コンストラクターも、見出しの書き方だけの変更なら出さない。
#[test]
fn constructor_rewrites_are_compared_by_contract() {
    let java = "package p;\n\npublic class Calc {\n    public Calc(int a, int b) {\n    }\n\n    public Calc(int a) {\n        this(a, 0);\n    }\n}\n";
    let java_files = [
        ("p/Calc.java", java),
        (
            "q/Use.java",
            "package q;\n\nimport p.Calc;\n\nclass Use {\n    Object run() {\n        new Calc(1);\n        return new Calc(1, 2);\n    }\n}\n",
        ),
    ];
    let typescript = "export class Calc {\n  constructor(a: number, private b: number) {}\n}\n";
    let typescript_files = [
        ("calc.ts", typescript),
        (
            "use.ts",
            "import { Calc } from './calc';\n\nexport const calc = new Calc(1, 2);\n",
        ),
    ];
    let none: (Vec<String>, Vec<String>) = Default::default();
    let calc = || vec!["Calc".to_owned()];
    for (files, path, edits, expected) in [
        (
            &java_files,
            "p/Calc.java",
            &[
                (
                    "Calc(int a, int b) {",
                    "Calc(\n            final int x,\n            final int y)\n    {",
                ),
                ("Calc(int a) {", "Calc(\n            int a) { // 1 つ"),
            ][..],
            none.clone(),
        ),
        (
            &java_files,
            "p/Calc.java",
            &[("Calc(int a, int b) {", "Calc(int a, String b)\n    {")],
            (calc(), calc()),
        ),
        (
            &typescript_files,
            "calc.ts",
            &[("(a: number, private", "(\n    value: number,\n    private")],
            none.clone(),
        ),
        // パラメータプロパティの名前は、フィールドの名前になる。
        (
            &typescript_files,
            "calc.ts",
            &[(
                "(a: number, private b: number)",
                "(a: number, b: number, c: number)",
            )],
            (calc(), calc()),
        ),
    ] {
        let mut new = files[0].1.to_owned();
        for (from, to) in edits {
            assert!(new.contains(from), "{from}");
            new = new.replace(from, to);
        }
        assert_eq!(names_after(files, path, &new), expected, "{new}");
    }
}

/// 見出しが同じ字句でも、型の指す先や公開の仕方を同時に変えたとき・構文エラーがあるときは、今までどおり出す。
#[test]
fn rewrites_with_other_meaningful_changes_are_still_reported() {
    let report = "import { convert } from './rates';\n\nexport const shown = convert('1');\n";
    let source = "import { Rate } from './types';\n\nexport function convert(amount: Rate): string {\n  return amount;\n}\n";
    let wrapped = source.replace("(amount: Rate)", "(\n  amount: Rate,\n)");
    let types = "export type Rate = string;\n";
    let files = [
        ("rates.ts", source),
        ("report.ts", report),
        ("types.ts", types),
        ("other.ts", types),
    ];
    let convert = || vec!["convert".to_owned()];
    for (new, expected) in [
        (wrapped.clone(), (vec![], vec![])),
        (
            wrapped.replace("'./types'", "'./other'"),
            (convert(), convert()),
        ),
        (
            wrapped.replace(
                "import { Rate } from './types';",
                "type Rate = number | string;",
            ),
            (convert(), convert()),
        ),
    ] {
        assert_eq!(names_after(&files, "rates.ts", &new), expected, "{new}");
    }
    let broken = format!("{wrapped}export const broken = ;\n");
    let (impacts, _) = names_after(&files, "rates.ts", &broken);
    assert_eq!(impacts, convert(), "{broken}");
}

/// ほかの関数を同時に変えても、書き方だけを変えた関数は出さない。同じ名前の別のメソッドの変更は隠さない。
#[test]
fn rewrites_are_judged_per_declaration() {
    let source = "export class A {\n  public total(a: number): number {\n    return a;\n  }\n}\n\nexport class B {\n  public total(a: number): number {\n    return a;\n  }\n}\n\nexport function other(a: number): number {\n  return a;\n}\n";
    let files = [
        ("rates.ts", source),
        (
            "report.ts",
            "import { A, B, other } from './rates';\n\nexport const shown = other(1);\nnew A().total(1);\nnew B().total(2);\n",
        ),
    ];
    let one_line = "total(a: number)";
    let wrapped = "total(\n    a: number,\n  )";
    let both = source.replace(one_line, wrapped);
    assert_eq!(
        names_after(
            &files,
            "rates.ts",
            &both.replace("return a;", "return a + 1;")
        ),
        (vec![], vec![])
    );
    let changed = source
        .replacen(one_line, wrapped, 1)
        .replace(one_line, "total(a: string)")
        .replacen("return a;", "return Number(a);", 2);
    let total = vec!["total".to_owned()];
    assert_eq!(
        names_after(&files, "rates.ts", &changed),
        (total.clone(), total),
        "{changed}"
    );

    // Rust も、同じ名前のメソッドがあるファイルと、ほかの関数を変えたファイルで同じ。
    let rust = "pub struct A;\npub struct B;\n\nimpl A {\n    pub fn total(&self, a: u32) -> u32 {\n        a\n    }\n}\n\nimpl B {\n    pub fn total(&self, a: u32) -> u32 {\n        a\n    }\n}\n\npub fn convert(a: u32) -> u32 {\n    a\n}\n";
    let files = [
        ("src/rates.rs", rust),
        (
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("src/lib.rs", "pub mod rates;\npub mod report;\n"),
        (
            "src/report.rs",
            "use crate::rates::{A, B, convert};\n\npub fn run(a: &A, b: &B) -> u32 {\n    a.total(1) + b.total(2) + convert(3)\n}\n",
        ),
    ];
    let new = rust
        .replace(
            "total(&self, a: u32)",
            "total(\n        &self,\n        a: u32,\n    )",
        )
        .replace(
            "convert(a: u32) -> u32 {",
            "convert(\n    a: u32,\n) -> u32 { // 値",
        )
        .replace("        a\n", "        a + 1\n");
    assert_eq!(names_after(&files, "src/rates.rs", &new), (vec![], vec![]));
}
