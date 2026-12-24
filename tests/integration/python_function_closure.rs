//! Python の関数の引数を変えて呼び出しも直したとき、同名の別の定義と参照を区別する。

use super::support::*;

/// 変更前と変更後を書いたファイル。
type File = (&'static str, &'static str, &'static str);

/// 1 つの関数の変更と、その周りのファイル。場合ごとに別のディレクトリへ置き、`total` を別の名前へ
/// 置き換えるので、1 つの差分で全部の場合を確かめられる。
struct Case {
    label: &'static str,
    files: Vec<File>,
}

const fn unchanged(path: &'static str, source: &'static str) -> File {
    (path, source, source)
}

/// 引数を足し、ただ 1 つの呼び出しも直した関数。
const INVOICE: File = (
    "invoice.py",
    "def total(prices):\n    return sum(prices)\n\n\ndef main():\n    return total([1])\n",
    "def total(prices, tax):\n    return sum(prices) + tax\n\n\ndef main():\n    return total([1], 2)\n",
);
/// 引数を足しただけで、呼び出しの無い関数。
const INVOICE_WITHOUT_CALLS: File = (
    "invoice.py",
    "def total(prices):\n    return sum(prices)\n",
    "def total(prices, tax):\n    return sum(prices) + tax\n",
);
const PACKAGE: File = unchanged("__init__.py", "");
/// 同名の別の関数を定義して呼ぶファイル。
const RECEIPT: File = unchanged(
    "receipt.py",
    "def total(lines):\n    return len(lines)\n\n\ndef summary(lines):\n    return total(lines)\n",
);
/// 同名の別の関数を定義するだけのファイル。
const RECEIPT_DEFINITION: File =
    unchanged("receipt.py", "def total(lines):\n    return len(lines)\n");

/// 場合ごとの関数の名前。
fn name(index: usize) -> String {
    format!("total_{index:02}")
}

/// 場合ごとのファイルのパス。
fn path(index: usize, file: &str) -> String {
    format!("case{index:02}/{file}")
}

/// 全部の場合の変更前をコミットし、変更後を作業ツリーに置く。
fn repo(cases: &[Case]) -> TestRepo {
    let repo = TestRepo::new();
    let write = |after: bool| {
        for (index, case) in cases.iter().enumerate() {
            repo.create_dir_all(path(index, ""));
            for (file, old, new) in &case.files {
                let source = if after { new } else { old };
                repo.write(path(index, file), source.replace("total", &name(index)));
            }
        }
    };
    write(false);
    repo.init_git();
    repo.commit_all("before");
    write(true);
    repo
}

fn review(repo: &TestRepo, staged: bool) -> serde_json::Value {
    let args: &[&str] = if staged {
        &["--git", "--staged"]
    } else {
        &["--git"]
    };
    repo.run_json("review", args)
}

/// 終了コードと hook の JSON。
fn hook(repo: &TestRepo, staged: bool) -> (Option<i32>, serde_json::Value) {
    let mut command = cargo_bin();
    command
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root());
    if staged {
        command.arg("--staged");
    }
    let output = command.output().unwrap();
    let json = serde_json::from_slice(&output.stderr)
        .unwrap_or_else(|error| panic!("invalid hook JSON: {error}: {output:?}"));
    (output.status.code(), json)
}

/// 変えた関数の分類が `expected` と違う場合の説明。
fn misclassified(review: &serde_json::Value, cases: &[Case], expected: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let (file, name) = (path(index, "invoice.py"), name(index));
        let actual: Vec<_> = ["modified", "modified_closed_in_diff"]
            .into_iter()
            .filter(|category| {
                review["api_changes"][category]
                    .as_array()
                    .is_some_and(|changes| {
                        changes
                            .iter()
                            .any(|change| change["file"] == file && change["name"] == name)
                    })
            })
            .collect();
        // ほかのファイルに同じ名前が無ければ、ファイルの中だけの変更として載らない。
        let expected: &[&str] = if case.files.len() == 1 {
            &[]
        } else {
            &[expected]
        };
        if actual != expected {
            found.push(format!("{} ({name}): {actual:?}", case.label));
        }
    }
    found
}

