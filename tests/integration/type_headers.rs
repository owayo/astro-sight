//! 型の見出しの変更を、書き方によらず同じように扱う (Issue #876)。
//!
//! 折り返しや `{` の位置だけの変更は出さず、2 行目より後ろの引数や基底の変更は、1 行に書いたときと同じに止める。

use serde_json::Value;

use super::marked_cases::array;
use super::support::{TestRepo, cargo_bin};

/// 変えた型の、`api` の区分。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Api {
    /// どの区分にも出ない。
    None,
    Modified,
    Closed,
    Compatible,
}

struct Case {
    label: &'static str,
    path: &'static str,
    before: &'static str,
    after: &'static str,
    caller: (&'static str, &'static str),
    /// 呼び出す側を変えた後。変えなければ空。
    updated: &'static str,
    api: Api,
    /// 影響に出る、呼び出す側の行 (1 始まり)。
    lines: &'static [usize],
}

const KOTLIN_CALLER: (&str, &str) = (
    "Report.kt",
    "package app\n\nimport shop.Rate\n\nfun make(): Rate {\n    return Rate(\"tax\", 10)\n}\n",
);
const CSHARP_CALLER: (&str, &str) = (
    "Report.cs",
    "using Shop;\n\npublic static class Report\n{\n    public static object Make() => new Rate(\"tax\", 10);\n}\n",
);

