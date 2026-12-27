//! ファイル直下の宣言を、名前が同じだけの別の宣言と区別する。

use super::support::*;
use serde_json::Value;

struct Case {
    path: &'static str,
    before: &'static str,
    after: &'static str,
    client: &'static str,
    usage: &'static str,
    names: &'static str,
}

fn fixture(cases: &[Case]) -> TestRepo {
    let repo = TestRepo::new();
    repo.init_git();
    for case in cases {
        repo.write(case.path, case.before);
        repo.write(case.client, case.usage);
    }
    repo.commit_all("initial");
    for case in cases {
        repo.write(case.path, case.after);
    }
    repo
}

fn hook_output(repo: &TestRepo) -> std::process::Output {
    cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap()
}

fn check(repo: &TestRepo, cases: &[Case], bucket: &str) {
    let ctx = repo.run_json("context", &["--git"]);
    let changes = ctx["changes"].as_array().unwrap();
    let hook = hook_output(repo);
    assert_eq!(hook.status.code(), Some(1), "{hook:?}");
    let json: Value = serde_json::from_slice(&hook.stderr).unwrap();
    for case in cases {
        for name in case.names.split_whitespace() {
            let found = changes.iter().any(|file| {
                file["path"] == case.path
                    && file["impacted_callers"].as_array().is_some_and(|callers| {
                        callers.iter().any(|caller| {
                            caller["path"] == case.client
                                && caller["symbols"]
                                    .as_array()
                                    .unwrap()
                                    .iter()
                                    .any(|symbol| symbol == name)
                        })
                    })
            });
            assert!(found, "{} {name}: {ctx}", case.path);
            if bucket == "rm" {
                let removed = changes
                    .iter()
                    .filter(|file| file["path"] == case.path)
                    .flat_map(|file| file["affected_symbols"].as_array().into_iter().flatten())
                    .filter(|entry| entry["name"] == name && entry["change_type"] == "removed")
                    .count();
                assert_eq!(removed, 1, "{} {name}: {ctx}", case.path);
                assert!(
                    !json["impacts"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|impact| {
                            impact["src"] == case.path
                                && impact["syms"].as_array().unwrap().iter().any(|n| n == name)
                        }),
                    "{json}"
                );
            }
            let count = json["api"][bucket]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|entry| {
                    entry["f"] == case.path
                        && entry["n"].as_str().unwrap().rsplit('.').next() == Some(name)
                })
                .count();
            assert_eq!(count, 1, "{} {name}: {json}", case.path);
        }
    }
}