/// 別の定義とその呼び出し、関数のローカルの名前、外部モジュールの属性、ほかの言語の同名の識別子は、
/// 変えた関数の呼び出しではない。変えた関数の呼び出しを同じ差分で直していれば閉じる。
#[test]
fn python_function_changes_close_beside_same_named_definitions() {
    let cases = [
        Case {
            label: "no other file",
            files: vec![INVOICE],
        },
        Case {
            label: "defined and called in another file",
            files: vec![INVOICE, RECEIPT],
        },
        Case {
            label: "only defined in another file",
            files: vec![INVOICE, RECEIPT_DEFINITION],
        },
        Case {
            label: "Rust function",
            files: vec![
                INVOICE,
                unchanged(
                    "ledger.rs",
                    "fn total(x: u32) -> u32 {\n    x\n}\n\nfn main() {\n    total(1);\n}\n",
                ),
            ],
        },
        Case {
            label: "Rust method",
            files: vec![
                INVOICE,
                unchanged(
                    "ledger.rs",
                    "struct Ledger;\n\nimpl Ledger {\n    fn total(&self) -> u32 {\n        1\n    }\n}\n\nfn main() {\n    let ledger = Ledger;\n    ledger.total();\n}\n",
                ),
            ],
        },
        Case {
            label: "local variable",
            files: vec![
                INVOICE,
                unchanged(
                    "report.py",
                    "def summary(lines):\n    total = len(lines)\n    return total\n",
                ),
            ],
        },
        Case {
            label: "parameter",
            files: vec![
                INVOICE,
                unchanged("report.py", "def summary(total):\n    return total(1)\n"),
            ],
        },
        Case {
            label: "relative import of another function",
            files: vec![
                PACKAGE,
                INVOICE,
                RECEIPT_DEFINITION,
                unchanged(
                    "report.py",
                    "from .receipt import total\n\n\ndef summary(lines):\n    return total(lines)\n",
                ),
            ],
        },
        Case {
            label: "nested function",
            files: vec![
                INVOICE,
                unchanged(
                    "report.py",
                    "def summary(lines):\n    def total(line):\n        return line\n\n    return [total(line) for line in lines]\n",
                ),
            ],
        },
        Case {
            label: "external module attribute",
            files: vec![
                INVOICE,
                RECEIPT,
                unchanged(
                    "report.py",
                    "import numpy\n\n\ndef summary(lines):\n    return numpy.total(lines)\n",
                ),
            ],
        },
        Case {
            label: "name imported from an external module",
            files: vec![
                INVOICE,
                unchanged(
                    "report.py",
                    "from subprocess import total\n\n\ndef summary(lines):\n    return total(lines)\n",
                ),
            ],
        },
        Case {
            label: "external function passed as a value",
            files: vec![
                INVOICE,
                unchanged(
                    "report.py",
                    "import os\n\n\ndef summary(lines):\n    return list(map(os.path.total, lines))\n",
                ),
            ],
        },
        Case {
            label: "attribute of an external object",
            files: vec![
                INVOICE,
                unchanged(
                    "report.py",
                    "from flask import current_app\n\n\ndef summary(lines):\n    return current_app.total(lines)\n",
                ),
            ],
        },
        Case {
            label: "JavaScript member",
            files: vec![
                INVOICE,
                unchanged(
                    "view.js",
                    "export function summary(cart) {\n  return cart.total(1);\n}\n",
                ),
            ],
        },
        Case {
            label: "JavaScript aliased import",
            files: vec![
                INVOICE,
                unchanged(
                    "cart.js",
                    "export function total(cart) {\n  return cart.length;\n}\n",
                ),
                unchanged(
                    "view.js",
                    "import { total as count } from \"./cart.js\";\n\nexport const summary = (cart) => count(cart);\n",
                ),
            ],
        },
        // 変えた関数の呼び出しは、宣言より前のメソッドの中にも書ける。
        Case {
            label: "called from a method above the definition",
            files: vec![
                (
                    "invoice.py",
                    "class Invoice:\n    def amount(self):\n        return total(self.prices)\n\n\ndef total(prices):\n    return sum(prices)\n",
                    "class Invoice:\n    def amount(self):\n        return total(self.prices, 2)\n\n\ndef total(prices, tax):\n    return sum(prices) + tax\n",
                ),
                RECEIPT,
            ],
        },
        Case {
            label: "called through a relative import",
            files: vec![
                PACKAGE,
                INVOICE_WITHOUT_CALLS,
                RECEIPT,
                (
                    "report.py",
                    "from .invoice import total\n\n\ndef report(lines):\n    return total(lines)\n",
                    "from .invoice import total\n\n\ndef report(lines):\n    return total(lines, 2)\n",
                ),
            ],
        },
    ];
    let repo = repo(&cases);
    for staged in [false, true] {
        if staged {
            repo.stage_all();
        }
        let review = review(&repo, staged);
        assert_eq!(
            misclassified(&review, &cases, "modified_closed_in_diff"),
            Vec::<String>::new(),
            "staged={staged}: {}",
            review["api_changes"]
        );
        let (code, json) = hook(&repo, staged);
        assert_eq!(code, Some(0), "staged={staged}: {json}");
        assert_eq!(json["blocking_categories"], serde_json::json!([]), "{json}");
    }
}