const CASES: &[Case] = &[
    Case {
        label: "Kotlin: 折り返し",
        path: "Rate.kt",
        before: "package shop\n\ndata class Rate(val name: String, val percent: Int)\n",
        after: "package shop\n\ndata class Rate(\n    val name: String, // 名前\n    val percent: Int,\n)\n",
        caller: KOTLIN_CALLER,
        updated: "",
        api: Api::None,
        lines: &[],
    },
    Case {
        label: "Kotlin: 既定値だけ",
        path: "Rate.kt",
        before: "package shop\n\nclass Rate(\n    val name: String,\n    val percent: Int = 1,\n) : Base(name)\n",
        after: "package shop\n\nclass Rate(\n    val name: String,\n    val percent: Int = 2,\n) : Base(name.trim())\n",
        caller: KOTLIN_CALLER,
        updated: "",
        api: Api::None,
        lines: &[],
    },
    Case {
        label: "Kotlin: 必須の引数を足す",
        path: "Rate.kt",
        before: "package shop\n\ndata class Rate(\n    val name: String,\n    val percent: Int,\n)\n",
        after: "package shop\n\ndata class Rate(\n    val name: String,\n    val percent: Int,\n    val region: String,\n)\n",
        caller: KOTLIN_CALLER,
        updated: "",
        api: Api::Modified,
        lines: &[6],
    },
    Case {
        label: "Kotlin: 必須の引数を足し、作る所を直す",
        path: "Rate.kt",
        before: "package shop\n\ndata class Rate(val name: String, val percent: Int)\n",
        after: "package shop\n\ndata class Rate(val name: String, val percent: Int, val region: String)\n",
        caller: KOTLIN_CALLER,
        updated: "package app\n\nimport shop.Rate\n\nfun make(): Rate {\n    return Rate(\"tax\", 10, \"jp\")\n}\n",
        api: Api::Closed,
        lines: &[],
    },
    Case {
        label: "Kotlin: 引数を渡さずにコンストラクターを指す",
        path: "Rate.kt",
        before: "package shop\n\nclass Rate(\n    val name: String,\n)\n",
        after: "package shop\n\nclass Rate(\n    val name: String,\n    val percent: Int,\n)\n",
        caller: (
            "Report.kt",
            "package app\n\nimport shop.Rate\n\nval make: (String) -> Rate = ::Rate\n",
        ),
        updated: "",
        api: Api::Modified,
        lines: &[5],
    },
    Case {
        label: "Kotlin: 次の行の基底を外す",
        path: "Rate.kt",
        before: "package shop\n\nclass Rate(val name: String, val percent: Int)\n    : Base()\n",
        after: "package shop\n\nclass Rate(val name: String, val percent: Int)\n",
        caller: KOTLIN_CALLER,
        updated: "",
        api: Api::Modified,
        lines: &[5, 6],
    },
    Case {
        label: "Kotlin: 基底を足して継承を許す",
        path: "Rate.kt",
        before: "package shop\n\nclass Rate(val name: String, val percent: Int)\n",
        after: "package shop\n\nopen class Rate(val name: String, val percent: Int) : Named\n",
        caller: KOTLIN_CALLER,
        updated: "",
        api: Api::Compatible,
        lines: &[],
    },
    Case {
        label: "C#: 折り返しと属性",
        path: "Rate.cs",
        before: "namespace Shop;\n\npublic record Rate(string Name, int Percent);\n",
        after: "namespace Shop;\n\n[Serializable]\npublic record Rate(\n    string Name,\n    int Percent\n);\n",
        caller: CSHARP_CALLER,
        updated: "",
        api: Api::None,
        lines: &[],
    },
    Case {
        label: "C#: 引数の型を変える",
        path: "Rate.cs",
        before: "namespace Shop;\n\npublic class Rate(\n    string name,\n    int percent)\n{\n}\n",
        after: "namespace Shop;\n\npublic class Rate(\n    string name,\n    string percent)\n{\n}\n",
        caller: CSHARP_CALLER,
        updated: "",
        api: Api::Modified,
        lines: &[5],
    },
    Case {
        label: "Java: record の引数を足す",
        path: "Rate.java",
        before: "package shop;\n\npublic record Rate(\n    String name\n) {\n}\n",
        after: "package shop;\n\npublic record Rate(\n    String name,\n    int percent\n) {\n}\n",
        caller: (
            "Report.java",
            "package app;\n\nimport shop.Rate;\n\nclass Report {\n    Rate kept;\n    Object made = new Rate(\"tax\");\n}\n",
        ),
        updated: "",
        api: Api::Modified,
        lines: &[7],
    },
    Case {
        label: "Java: record の引数を足し、作る所を直す",
        path: "Rate.java",
        before: "package shop;\n\npublic record Rate(String name) {\n}\n",
        after: "package shop;\n\npublic record Rate(String name, int percent) {\n}\n",
        caller: (
            "Report.java",
            "package app;\n\nimport shop.Rate;\n\nclass Report {\n    Rate kept;\n    Object made = new Rate(\"tax\");\n}\n",
        ),
        updated: "package app;\n\nimport shop.Rate;\n\nclass Report {\n    Rate kept;\n    Object made = new Rate(\"tax\", 1);\n}\n",
        api: Api::Closed,
        lines: &[],
    },
    Case {
        label: "C++: 波括弧を次の行へ",
        path: "rate.hpp",
        before: "#pragma once\n\nclass Rate : public Base {\npublic:\n    int show();\n};\n",
        after: "#pragma once\n\nclass Rate\n    : public Base\n{\npublic:\n    int show();\n};\n",
        caller: (
            "main.cpp",
            "#include \"rate.hpp\"\n\nint run() {\n    Rate rate;\n    return rate.show();\n}\n",
        ),
        updated: "",
        api: Api::None,
        lines: &[],
    },
    Case {
        label: "C++: テンプレートの引数を足す",
        path: "rate.hpp",
        before: "#pragma once\n\ntemplate <typename K>\nclass Rate {\n};\n",
        after: "#pragma once\n\ntemplate <typename K, typename V>\nclass Rate {\n};\n",
        caller: (
            "main.cpp",
            "#include \"rate.hpp\"\n\nint run() {\n    Rate<int> rate;\n    return 0;\n}\n",
        ),
        updated: "",
        api: Api::Modified,
        lines: &[4],
    },
    Case {
        label: "PHP: 折り返し",
        path: "rate.php",
        before: "<?php\n\nclass Rate implements A, B {\n}\n",
        after: "<?php\n\nclass Rate implements\n    A,\n    B\n{\n}\n",
        caller: ("report.php", "<?php\n\nvar_dump(new Rate());\n"),
        updated: "",
        api: Api::None,
        lines: &[],
    },
    Case {
        label: "PHP: trait の波括弧と空白",
        path: "Rate.php",
        before: "<?php\nnamespace Demo;\ntrait Rate {}\n",
        after: "<?php\nnamespace Demo;\ntrait Rate\n{ }\n",
        caller: (
            "Report.php",
            "<?php\nnamespace App;\nuse Demo\\Rate;\nclass Report { use Rate; }\n",
        ),
        updated: "",
        api: Api::None,
        lines: &[],
    },
    Case {
        label: "Python: 折り返し",
        path: "rate.py",
        before: "class Rate(Base, metaclass=Meta):\n    pass\n",
        after: "class Rate(\n    Base,\n    metaclass=Meta,\n):\n    pass\n",
        caller: ("report.py", "from rate import Rate\n\nprint(Rate())\n"),
        updated: "",
        api: Api::None,
        lines: &[],
    },
    Case {
        label: "Go: 型引数を足す",
        path: "shop/rate.go",
        before: "package shop\n\ntype Rate[\n\tK comparable,\n] struct {\n\tKey K\n}\n",
        after: "package shop\n\ntype Rate[\n\tK comparable,\n\tV any,\n] struct {\n\tKey K\n}\n",
        caller: ("shop/report.go", "package shop\n\nvar rates Rate[string]\n"),
        updated: "",
        api: Api::Modified,
        lines: &[],
    },
    Case {
        label: "TypeScript: 折り返し",
        path: "rate.ts",
        before: "export class Rate<K> implements Named, Sized {\n  name = '';\n}\n",
        after: "export class Rate<K>\n  implements Named, Sized\n{\n  name = '';\n}\n",
        caller: (
            "report.ts",
            "import { Rate } from './rate';\n\nconsole.log(new Rate<string>());\n",
        ),
        updated: "",
        api: Api::None,
        lines: &[],
    },
    Case {
        label: "Swift: 折り返し",
        path: "Rate.swift",
        before: "public class Rate: Named, Sized {\n    public init() {}\n}\n",
        after: "public class Rate:\n    Named,\n    Sized\n{\n    public init() {}\n}\n",
        caller: ("main.swift", "print(Rate())\n"),
        updated: "",
        api: Api::None,
        lines: &[],
    },
    Case {
        label: "Zig: 1 行の enum を複数行に",
        path: "rate.zig",
        before: "pub const Rate = enum { low, high };\n",
        after: "pub const Rate = enum {\n    low,\n    high,\n};\n",
        caller: (
            "main.zig",
            "const Rate = @import(\"rate.zig\").Rate;\n\npub const rate = Rate.low;\n",
        ),
        updated: "",
        api: Api::None,
        lines: &[],
    },
    Case {
        label: "C: 1 行の enum を複数行に",
        path: "rate.h",
        before: "#pragma once\n\nenum Rate { LOW, HIGH };\n",
        after: "#pragma once\n\nenum Rate\n{\n    LOW,\n    HIGH,\n};\n",
        caller: (
            "main.c",
            "#include \"rate.h\"\n\nint run(void) {\n    enum Rate rate = LOW;\n    return rate;\n}\n",
        ),
        updated: "",
        api: Api::None,
        lines: &[],
    },
];