#[test]
fn renames_only_break_clients_still_using_the_old_name() {
    let cases = [
        Case {
            path: "prices.py",
            before: "LIMIT = 1\n",
            after: "PRICE = 1\n",
            client: "bill.py",
            usage: "from prices import LIMIT\nprint(LIMIT)\n",
            names: "LIMIT",
        },
        Case {
            path: "prices.rb",
            before: "LIMIT = 1\n",
            after: "PRICE = 1\n",
            client: "bill.rb",
            usage: "require_relative 'prices'\nputs LIMIT\n",
            names: "LIMIT",
        },
        Case {
            path: "prices.go",
            before: "package shop\nconst (\n Low = iota\n Limit\n)\nvar Rate = 2\n",
            after: "package shop\nconst (\n Low = iota\n Price\n)\nvar Ratio = 2\n",
            client: "bill.go",
            usage: "package shop\nvar total = Limit * Rate\n",
            names: "Limit Rate",
        },
        Case {
            path: "Prices.swift",
            before: "public let limit = 1\npublic var rate = 2\npublic typealias Amount = Int\n",
            after: "public let price = 1\npublic var ratio = 2\npublic typealias Money = Int\n",
            client: "Bill.swift",
            usage: "let total: Amount = limit * rate\n",
            names: "limit rate Amount",
        },
        Case {
            path: "Prices.kt",
            before: "package shop\nconst val LIMIT = 1\nval rate = 2\ntypealias Amount = Int\n",
            after: "package shop\nconst val PRICE = 1\nval ratio = 2\ntypealias Money = Int\n",
            client: "Bill.kt",
            usage: "package shop\nval total: Amount = LIMIT * rate\n",
            names: "LIMIT rate Amount",
        },
        Case {
            path: "prices.php",
            before: "<?php\nconst LIMIT = 1;\n",
            after: "<?php\nconst PRICE = 1;\n",
            client: "bill.php",
            usage: "<?php\nrequire_once 'prices.php';\necho LIMIT;\n",
            names: "LIMIT",
        },
        Case {
            path: "prices.h",
            before: "#ifndef PRICES_H\n#define PRICES_H\n#define LIMIT 1\n#define MAX(a,b) ((a)>(b)?(a):(b))\ntypedef int Amount;\nextern int rate;\n#endif\n",
            after: "#ifndef PRICES_H\n#define PRICES_H\n#define PRICE 1\n#define BIG(a,b) ((a)>(b)?(a):(b))\ntypedef int Money;\nextern int ratio;\n#endif\n",
            client: "bill.c",
            usage: "#include \"prices.h\"\nint main(void) { Amount sum = MAX(LIMIT, rate); return sum; }\n",
            names: "LIMIT MAX Amount rate",
        },
        Case {
            path: "cost.hpp",
            before: "#define CAP 9\nusing Cost = int;\ntypedef int Units;\nconstexpr int base = 1;\n",
            after: "#define TOP 9\nusing Fee = int;\ntypedef int Count;\nconstexpr int start = 1;\n",
            client: "cost.cpp",
            usage: "#include \"cost.hpp\"\nCost total = Units(CAP) * base;\n",
            names: "CAP Cost Units base",
        },
        Case {
            path: "Prices.cs",
            before: "namespace Shop;\npublic delegate int Compute(int n);\n",
            after: "namespace Shop;\npublic delegate int Evaluate(int n);\n",
            client: "Bill.cs",
            usage: "namespace Shop;\nclass Bill { Compute cost; }\n",
            names: "Compute",
        },
        Case {
            path: "lib.rs",
            before: "#[macro_export]\nmacro_rules! price { () => { 1 }; }\n",
            after: "#[macro_export]\nmacro_rules! fee { () => { 1 }; }\n",
            client: "main.rs",
            usage: "fn main() { let _ = shop::price!(); }\n",
            names: "price",
        },
        Case {
            path: "Survey.java",
            before: "package shop;\n@interface Survey { int level(); }\n",
            after: "package shop;\n@interface Poll { int level(); }\n",
            client: "Bill.java",
            usage: "package shop;\n@Survey(level = 1) class Bill {}\n",
            names: "Survey",
        },
    ];
    let repo = fixture(&cases);
    check(&repo, &cases, "rm");
    for case in &cases {
        let mut fixed = case.usage.to_owned();
        for name in case.names.split_whitespace() {
            let new = match name {
                "LIMIT" => "PRICE",
                "Limit" => "Price",
                "limit" => "price",
                "rate" => "ratio",
                "Rate" => "Ratio",
                "Amount" => "Money",
                "MAX" => "BIG",
                "CAP" => "TOP",
                "Cost" => "Fee",
                "Units" => "Count",
                "base" => "start",
                "Compute" => "Evaluate",
                "price" => "fee",
                "Survey" => "Poll",
                _ => unreachable!(),
            };
            fixed = fixed.replace(name, new);
        }
        repo.write(case.client, fixed);
    }
    let ctx = repo.run_json("context", &["--git"]);
    assert!(
        ctx["changes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|file| file["impacted_callers"]
                .as_array()
                .is_none_or(Vec::is_empty)),
        "{ctx}"
    );
    let hook = hook_output(&repo);
    assert!(hook.status.success(), "{hook:?}");
}