/// 変えた関数の呼び出しかもしれない参照が残るか、直した呼び出しが変えた関数のものと分からなければ
/// 閉じない。
#[test]
fn python_function_changes_stay_blocking_without_proof() {
    let cases = [
        Case {
            label: "stale caller beside unrelated calls",
            files: vec![
                INVOICE,
                RECEIPT,
                unchanged(
                    "report.py",
                    "from invoice import total\n\n\ndef report(lines):\n    return total(lines)\n",
                ),
            ],
        },
        Case {
            label: "stale caller through a relative import",
            files: vec![
                PACKAGE,
                INVOICE,
                RECEIPT,
                unchanged(
                    "report.py",
                    "from .invoice import total\n\n\ndef report(lines):\n    return total(lines)\n",
                ),
            ],
        },
        Case {
            label: "stale caller through a wildcard import",
            files: vec![
                INVOICE,
                RECEIPT,
                unchanged(
                    "report.py",
                    "from invoice import *\n\n\ndef report(lines):\n    return total(lines)\n",
                ),
            ],
        },
        Case {
            label: "stale caller through an aliased import",
            files: vec![
                INVOICE,
                RECEIPT,
                unchanged(
                    "report.py",
                    "from invoice import total as amount\n\n\ndef report(lines):\n    return amount(lines)\n",
                ),
            ],
        },
        // 同じファイルの関数を呼ぶ位置でも、変えた関数のファイルなら変えた関数の呼び出し。
        Case {
            label: "stale caller in a method of the same file",
            files: vec![
                (
                    "invoice.py",
                    "def total(prices):\n    return sum(prices)\n\n\ndef main():\n    return total([1])\n\n\nclass Invoice:\n    def amount(self):\n        return total(self.prices)\n",
                    "def total(prices, tax):\n    return sum(prices) + tax\n\n\ndef main():\n    return total([1], 2)\n\n\nclass Invoice:\n    def amount(self):\n        return total(self.prices)\n",
                ),
                RECEIPT,
            ],
        },
        Case {
            label: "unknown receiver",
            files: vec![
                INVOICE,
                unchanged(
                    "report.py",
                    "def report(backend, lines):\n    return backend.total(lines)\n",
                ),
            ],
        },
        Case {
            label: "attribute replacement",
            files: vec![
                INVOICE,
                RECEIPT,
                unchanged(
                    "report.py",
                    "import invoice\n\n\ndef report(fake):\n    invoice.total = fake\n",
                ),
            ],
        },
        Case {
            label: "Rust function exposed to Python",
            files: vec![
                INVOICE,
                unchanged(
                    "ledger.rs",
                    "use pyo3::prelude::*;\n\n#[pyfunction]\nfn total(x: u32) -> u32 {\n    x\n}\n",
                ),
            ],
        },
        Case {
            label: "type stub",
            files: vec![
                INVOICE,
                unchanged("receipt.pyi", "def total(lines: list) -> int: ...\n"),
            ],
        },
        Case {
            label: "only a call of another definition was updated",
            files: vec![
                INVOICE_WITHOUT_CALLS,
                (
                    "receipt.py",
                    "def total(lines):\n    return len(lines)\n\n\ndef summary(lines):\n    return total(lines)\n",
                    "def total(lines, tax):\n    return len(lines) + tax\n\n\ndef summary(lines):\n    return total(lines, 2)\n",
                ),
            ],
        },
        Case {
            label: "only an undecided call was updated",
            files: vec![
                INVOICE_WITHOUT_CALLS,
                RECEIPT,
                (
                    "report.py",
                    "def report(backend, lines):\n    return backend.total(lines)\n",
                    "def report(backend, lines):\n    return backend.total(lines, 2)\n",
                ),
            ],
        },
        Case {
            label: "only its own recursion was updated",
            files: vec![
                (
                    "invoice.py",
                    "def total(prices):\n    return total(prices[1:]) if prices else 0\n",
                    "def total(prices, tax):\n    return total(prices[1:], tax) if prices else 0\n",
                ),
                RECEIPT,
            ],
        },
        Case {
            label: "updated call does not fit the new signature",
            files: vec![
                (
                    "invoice.py",
                    "def total(prices):\n    return sum(prices)\n\n\ndef main():\n    return total([1])\n",
                    "def total(prices, tax):\n    return sum(prices) + tax\n\n\ndef main():\n    return total([2])\n",
                ),
                RECEIPT,
            ],
        },
    ];
    let repo = repo(&cases);
    for staged in [false, true] {
        if staged {
            repo.stage_all();
        }
        let review = review(&repo, staged);
        assert_eq!(
            misclassified(&review, &cases, "modified"),
            Vec::<String>::new(),
            "staged={staged}: {}",
            review["api_changes"]
        );
        let (code, json) = hook(&repo, staged);
        assert_eq!(code, Some(1), "staged={staged}: {json}");
        // 本当の呼び出しだけが影響に残り、同名の別の関数の呼び出しは混ざらない。
        assert_eq!(
            impacted_paths(&json, &path(0, "invoice.py")),
            [path(0, "report.py")],
            "staged={staged}: {json}"
        );
        assert_eq!(
            json["blocking_categories"],
            serde_json::json!(["impacts", "api.mod"]),
            "{json}"
        );
    }
}