fn hook(repo: &TestRepo, args: &[&str]) -> (Option<i32>, Value) {
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let json = match stderr.trim().is_empty() {
        true => Value::Null,
        false => serde_json::from_str(&stderr).expect(&stderr),
    };
    (output.status.code(), json)
}

#[test]
fn csharp_record_deconstruction_must_follow_the_new_arity() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write(".gitattributes", "* -text\n");
    repo.write("Pixel.cs", "public record Pixel(int X, int Y);\n");
    let caller = r#"public record Pair(int A, int B);
public static class Canvas
{
    public static int Offset()
    {
        var point = new Pixel(3, 5);
        var (x, y) = point;
        var other = new Pair(1, 2);
        var (a, b) = other;
        var (c, d) = (3, 4);
        return x + y + a + b + c + d;
    }
}
"#;
    repo.write("Canvas.cs", caller);
    repo.commit_all("before");
    let header = "public record Pixel(int X, int Y, int Layer)";
    repo.write("Pixel.cs", format!("{header};\n"));
    let stale = caller.replace("Pixel(3, 5)", "Pixel(3, 5, 1)");
    repo.write("Canvas.cs", &stale);
    let check = |args: &[&str], broken: bool| {
        let (code, json) = hook(&repo, args);
        let has = |key: &str| array(&json["api"][key]).any(|one| one["n"] == "Pixel");
        assert_eq!(has("mod"), broken, "{args:?}: {json}");
        assert_eq!(has("mod_closed"), !broken, "{args:?}: {json}");
        let lines: Vec<_> = array(&json["impacts"])
            .flat_map(|group| array(&group["refs"]))
            .filter(|place| place["p"] == "Canvas.cs")
            .map(|place| place["ln"].as_u64().unwrap())
            .collect();
        assert_eq!(lines, if broken { &[6][..] } else { &[] }, "{json}");
        assert_eq!(code, Some(i32::from(broken)), "{json}");
    };
    check(&[], true);
    repo.stage_all();
    repo.write("Canvas.cs", stale.replace("(x, y)", "(x, y, _)"));
    check(&["--staged"], true);
    check(&[], false);
    repo.stage_all();
    repo.write("Canvas.cs", &stale);
    check(&["--staged"], false);
    repo.write(
        "Pixel.cs",
        format!("{header}\n{{\n    public void Deconstruct(out int x, out int y) => (x, y) = (X, Y);\n}}\n"),
    );
    check(&[], false);
    repo.stage_all();
    check(&["--staged"], false);
}