#[test]
fn written_types_aliases_and_macro_patterns_are_contracts() {
    let cases = [
        Case {
            path: "cost.go",
            before: "package shop\nconst Limit int = 2\ntype Cost = int\n",
            after: "package shop\nconst Limit string = \"2\"\ntype Cost = string\n",
            client: "use.go",
            usage: "package shop\nvar out Cost = Limit + 1\n",
            names: "Limit Cost",
        },
        Case {
            path: "Cost.swift",
            before: "public let fee: Int = 1\npublic typealias Cost = Int\n",
            after: "public let fee: String = \"1\"\npublic typealias Cost = String\n",
            client: "Use.swift",
            usage: "let total: Cost = fee + 1\n",
            names: "fee Cost",
        },
        Case {
            path: "Cost.kt",
            before: "package shop\ntypealias Cost = Int\n",
            after: "package shop\ntypealias Cost = String\n",
            client: "Use.kt",
            usage: "package shop\nval total: Cost = 1\n",
            names: "Cost",
        },
        Case {
            path: "cost.h",
            before: "#define SCALE(a,b) ((a)*(b))\ntypedef int Cost;\n",
            after: "#define SCALE(a) (a)\ntypedef struct Ticket Cost;\n",
            client: "use.c",
            usage: "#include \"cost.h\"\nint main(void) { Cost a = 2; return SCALE(a,3); }\n",
            names: "SCALE Cost",
        },
        Case {
            path: "fees.hpp",
            before: "constexpr int fee = 2;\nusing Amount = int;\n",
            after: "constexpr const char *fee = \"x\";\nusing Amount = const char *;\n",
            client: "use.cpp",
            usage: "#include \"fees.hpp\"\nAmount a = fee * 3;\n",
            names: "fee Amount",
        },
        Case {
            path: "lib.rs",
            before: "#[macro_export]\nmacro_rules! sum { ($a:expr, $b:expr) => { $a + $b }; }\n",
            after: "#[macro_export]\nmacro_rules! sum { ($a:expr) => { $a }; }\n",
            client: "main.rs",
            usage: "fn main() { let _ = shop::sum!(1, 2); }\n",
            names: "sum",
        },
        Case {
            path: "amount.ts",
            before: "export type Cost = number;\n",
            after: "export type Cost = string;\n",
            client: "use.ts",
            usage: "import type { Cost } from './amount';\nconst sum: Cost = 3;\n",
            names: "Cost",
        },
    ];
    check(&fixture(&cases), &cases, "mod");
}

#[test]
fn java_annotation_keys_belong_to_their_annotation() {
    let cases = [Case {
        path: "Weight.java",
        before: "package shop;\npublic @interface Weight { int grams(); }\n",
        after: "package shop;\npublic @interface Weight { int pounds(); }\n",
        client: "Report.java",
        usage: "package shop;\n@Weight(grams = 2) class Report {}\n",
        names: "grams",
    }];
    check(&fixture(&cases), &cases, "rm");
}

#[test]
fn value_edits_and_unrelated_declarations_are_not_contract_changes() {
    let cases = [
        Case {
            path: "lib.rs",
            before: "#[macro_export]\nmacro_rules! f { ($v:expr) => { $v + 1 }; }\n",
            after: "#[macro_export]\nmacro_rules! f { ($v:expr) => { $v + 2 }; }\n",
            client: "main.rs",
            usage: "fn main() { let _ = shop::f!(1); }\n",
            names: "f",
        },
        Case {
            path: "prices.h",
            before: "#define FEE(x) (x+1)\ntypedef int Cost;\n",
            after: "#define FEE(x) (x+2)\ntypedef   int Cost;\n",
            client: "use.c",
            usage: "#include \"prices.h\"\nCost n = FEE(0);\n",
            names: "FEE Cost",
        },
        Case {
            path: "rates.go",
            before: "package shop\nconst Limit int = 7\n",
            after: "package shop\nconst Limit int = 8\n",
            client: "use.go",
            usage: "package shop\nvar n = Limit\n",
            names: "Limit",
        },
        Case {
            path: "prices.py",
            before: "VERSION = 1\nlogger = None\n",
            after: "RELEASE = 1\nlog = None\n",
            client: "other.py",
            usage: "VERSION = 2\nlogger = None\nprint(VERSION, logger)\n",
            names: "VERSION logger",
        },
        Case {
            path: "cost.cpp",
            before: "constexpr int limit = 1;\n",
            after: "constexpr int price = 1;\n",
            client: "use.cpp",
            usage: "constexpr int limit = 2;\nint total = limit;\n",
            names: "limit",
        },
    ];
    let repo = fixture(&cases);
    let hook = hook_output(&repo);
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );
}