/// 関数を取り込まないファイルの変数と、呼び出しの引数の名前は、変えた関数の呼び出しではない (Issue #842)。
#[test]
fn python_function_changes_close_beside_variables_and_argument_names() {
    let cases = [
        (
            "argument name",
            "def show(render, n):\n    return render(total=n)\n",
        ),
        ("variable", "total = 0\n\n\ndef show():\n    return total\n"),
        ("loop variable", "for total in values:\n    print(total)\n"),
        ("class attribute", "class Row:\n    total = 0\n"),
        (
            "dataclass field",
            "from dataclasses import dataclass\n\n\n@dataclass\nclass Row:\n    total: int\n",
        ),
    ]
    .map(|(label, source)| Case {
        label,
        files: vec![INVOICE, unchanged("report.py", source)],
    });
    let repo = repo(&cases);
    for staged in [false, true] {
        if staged {
            repo.stage_all();
        }
        let review = review(&repo, staged);
        assert_eq!(
            misclassified(&review, &cases, "modified_closed_in_diff"),
            Vec::<String>::new(),
            "staged={staged}: {}",
            review["api_changes"]
        );
        let (code, json) = hook(&repo, staged);
        assert_eq!(code, Some(0), "staged={staged}: {json}");
    }
}

/// 変数が変えた関数でありうるファイルと、変えたファイルの中の名前は、今までどおり閉じる証拠に数えない。
#[test]
fn python_function_changes_stay_blocking_beside_variables_that_may_hold_the_function() {
    let mut cases = vec![
        ("wildcard import", "from invoice import *\n\ntotal = 0\n"),
        (
            "function passed as an argument",
            "from invoice import total\n\nrender(total=total)\n",
        ),
        (
            "function assigned to a variable",
            "import invoice\n\ntotal = invoice.total\nregister(total)\n",
        ),
        ("unbound name", "register(total)\n"),
        ("syntax error", "total = 0\n\n\ndef broken(\n"),
    ]
    .into_iter()
    .map(|(label, source)| Case {
        label,
        files: vec![INVOICE, unchanged("report.py", source)],
    })
    .collect::<Vec<_>>();
    cases.push(Case {
        label: "class attribute in the changed file",
        files: vec![
            (
                "invoice.py",
                "def total(prices):\n    return sum(prices)\n\n\ndef main():\n    return total([1])\n\n\nclass Row:\n    total = 0\n",
                "def total(prices, tax):\n    return sum(prices) + tax\n\n\ndef main():\n    return total([1], 2)\n\n\nclass Row:\n    total = 0\n",
            ),
            RECEIPT,
        ],
    });
    let repo = repo(&cases);
    for staged in [false, true] {
        if staged {
            repo.stage_all();
        }
        let review = review(&repo, staged);
        assert_eq!(
            misclassified(&review, &cases, "modified"),
            Vec::<String>::new(),
            "staged={staged}: {}",
            review["api_changes"]
        );
    }
}