#[test]
fn csharp_record_patterns_and_conditional_calls_report_stale_deconstruction() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write(".gitattributes", "* -text\n");
    repo.write("Rect.cs", "public record Rect(int W, int H);\n");
    let caller = r#"public record Pair(int A, int B);
public class Canvas {
    public void Draw(Rect box, Rect[] boxes, object item) {
        if (box is Rect(var w, var h)) {}
        foreach (var (x, y) in boxes) {}
        box?.Deconstruct(out var a, out var b);
        if (item is Pair(var i, var j)) {}
    }
}
"#;
    repo.write("Canvas.cs", caller);
    repo.commit_all("before");
    let header = "public record Rect(int W, int H, int Page)";
    repo.write("Rect.cs", format!("{header};\n"));
    let check = |args: &[&str], expected: &[u64]| {
        let (code, json) = hook(&repo, args);
        let mut lines: Vec<_> = array(&json["impacts"])
            .flat_map(|group| array(&group["refs"]))
            .filter(|place| place["p"] == "Canvas.cs")
            .map(|place| place["ln"].as_u64().unwrap())
            .collect();
        lines.sort_unstable();
        assert_eq!(lines, expected, "{args:?}: {json}");
        let has = |key: &str| array(&json["api"][key]).any(|one| one["n"] == "Rect");
        assert_eq!(has("mod"), !expected.is_empty(), "{json}");
        assert_eq!(has("mod_closed"), expected.is_empty(), "{json}");
        assert_eq!(code, Some(i32::from(!expected.is_empty())), "{json}");
    };
    let stale = &[3, 4, 5];
    check(&[], stale);
    repo.stage_all();
    let updated = caller
        .replace("var w, var h", "var w, var h, _")
        .replace("(x, y)", "(x, y, _)")
        .replace("out var b", "out var b, out _");
    repo.write("Canvas.cs", updated);
    check(&["--staged"], stale);
    check(&[], &[]);
    repo.write("Canvas.cs", caller);
    let with_deconstruct = format!(
        "{header}\n{{\n    public void Deconstruct(out int w, out int h) => (w, h) = (W, H);\n}}\n"
    );
    repo.write("Rect.cs", &with_deconstruct);
    check(&[], &[]);

    // 旧引数名 W・H は、追加したメソッドの w・h とは一致しない。
    repo.write("Rect.cs", "public record Rect(int W, int H);\n");
    repo.write(
        "Canvas.cs",
        caller.replace("Rect(var w, var h)", "Rect(W: var w, H: var h)"),
    );
    repo.commit_all("named pattern");
    repo.write("Rect.cs", with_deconstruct);
    let (code, json) = hook(&repo, &[]);
    assert_eq!(code, Some(1), "{json}");
    assert!(
        array(&json["api"]["mod"]).any(|one| one["n"] == "Rect"),
        "{json}"
    );
}