#[test]
fn ignore_local_parameters_and_different_import_targets() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.create_dir_all("shop");
    repo.create_dir_all("cart");
    repo.write("cart/header.h", "#define VALUES 2\n");
    let sources = [
        (
            "a.py",
            "PRICE = 2\n",
            "b.py",
            "import a\nfrom unrelated import PRICE\nprint(PRICE)\n",
            "PRICE",
        ),
        (
            "lib.go",
            "package shop\nconst Limit = 2\n",
            "app.go",
            "package shop\nfunc sum(Limit int) int { return Limit + 1 }\n",
            "Limit",
        ),
        (
            "cost.hpp",
            "constexpr int CAmount = 2;\n",
            "app.cpp",
            "#include \"cost.hpp\"\nint calc(int CAmount) { return CAmount; }\n",
            "CAmount",
        ),
        (
            "shop/header.h",
            "#define VALUES 1\n",
            "cart/app.c",
            "#include \"header.h\"\nint x = VALUES;\n",
            "VALUES",
        ),
        (
            "demo.kt",
            "package demo\nval rate = 1\n",
            "use.kt",
            "package demo\nfun pay(rate: Int) = rate + 1\n",
            "rate",
        ),
        (
            "shop.swift",
            "public var fee: Int = 2\n",
            "bill.swift",
            "func calc(_ fee: Int) -> Int { return fee + 1 }\n",
            "fee",
        ),
        (
            "Weight.java",
            "package shop;\npublic @interface Weight { int grams(); }\n",
            "Client.java",
            "package shop;\nclass Client { int cost(Other a) { return a.grams(); } }\n",
            "grams",
        ),
    ];
    for (file, src, client, usage, _) in sources {
        repo.write(file, src);
        repo.write(client, usage);
    }
    repo.commit_all("initial");
    for (file, src, _, _, name) in sources {
        repo.write(file, src.replace(name, "Replacement"));
    }
    let ctx = repo.run_json("context", &["--git"]);
    assert!(
        ctx["changes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|file| file["impacted_callers"]
                .as_array()
                .is_none_or(Vec::is_empty)),
        "{ctx}"
    );
    let hook = hook_output(&repo);
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );
}

#[test]
fn php_reads_relative_to_the_script_after_deleting_a_file() {
    let cases = [Case {
        path: "config.php",
        before: "<?php const BASE_FEE = 7;\n",
        after: "",
        client: "use.php",
        usage: "<?php require_once __DIR__ . '/config.php';\necho BASE_FEE;\n",
        names: "BASE_FEE",
    }];
    let repo = fixture(&cases);
    repo.remove_file("config.php");
    check(&repo, &cases, "rm");
}

#[test]
fn python_destructuring_rename_removes_the_public_binding() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write(
        "prices.py",
        "plain = 0\n(first, (second, _last)) = (1, (2, 3))\n",
    );
    repo.write(
        "client.py",
        "from prices import plain, second\nprint(plain, second)\n",
    );
    repo.commit_all("initial");
    repo.write(
        "prices.py",
        "base = 0\n(first, (next_price, _last)) = (1, (2, 3))\n",
    );

    let review = repo.run_json("review", &["--git"]);
    let mut removed: Vec<_> = review["api_changes"]["removed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap())
        .collect();
    removed.sort_unstable();
    assert_eq!(removed, ["plain", "second"], "{review}");
}