/// hook の `impacts` のうち、`source` の変更の影響を受けるファイル。
fn impacted_paths(json: &serde_json::Value, source: &str) -> Vec<String> {
    json["impacts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|impact| impact["src"] == source)
        .flat_map(|impact| impact["refs"].as_array().unwrap())
        .map(|reference| reference["p"].as_str().unwrap().to_owned())
        .collect()
}

/// 絶対 import で取り込んだ呼び出しも、モジュール名で読まれうるファイルが 1 つなら帰属が分かる。場合ごとに
/// リポジトリを分け、ほかの場合のファイルを候補に入れない。
#[test]
fn python_function_closure_attributes_calls_through_absolute_imports() {
    const FUNCTION_STALE: &str =
        "from invoice import total\n\n\ndef report(lines):\n    return total(lines)\n";
    const FUNCTION_UPDATED: &str =
        "from invoice import total\n\n\ndef report(lines):\n    return total(lines, 2)\n";
    const MODULE_STALE: &str =
        "import invoice\n\n\ndef report(lines):\n    return invoice.total(lines)\n";
    const MODULE_UPDATED: &str =
        "import invoice\n\n\ndef report(lines):\n    return invoice.total(lines, 2)\n";
    const OTHER_MODULE: File = unchanged(
        "summary.py",
        "import receipt\n\n\ndef summary(lines):\n    return receipt.total(lines)\n",
    );
    for (label, files, closed) in [
        (
            "updated call of an imported function",
            vec![
                INVOICE_WITHOUT_CALLS,
                RECEIPT,
                ("report.py", FUNCTION_STALE, FUNCTION_UPDATED),
            ],
            true,
        ),
        (
            "updated call through a module",
            vec![
                INVOICE_WITHOUT_CALLS,
                RECEIPT,
                OTHER_MODULE,
                ("report.py", MODULE_STALE, MODULE_UPDATED),
            ],
            true,
        ),
        (
            "stale call of an imported function",
            vec![
                INVOICE,
                RECEIPT,
                OTHER_MODULE,
                unchanged("report.py", FUNCTION_STALE),
            ],
            false,
        ),
        (
            "stale call through a module",
            vec![
                INVOICE,
                RECEIPT,
                OTHER_MODULE,
                unchanged("report.py", MODULE_STALE),
            ],
            false,
        ),
    ] {
        let cases = [Case { label, files }];
        let repo = repo(&cases);
        for staged in [false, true] {
            if staged {
                repo.stage_all();
            }
            let category = if closed {
                "modified_closed_in_diff"
            } else {
                "modified"
            };
            let review = review(&repo, staged);
            assert_eq!(
                misclassified(&review, &cases, category),
                Vec::<String>::new(),
                "staged={staged}: {}",
                review["api_changes"]
            );
            let (code, json) = hook(&repo, staged);
            assert_eq!(code, Some(i32::from(!closed)), "{label}: {json}");
        }
    }
}

/// 呼び出す側から見えないフォルダのモジュールも、`sys.path` しだいで読まれる。外部のモジュールとみなして
/// 閉じない。
#[test]
fn python_function_closure_keeps_calls_of_modules_in_other_directories() {
    let repo = TestRepo::new();
    repo.create_dir_all("tools");
    repo.create_dir_all("jobs");
    let rates = |parameters: &str, arguments: &str| {
        format!(
            "def convert({parameters}):\n    return amount\n\n\ndef main():\n    return convert({arguments})\n"
        )
    };
    repo.write("tools/rates.py", rates("amount", "1"));
    repo.write(
        "jobs/daily.py",
        "import rates\n\n\ndef report(amount):\n    return rates.convert(amount)\n",
    );
    repo.write("jobs/weekly.py", "def convert(week):\n    return week\n");
    repo.init_git();
    repo.commit_all("before");
    repo.write("tools/rates.py", rates("amount, percent", "1, 2"));
    for staged in [false, true] {
        if staged {
            repo.stage_all();
        }
        let review = review(&repo, staged);
        assert_eq!(
            review["api_changes"]["modified"][0]["name"], "convert",
            "staged={staged}: {}",
            review["api_changes"]
        );
        let (code, json) = hook(&repo, staged);
        assert_eq!(code, Some(1), "staged={staged}: {json}");
        assert_eq!(
            impacted_paths(&json, "tools/rates.py"),
            ["jobs/daily.py"],
            "staged={staged}: {json}"
        );
    }
}

/// staged は index の内容だけで判定し、作業ツリーで直した呼び出しも戻した呼び出しも見ない。
#[test]
fn python_function_closure_reads_the_staged_sources() {
    const STALE: &str =
        "from .invoice import total\n\n\ndef report(lines):\n    return total(lines)\n";
    const UPDATED: &str =
        "from .invoice import total\n\n\ndef report(lines):\n    return total(lines, 2)\n";
    let cases = [Case {
        label: "relative import",
        files: vec![PACKAGE, INVOICE, RECEIPT, ("report.py", STALE, UPDATED)],
    }];
    let repo = repo(&cases);
    let report = path(0, "report.py");
    for (index, worktree, closed_in_index) in [(UPDATED, STALE, true), (STALE, UPDATED, false)] {
        repo.write(&report, index.replace("total", &name(0)));
        repo.stage_all();
        repo.write(&report, worktree.replace("total", &name(0)));
        for staged in [true, false] {
            let closed = staged == closed_in_index;
            let category = if closed {
                "modified_closed_in_diff"
            } else {
                "modified"
            };
            let review = review(&repo, staged);
            assert_eq!(
                misclassified(&review, &cases, category),
                Vec::<String>::new(),
                "staged={staged}: {}",
                review["api_changes"]
            );
            let (code, json) = hook(&repo, staged);
            assert_eq!(code, Some(i32::from(!closed)), "staged={staged}: {json}");
        }
    }
}