#[test]
fn type_headers_are_compared_by_their_parts() {
    for case in CASES {
        let repo = TestRepo::new();
        repo.init_git();
        repo.write(".gitattributes", "* -text\n");
        repo.create_dir_all("shop");
        let (caller, text) = case.caller;
        repo.write(case.path, case.before);
        repo.write(caller, text);
        repo.commit_all("before");
        repo.write(case.path, case.after);
        if !case.updated.is_empty() {
            repo.write(caller, case.updated);
        }
        let check = |args: &[&str]| {
            let (code, json) = hook(&repo, args);
            let has = |key: &str| array(&json["api"][key]).any(|one| one["n"] == "Rate");
            let found = [
                (Api::Modified, has("mod")),
                (Api::Closed, has("mod_closed")),
                (Api::Compatible, has("mod_compat")),
            ];
            let found: Vec<Api> = found
                .into_iter()
                .filter_map(|(api, is_found)| is_found.then_some(api))
                .collect();
            let expected: Vec<Api> = Some(case.api)
                .filter(|api| *api != Api::None)
                .into_iter()
                .collect();
            let mut lines: Vec<usize> = array(&json["impacts"])
                .flat_map(|group| array(&group["refs"]))
                .filter(|place| place["p"] == caller)
                .map(|place| place["ln"].as_u64().unwrap() as usize + 1)
                .collect();
            lines.sort_unstable();
            assert_eq!(found, expected, "{}: {json}", case.label);
            assert_eq!(lines, case.lines, "{}: {json}", case.label);
            let is_blocked = case.api == Api::Modified || !case.lines.is_empty();
            assert_eq!(code, Some(i32::from(is_blocked)), "{}: {json}", case.label);
        };
        check(&[]);
        repo.stage_all();
        check(&["--staged"]);
    }
}

#[test]
fn go_alias_spacing_keeps_the_contract_but_changing_the_type_does_not() {
    for (before, after, changed) in [
        ("= int", "=  int", false),
        ("= int", "=/* units */int", false),
        ("= int", "= string", true),
        ("= int", "int", true),
        (
            "= struct {\n X int `json:\"x y\"`\n}",
            "= struct {\n X int `json:\"x  y\"`\n}",
            true,
        ),
        ("= struct { X Y }", "= struct { X\n Y }", true),
    ] {
        let repo = TestRepo::new();
        repo.init_git();
        let write =
            |ty: &str| repo.write("types.go", format!("package bakery\n\ntype Loaves {ty}\n"));
        write(before);
        let usage = if before.contains("struct") {
            "type X int\ntype Y int\nvar dozen Loaves"
        } else {
            "var dozen Loaves = 12"
        };
        repo.write("order.go", format!("package bakery\n\n{usage}\n"));
        repo.commit_all("before");
        write(after);
        for args in [&[][..], &["--staged"][..]] {
            if !args.is_empty() {
                repo.stage_all();
            }
            let (code, json) = hook(&repo, args);
            assert_eq!(code, Some(i32::from(changed)), "{after}: {json}");
            assert_eq!(
                array(&json["api"]["mod"]).any(|item| item["n"] == "Loaves"),
                changed,
                "{after}: {json}"
            );
        }
    }
}

#[test]
fn csharp_record_methods_do_not_change_the_type_header() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write(".gitattributes", "* -text\n");
    repo.write("Gauge.cs", "public record Gauge(int Row, int Column);\n");
    let caller = r#"public class View
{
    public void Save(Gauge entry) {}
    public int Sum()
    {
        var point = new Gauge(1, 2);
        var (row, column) = point;
        return row + column;
    }
}
"#;
    repo.write("View.cs", caller);
    repo.commit_all("before");
    let method = "public int Number() => Row;";
    let overload =
        "public void Deconstruct(out int row, out int col) => (row, col) = (Row, Column);";
    let updated = caller.replace("Gauge(1, 2)", "Gauge(1, 2, 3)");
    for (extra, member, source, expected) in [
        ("", method, caller, &[][..]),
        (", int Level", overload, caller, &[5]),
        (", int Level", method, updated.as_str(), &[6]),
        (", int Level", overload, updated.as_str(), &[]),
    ] {
        repo.write("View.cs", source);
        for gap in [" ", "\n"] {
            let record =
                format!("public record Gauge(int Row, int Column{extra}) {{{gap}{member}{gap}}}\n");
            repo.write("Gauge.cs", &record);
            let (code, json) = hook(&repo, &[]);
            let lines: Vec<_> = array(&json["impacts"])
                .flat_map(|group| array(&group["refs"]))
                .filter(|place| place["p"] == "View.cs")
                .map(|place| place["ln"].as_u64().unwrap())
                .collect();
            assert_eq!(lines, expected, "{record}: {json}");
            let has = |key: &str| array(&json["api"][key]).any(|one| one["n"] == "Gauge");
            assert_eq!(has("mod"), !expected.is_empty(), "{record}: {json}");
            assert_eq!(
                has("mod_closed"),
                !extra.is_empty() && expected.is_empty(),
                "{record}: {json}"
            );
            assert_eq!(
                code,
                Some(i32::from(!expected.is_empty())),
                "{record}: {json}"
            );
        }
    }
}