fn assert_destructuring_symbols(path: &str, source: &str, expected: &[&str]) {
    let repo = TestRepo::new();
    repo.write(path, source);
    let out = cargo_bin()
        .args(["symbols", "--no-cache", "--path"])
        .arg(repo.path(path))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    let actual: Vec<_> = json["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            format!(
                "{}:{}",
                s["name"].as_str().unwrap(),
                s["kind"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(actual, expected, "{json}");
}

#[test]
fn python_destructuring_only_lists_assignment_targets() {
    assert_destructuring_symbols(
        "prices.py",
        "plain = seed\na, b = pair\n(first, (second, _last), [head, *rest], obj.prop, arr[idx]) = values\n",
        &[
            "plain:var",
            "a:var",
            "b:var",
            "first:var",
            "second:var",
            "_last:var",
            "head:var",
            "rest:var",
        ],
    );
}

#[test]
fn swift_destructuring_skips_types_and_wildcards() {
    assert_destructuring_symbols(
        "Prices.swift",
        "let plain = seed\npublic let (first, (_, second)): (Int, (Int, Int)) = values\nvar (key: third, value: fourth) = pair\n",
        &[
            "plain:const",
            "first:const",
            "second:const",
            "third:var",
            "fourth:var",
        ],
    );
}

#[test]
fn kotlin_destructuring_skips_types_and_wildcards() {
    assert_destructuring_symbols(
        "Prices.kt",
        "val plain = seed\nval (first: First, _, second) = values\n",
        &["plain:var", "first:var", "second:var"],
    );
}

#[test]
fn list_only_file_bindings_not_locals_or_include_guards() {
    let repo = TestRepo::new();
    for (path, src, names) in [
        (
            "s.py",
            "x, y = 1, 2\ndef run():\n    local = 1\n",
            "x:var y:var",
        ),
        ("s.rb", "X = 1\ndef run\n  local = 1\nend\n", "X:const"),
        (
            "s.go",
            "package shop\nconst (\n A = iota\n B\n)\nvar X, Y int\nfunc run() { var local int }\n",
            "A:const B:const X:var Y:var",
        ),
        (
            "s.swift",
            "public let x = 1\npublic var y = 2\npublic typealias Price = Int\nfunc run() { let local = 1 }\n",
            "x:const y:var Price:type",
        ),
        (
            "s.kt",
            "const val X = 1\nval y = 2\ntypealias Price = Int\nfun run() { val local = 1 }\n",
            "X:const y:var Price:type",
        ),
        (
            "s.php",
            "<?php const X = 1; class A { const local = 1; }\n",
            "X:const",
        ),
        (
            "s.h",
            "#ifndef GUARD\n#define GUARD\n#define X 1\n#define Y(a) (a)\ntypedef int Price;\nextern int total;\n#endif\n",
            "X:macro Y:macro Price:type total:var",
        ),
        (
            "s.hpp",
            "using Price = int;\nconstexpr int X = 2;\nvoid run() { constexpr int local = 1; }\n",
            "Price:type X:const",
        ),
        (
            "s.cs",
            "namespace Shop { public delegate int Rate(int x); }\n",
            "Rate:type",
        ),
        (
            "s.rs",
            "#[macro_export]\nmacro_rules! rate { () => { 1 }; }\n",
            "rate:macro",
        ),
        (
            "s.java",
            "public @interface Rate { int level(); }\n",
            "Rate:iface level:fn",
        ),
    ] {
        repo.write(path, src);
        let out = cargo_bin()
            .args(["symbols", "--no-cache", "--path"])
            .arg(repo.path(path))
            .output()
            .unwrap();
        let json: Value = serde_json::from_slice(&out.stdout).unwrap();
        let items = json["symbols"].as_array().unwrap();
        for pair in names.split_whitespace() {
            let (name, kind) = pair.split_once(':').unwrap();
            assert_eq!(
                items
                    .iter()
                    .filter(|s| s["name"] == name && s["kind"] == kind)
                    .count(),
                1,
                "{pair}: {json}"
            );
        }
        assert!(
            !items
                .iter()
                .any(|s| s["name"] == "local" || s["name"] == "GUARD"),
            "{json}"
        );
    }
}
