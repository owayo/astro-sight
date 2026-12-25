//! 関数を別名で import しているファイルの呼び出しも、同じ差分で全部直せば `api.mod_closed` に閉じる (Issue #869)。

use super::support::*;

/// 引数を足した関数のファイル (経路、変更前、変更後)。
type Changed = (&'static str, &'static str, &'static str);
/// 関数を使うファイル (経路、内容)。変更前と変更後は [`fill`] で作る。
type User = (&'static str, &'static str);

/// 1 つの関数の変更と、その利用。場合ごとに別のディレクトリへ置き、関数の名前 `total` と別名 `amount` に番号を
/// 付けるので、1 つの差分で全部の場合を確かめられる。
struct Case {
    label: &'static str,
    changed: Changed,
    users: Vec<User>,
}

fn case(label: &'static str, changed: Changed, users: &[User]) -> Case {
    Case {
        label,
        changed,
        users: users.to_vec(),
    }
}

const PYTHON: Changed = (
    "rates.py",
    "def total(value):\n    return value\n",
    "def total(value, rate):\n    return value * rate\n",
);
/// 別名を付けて呼ぶファイルと、別名なしで呼ぶファイル。
const PYTHON_ALIAS: User = (
    "report.py",
    "from rates import total as amount\n\nprint(amount(ARGS))\n",
);
const PYTHON_PLAIN: User = (
    "plain.py",
    "from rates import total\n\nprint(total(ARGS))\n",
);
const KOTLIN: Changed = (
    "Rates.kt",
    "package rates\n\nfun total(value: Int): Int = value\n",
    "package rates\n\nfun total(value: Int, rate: Int): Int = value * rate\n",
);
const PHP: Changed = (
    "rates.php",
    "<?php\nnamespace Rates;\n\nfunction total($value) {\n    return $value;\n}\n",
    "<?php\nnamespace Rates;\n\nfunction total($value, $rate) {\n    return $value * $rate;\n}\n",
);
const RUST: Changed = (
    "src/rates.rs",
    "pub fn total(value: u32) -> u32 {\n    value\n}\n",
    "pub fn total(value: u32, rate: u32) -> u32 {\n    value * rate\n}\n",
);
const ZIG: Changed = (
    "rates.zig",
    "pub fn total(value: i32) i32 {\n    return value;\n}\n",
    "pub fn total(value: i32, rate: i32) i32 {\n    return value * rate;\n}\n",
);

/// 別名の呼び出しを直す `src/report.rs` を持つ crate。
fn crate_with(label: &'static str, report: &'static str, others: &[User]) -> Case {
    let manifest = "[package]\nname = \"shop\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let mut users = vec![
        ("Cargo.toml", manifest),
        ("src/lib.rs", "pub mod rates;\npub mod report;\n"),
        ("src/report.rs", report),
    ];
    users.extend(others);
    case(label, RUST, &users)
}

/// 直す所を変更前か変更後の内容にし、`total` と `amount` に場合の番号を付ける。
fn fill(source: &str, index: usize, after: bool) -> String {
    let edits = [
        ("ARGS", "1", "1, 2"),
        ("SAME_COUNT", "1", "2"),
        ("EXPECTED", "is None", "== 0"),
        ("PLACE", "rates", "fx"),
    ];
    let edited = edits.iter().fold(source.to_owned(), |text, edit| {
        text.replace(edit.0, if after { edit.2 } else { edit.1 })
    });
    ["total", "amount", "AMOUNT"]
        .iter()
        .fold(edited, |text, name| {
            text.replace(name, &format!("{name}_{index:02}"))
        })
}

/// 全部の場合の変更前をコミットし、変更後を作業ツリーに置く。
fn changed_repo(cases: &[Case]) -> TestRepo {
    let repo = TestRepo::new();
    for after in [false, true] {
        for (index, case) in cases.iter().enumerate() {
            let (path, old, new) = case.changed;
            let definition = (path, if after { new } else { old });
            for (path, source) in case.users.iter().copied().chain([definition]) {
                let path = format!("case{index:02}/{path}");
                repo.create_dir_all(std::path::Path::new(&path).parent().unwrap());
                repo.write(path, fill(source, index, after));
            }
        }
        if !after {
            repo.init_git();
            repo.commit_all("before");
        }
    }
    repo
}

/// `review --hook` の終了コードと JSON。
fn hook(repo: &TestRepo, args: &[&str]) -> (Option<i32>, serde_json::Value) {
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .args(args)
        .output()
        .unwrap();
    let json = serde_json::from_slice(&output.stderr)
        .unwrap_or_else(|error| panic!("invalid hook JSON: {error}: {output:?}"));
    (output.status.code(), json)
}

/// 変えた関数が、どの場合も `api` の `bucket` だけに入る。
fn assert_bucket(hook: &serde_json::Value, cases: &[Case], bucket: &str) {
    let mut misplaced = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let name = format!("total_{index:02}");
        let found: Vec<_> = ["mod", "mod_closed", "mod_compat"]
            .into_iter()
            .filter(|bucket| {
                let changes = hook["api"][bucket].as_array().into_iter().flatten();
                let mut names = changes.map(|change| change["n"].as_str().unwrap());
                names.any(|changed| changed.rsplit('.').next() == Some(&name))
            })
            .collect();
        if found != [bucket] {
            misplaced.push(format!("{} ({name}): {found:?}", case.label));
        }
    }
    assert_eq!(misplaced, Vec::<String>::new(), "expected {bucket}: {hook}");
}

fn assert_closed(cases: &[Case]) {
    let (_, json) = hook(&changed_repo(cases), &[]);
    assert_bucket(&json, cases, "mod_closed");
}

fn assert_blocking(cases: &[Case]) {
    let (code, json) = hook(&changed_repo(cases), &[]);
    assert_bucket(&json, cases, "mod");
    assert_eq!(code, Some(1), "{json}");
}

#[test]
fn updated_calls_through_an_alias_close_in_every_language() {
    let cases = [
        case("Python", PYTHON, &[PYTHON_ALIAS]),
        case(
            "Python, beside a call without an alias",
            PYTHON,
            &[PYTHON_ALIAS, PYTHON_PLAIN],
        ),
        case(
            "Kotlin",
            KOTLIN,
            &[(
                "Report.kt",
                "package report\n\nimport rates.total as amount\n\nfun main() {\n    println(amount(ARGS))\n}\n",
            )],
        ),
        case(
            "PHP",
            PHP,
            &[(
                "report.php",
                "<?php\nuse function Rates\\total as amount;\n\necho amount(ARGS);\n",
            )],
        ),
        crate_with(
            "Rust",
            "use crate::rates::total as amount;\n\npub fn show() -> u32 {\n    amount(ARGS)\n}\n",
            &[],
        ),
        case(
            "Zig",
            ZIG,
            &[(
                "report.zig",
                "const amount = @import(\"rates.zig\").total;\n\npub fn show() i32 {\n    return amount(ARGS);\n}\n",
            )],
        ),
    ];
    let repo = changed_repo(&cases);
    let (code, json) = hook(&repo, &[]);
    assert_bucket(&json, &cases, "mod_closed");
    assert_eq!(code, Some(0), "{json}");
    // 作業ツリーに直す前の呼び出しがあっても、index の内容で決める。
    repo.stage_all();
    let (path, source) = PYTHON_ALIAS;
    repo.write(format!("case00/{path}"), fill(source, 0, false));
    let (code, json) = hook(&repo, &["--staged"]);
    assert_bucket(&json, &cases, "mod_closed");
    assert_eq!(code, Some(0), "{json}");
}

#[test]
fn one_stale_call_through_an_alias_keeps_the_change_blocking() {
    let cases = [
        case(
            "Python",
            PYTHON,
            &[(
                "report.py",
                "from rates import total as amount\n\nprint(amount(ARGS))\nprint(amount(3))\n",
            )],
        ),
        case(
            "Python, only the call without an alias was updated",
            PYTHON,
            &[
                PYTHON_PLAIN,
                (
                    "report.py",
                    "from rates import total as amount\n\nprint(amount(3))\n",
                ),
            ],
        ),
        case(
            "Kotlin",
            KOTLIN,
            &[(
                "Report.kt",
                "package report\n\nimport rates.total as amount\n\nfun main() {\n    println(amount(ARGS))\n    println(amount(3))\n}\n",
            )],
        ),
        case(
            "PHP",
            PHP,
            &[(
                "report.php",
                "<?php\nuse function Rates\\total as amount;\n\necho amount(ARGS);\necho amount(3);\n",
            )],
        ),
        crate_with(
            "Rust",
            "use crate::rates::total as amount;\n\npub fn show() -> u32 {\n    amount(ARGS)\n        + amount(3)\n}\n",
            &[],
        ),
        case(
            "Zig",
            ZIG,
            &[(
                "report.zig",
                "const amount = @import(\"rates.zig\").total;\n\npub fn show() i32 {\n    return amount(ARGS) +\n        amount(3);\n}\n",
            )],
        ),
    ];
    let repo = changed_repo(&cases);
    for args in [&[][..], &["--staged"]] {
        if !args.is_empty() {
            repo.stage_all();
        }
        let (code, json) = hook(&repo, args);
        assert_bucket(&json, &cases, "mod");
        assert_eq!(code, Some(1), "{json}");
        // 別名の呼び出しが残るので、呼び出し側が無いとは言わない。
        for change in json["api"]["mod"].as_array().unwrap() {
            assert!(change["no_callers"].is_null(), "{change}");
        }
    }
}

/// 別名を使わないファイルは妨げにならないが、直した呼び出しがどこにも無ければ閉じない。
#[test]
fn files_that_never_use_their_alias_do_not_decide_the_result() {
    const PYTHON_UNUSED: User = ("unused.py", "from rates import total as amount\n");
    const ZIG_UNUSED: User = (
        "unused.zig",
        "pub const amount = @import(\"rates.zig\").total;\n",
    );
    const ZIG_PLAIN: User = (
        "report.zig",
        "const rates = @import(\"rates.zig\");\n\npub fn show() i32 {\n    return rates.total(ARGS);\n}\n",
    );
    assert_closed(&[
        case("Python", PYTHON, &[PYTHON_UNUSED, PYTHON_PLAIN]),
        case("Zig", ZIG, &[ZIG_UNUSED, ZIG_PLAIN]),
    ]);
    assert_blocking(&[
        case("Python", PYTHON, &[PYTHON_UNUSED]),
        case("Zig", ZIG, &[ZIG_UNUSED]),
    ]);
}

#[test]
fn python_aliases_close_when_every_read_is_an_updated_call() {
    let returned: Changed = (
        "rates.py",
        "def total():\n    return None\n",
        "def total() -> int:\n    return 0\n",
    );
    assert_closed(&[
        case(
            "imports in a function and in both branches of try",
            PYTHON,
            &[
                (
                    "report.py",
                    "def show():\n    from rates import total as amount\n    return amount(ARGS)\n",
                ),
                (
                    "daily.py",
                    "try:\n    from fast_rates import total as amount\nexcept ImportError:\n    from rates import total as amount\n\nprint(amount(ARGS))\n",
                ),
            ],
        ),
        // 呼び出しの名前の行は、変わらない。
        case(
            "two aliases in a wrapped import, and a wrapped call",
            PYTHON,
            &[(
                "report.py",
                "from rates import (\n    total as amount,\n    total as amount_due,\n)\n\nprint(\n    amount(\n        ARGS,\n    ),\n    amount_due(ARGS),\n)\n",
            )],
        ),
        case(
            "names that hide the alias or never read it",
            PYTHON,
            &[(
                "report.py",
                "from rates import total as amount\n\nprint(amount(ARGS))\n\n\ndef parameter(amount):\n    return amount(1)\n\n\ndef keyword(apply):\n    return apply(amount=1)\n",
            )],
        ),
        // 同じ別名を付けたファイルと、別のものに同じ名前を使うファイル。
        case(
            "the same spelling in other files",
            PYTHON,
            &[
                PYTHON_ALIAS,
                (
                    "daily.py",
                    "from rates import total as amount\n\nprint(amount(ARGS))\n",
                ),
                (
                    "ledger.py",
                    "import math\nimport shop.amount\n\namount = 1\nprint(amount, math.amount(1))\n\n\ndef keep(amount):\n    return dict(amount=amount)\n",
                ),
            ],
        ),
        case(
            "a module named like the function",
            PYTHON,
            &[
                PYTHON_PLAIN,
                (
                    "loader.py",
                    "import plugins.total as amount\n\namount.start(1)\n",
                ),
            ],
        ),
        // 呼び出しは同じままで、結果の比較を新しい型に合わせて直した。
        case(
            "a change of the return annotation",
            returned,
            &[(
                "report.py",
                "from rates import total as amount\n\n\ndef show():\n    result = amount()\n    assert result EXPECTED\n",
            )],
        ),
    ]);
}

#[test]
fn python_aliases_stay_blocking_when_a_use_may_be_missed() {
    /// 別名の呼び出しを直すファイルに、`$line` を足す。
    macro_rules! report_with {
        ($label:expr, $line:expr) => {
            case(
                $label,
                PYTHON,
                &[(
                    "report.py",
                    concat!(
                        "from rates import total as amount\n\nprint(amount(ARGS))\n",
                        $line
                    ),
                )],
            )
        };
    }
    /// 別名の呼び出しを直したファイルのほかに、`$source` の `daily.py` を置く。
    macro_rules! beside_report {
        ($label:expr, $source:expr) => {
            case($label, PYTHON, &[PYTHON_ALIAS, ("daily.py", $source)])
        };
    }
    assert_blocking(&[
        report_with!("passed as a value", "print(map(amount, [1]))\n"),
        report_with!("bound to another name", "apply = amount\n"),
        report_with!("wrapped", "amount = cached(amount)\n"),
        report_with!("decorator", "@amount\ndef show(): pass\n"),
        report_with!(
            "read from the namespace",
            "print(globals()[\"amount\"](3))\n"
        ),
        report_with!(
            "read from its own module",
            "import report\n\nprint(report.amount(3))\n"
        ),
        report_with!("star import beside the alias", "from ledger import *\n"),
        report_with!("syntax error", "def broken(\n"),
        case(
            "updated call that does not fit",
            PYTHON,
            &[(
                "report.py",
                "from rates import total as amount\n\nprint(amount(SAME_COUNT))\n",
            )],
        ),
        // モジュールの別名は、ほかのファイルからも使える。
        beside_report!(
            "imported from the file with the alias",
            "from report import amount\n\nprint(amount(3))\n"
        ),
        beside_report!(
            "imported under a third name",
            "from report import amount as due\n\nprint(due(3))\n"
        ),
        beside_report!(
            "attribute of the file with the alias",
            "import report\n\nprint(report.amount(3))\n"
        ),
        beside_report!(
            "star import of the file with the alias",
            "from report import *\n\nprint(amount(3))\n"
        ),
        beside_report!(
            "names copied from the file with the alias",
            "import report\n\nglobals().update(vars(report))\nprint(amount(3))\n"
        ),
        beside_report!(
            "imported again beside the same alias",
            "from rates import total as amount\n\nprint(amount(ARGS))\n\n\ndef late():\n    from report import amount\n    return amount(3)\n"
        ),
        case(
            "attribute of a class with the alias",
            PYTHON,
            &[
                (
                    "report.py",
                    "class Report:\n    from rates import total as amount\n    first = amount(ARGS)\n",
                ),
                (
                    "daily.py",
                    "def show(report):\n    return report.amount(3)\n",
                ),
            ],
        ),
        // 関数の中で作るクラスの属性も、そのクラスを受け取るファイルから使える。
        case(
            "attribute of a class built in a function",
            PYTHON,
            &[
                (
                    "report.py",
                    "def build():\n    class Report:\n        from rates import total as amount\n        first = amount(ARGS)\n\n    return Report\n",
                ),
                (
                    "daily.py",
                    "from report import build\n\nprint(build().amount(3))\n",
                ),
            ],
        ),
        // 型スタブだけを変えた差分では、別名の import が取り込む実装は、ほかの所にある。
        case(
            "type stub",
            (
                "rates.pyi",
                "def total(value: int) -> int: ...\n",
                "def total(value: int, rate: int) -> int: ...\n",
            ),
            &[
                PYTHON_PLAIN,
                (
                    "report.py",
                    "from rates import total as amount\n\nprint(amount(3))\n",
                ),
            ],
        ),
        case(
            "passed on by a package",
            PYTHON,
            &[
                PYTHON_PLAIN,
                ("__init__.py", "from .rates import total as amount\n"),
                ("daily.py", "from . import amount\n\nprint(amount(3))\n"),
            ],
        ),
    ]);
}

/// 同じ名前の関数がほかにもあれば、import の先を確かめられる別名だけを見分ける。場合ごとにリポジトリを分け、
/// ほかの場合のファイルをモジュールの候補に入れない。
#[test]
fn python_aliases_are_told_apart_from_same_named_functions() {
    const RECEIPT: User = ("receipt.py", "def total(lines):\n    return len(lines)\n");
    const COUNT: User = (
        "daily.py",
        "from receipt import total as count\n\nprint(count([]))\n",
    );
    let method: Changed = (
        "store.py",
        "class Store:\n    def total(self, row):\n        return row\n\n\ndef main():\n    return Store().total(1)\n",
        "class Store:\n    def total(self, row, rate):\n        return row\n\n\ndef main():\n    return Store().total(1, 2)\n",
    );
    for case in [
        // 別の関数に付けた別名は、直していなくてよい。
        case("absolute import", PYTHON, &[PYTHON_ALIAS, RECEIPT, COUNT]),
        case(
            "relative import",
            PYTHON,
            &[
                ("__init__.py", ""),
                RECEIPT,
                (
                    "report.py",
                    "from .rates import total as amount\n\n\ndef show():\n    return amount(ARGS)\n",
                ),
            ],
        ),
        case(
            "function outside the workspace",
            PYTHON,
            &[
                PYTHON_ALIAS,
                (
                    "daily.py",
                    "from numpy import total as count\n\nprint(count([]))\n",
                ),
            ],
        ),
        case(
            "function beside a changed method",
            method,
            &[RECEIPT, COUNT],
        ),
    ] {
        assert_closed(&[case]);
    }
    for case in [
        case(
            "the package may pass on either function",
            PYTHON,
            &[
                RECEIPT,
                ("pkg/__init__.py", "from rates import total\n"),
                (
                    "report.py",
                    "from pkg import total as amount\n\nprint(amount(ARGS))\n",
                ),
            ],
        ),
        case(
            "only the alias of another function was updated",
            PYTHON,
            &[
                RECEIPT,
                (
                    "report.py",
                    "from receipt import total as amount\n\nprint(amount(SAME_COUNT))\n",
                ),
            ],
        ),
    ] {
        assert_blocking(&[case]);
    }
}

#[test]
fn kotlin_aliases_follow_the_uses_that_can_reach_the_function() {
    let extension: Changed = (
        "Rates.kt",
        "package rates\n\nfun Int.total(rate: Int): Int = this * rate\n",
        "package rates\n\nfun Int.total(rate: Int, base: Int): Int = this * rate + base\n",
    );
    let member: Changed = (
        "Rates.kt",
        "package rates\n\nobject Rates {\n    fun total(value: Int): Int = value\n}\n",
        "package rates\n\nobject Rates {\n    fun total(value: Int, rate: Int): Int = value * rate\n}\n",
    );
    let java: Changed = (
        "Rates.java",
        "package rates;\n\npublic class Rates {\n    public static int total(int value) {\n        return value;\n    }\n}\n",
        "package rates;\n\npublic class Rates {\n    public static int total(int value, int rate) {\n        return value * rate;\n    }\n}\n",
    );
    const MEMBER_ALIAS: User = (
        "Report.kt",
        "package report\n\nimport rates.Rates.total as amount\n\nval first = amount(ARGS)\n",
    );
    assert_closed(&[
        // 受け手のある呼び出しと名前付き引数は、取り込んだ関数を使わない。
        case(
            "names that are not the function",
            KOTLIN,
            &[(
                "Report.kt",
                "package report\n\nimport rates.total as amount\n\nval first = amount(ARGS)\nval other = book.amount(3) + book.add(amount = 4)\n",
            )],
        ),
        case(
            "extension function",
            extension,
            &[(
                "Report.kt",
                "package report\n\nimport rates.total as amount\n\nval first = 3.amount(ARGS)\n",
            )],
        ),
        case("member of an object", member, &[MEMBER_ALIAS]),
        case("static method in Java", java, &[MEMBER_ALIAS]),
        case(
            "function of another package",
            KOTLIN,
            &[(
                "Report.kt",
                "package report\n\nimport rates.total\nimport vendor.math.total as amount\n\nval first = total(ARGS)\nval other = amount(3)\n",
            )],
        ),
    ]);
    assert_blocking(&[
        case(
            "function reference",
            KOTLIN,
            &[(
                "Report.kt",
                "package report\n\nimport rates.total as amount\n\nval first = amount(ARGS)\nval all = listOf(1).map(::amount)\n",
            )],
        ),
        case(
            "syntax error",
            KOTLIN,
            &[(
                "Report.kt",
                "package report\n\nimport rates.total as amount\n\nval first = amount(ARGS)\n\nfun broken( {\n",
            )],
        ),
        // 関数を別のパッケージへ移したのに、前の名前で取り込んでいる。
        case(
            "import of the old package",
            (
                "Rates.kt",
                "package rates\n\nfun total(value: Int): Int = value\n",
                "package fx\n\nfun total(value: Int, rate: Int): Int = value * rate\n",
            ),
            &[
                (
                    "Report.kt",
                    "package report\n\nimport PLACE.total\n\nval first = total(ARGS)\n",
                ),
                (
                    "Daily.kt",
                    "package daily\n\nimport rates.total as amount\n\nval first = amount(3)\n",
                ),
            ],
        ),
    ]);
}

#[test]
fn php_aliases_follow_the_uses_that_can_reach_the_function() {
    assert_closed(&[
        case(
            "group, letter case, and names that are not the function",
            PHP,
            &[(
                "report.php",
                "<?php\nnamespace App;\n\nuse function Rates\\{total as amount, other};\n\necho AMOUNT(ARGS);\necho $book->amount(3) . Book::amount(4) . \\amount(5);\n",
            )],
        ),
        case(
            "function of another namespace",
            PHP,
            &[(
                "report.php",
                "<?php\nuse function Rates\\total;\nuse function Vendor\\total as amount;\n\necho total(ARGS);\necho amount(3);\n",
            )],
        ),
    ]);
    assert_blocking(&[
        case(
            "first-class callable",
            PHP,
            &[(
                "report.php",
                "<?php\nuse function Rates\\total as amount;\n\necho amount(ARGS);\n$apply = amount(...);\n",
            )],
        ),
        case(
            "import of the old namespace",
            (
                "rates.php",
                "<?php\nnamespace rates;\n\nfunction total($value) {\n    return $value;\n}\n",
                "<?php\nnamespace fx;\n\nfunction total($value, $rate) {\n    return $value * $rate;\n}\n",
            ),
            &[
                (
                    "report.php",
                    "<?php\nuse function PLACE\\total;\n\necho total(ARGS);\n",
                ),
                (
                    "daily.php",
                    "<?php\nuse function rates\\total as amount;\n\necho amount(3);\n",
                ),
            ],
        ),
    ]);
}

#[test]
fn rust_aliases_close_unless_another_file_can_reach_them() {
    assert_closed(&[
        crate_with(
            "group, and a method with the same spelling",
            "use crate::rates::{total as amount};\n\npub fn show(book: &Book) -> u32 {\n    let first = amount(ARGS);\n    first + book.amount(3)\n}\n",
            &[],
        ),
        crate_with(
            "import in a function",
            "pub fn show() -> u32 {\n    use crate::rates::total as amount;\n    amount(ARGS)\n}\n",
            &[],
        ),
        crate_with(
            "inline module",
            "use crate::rates::total as amount;\n\npub fn show() -> u32 {\n    amount(ARGS)\n}\n\n#[cfg(test)]\nmod tests {\n    use super::amount;\n\n    #[test]\n    fn shown() {\n        assert_eq!(amount(ARGS), 2);\n    }\n}\n",
            &[],
        ),
        // `pub` を付けない別名は、子でないモジュールからは見えない。
        crate_with(
            "another function with the spelling of a private alias",
            "use crate::rates::total as amount;\n\npub fn show() -> u32 {\n    amount(ARGS)\n}\n",
            &[(
                "src/bin/tool.rs",
                "fn amount(value: u32) -> u32 {\n    value\n}\n\nfn main() {\n    amount(1);\n    println!(\"{}\", amount(1));\n}\n",
            )],
        ),
        crate_with(
            "public alias that no other file names",
            "pub use crate::rates::total as amount;\n\npub fn show() -> u32 {\n    amount(ARGS)\n}\n",
            &[],
        ),
    ]);
    assert_blocking(&[
        crate_with(
            "function value",
            "use crate::rates::total as amount;\n\npub fn show() -> u32 {\n    amount(ARGS)\n}\n\npub const APPLY: &[fn(u32) -> u32] = &[amount];\n",
            &[],
        ),
        crate_with(
            "macro body",
            "use crate::rates::total as amount;\n\npub fn show() -> u32 {\n    amount(ARGS)\n}\n\nmacro_rules! shown {\n    () => {\n        amount(3)\n    };\n}\n",
            &[],
        ),
        crate_with(
            "alias of the alias",
            "use crate::rates::total as amount;\n\npub fn show() -> u32 {\n    amount(ARGS)\n}\n\npub mod due {\n    use super::amount as due;\n\n    pub fn show() -> u32 {\n        due(3)\n    }\n}\n",
            &[],
        ),
        crate_with(
            "public alias used by another crate",
            "pub use crate::rates::total as amount;\n\npub fn show() -> u32 {\n    amount(ARGS)\n}\n",
            &[(
                "src/bin/tool.rs",
                "use shop::report::amount;\n\nfn main() {\n    amount(3);\n}\n",
            )],
        ),
        crate_with(
            "crate alias used by another module",
            "pub(crate) use crate::rates::total as amount;\n\npub fn show() -> u32 {\n    amount(ARGS)\n}\n",
            &[
                (
                    "src/lib.rs",
                    "pub mod daily;\npub mod rates;\npub mod report;\n",
                ),
                (
                    "src/daily.rs",
                    "pub fn show() -> u32 {\n    crate::report::amount(3)\n}\n",
                ),
            ],
        ),
        // マクロに書いた名前は、展開した所で探す。
        crate_with(
            "private alias used by a macro of another file",
            "use crate::rates::total as amount;\n\npub fn show() -> u32 {\n    amount(ARGS) + due!()\n}\n",
            &[
                (
                    "src/lib.rs",
                    "#[macro_use]\nmod macros;\npub mod rates;\npub mod report;\n",
                ),
                (
                    "src/macros.rs",
                    "macro_rules! due {\n    () => {\n        amount(3)\n    };\n}\n",
                ),
            ],
        ),
        crate_with(
            "private alias of a file included in another file",
            "use crate::rates::total as amount;\n\npub fn show() -> u32 {\n    amount(ARGS)\n}\n",
            &[
                (
                    "src/lib.rs",
                    "pub mod daily;\npub mod rates;\npub mod report;\n",
                ),
                (
                    "src/daily.rs",
                    "include!(\"report.rs\");\n\npub fn late() -> u32 {\n    amount(3)\n}\n",
                ),
            ],
        ),
        crate_with(
            "alias in a function that includes another file",
            "pub fn show() -> u32 {\n    use crate::rates::total as amount;\n    amount(ARGS) + include!(\"late.rs\")\n}\n",
            &[("src/late.rs", "amount(3)\n")],
        ),
        crate_with(
            "private alias used by a child module",
            "use crate::rates::total as amount;\n\nmod daily;\n\npub fn show() -> u32 {\n    amount(ARGS)\n}\n",
            &[(
                "src/report/daily.rs",
                "use super::*;\n\npub fn show() -> u32 {\n    amount(3)\n}\n",
            )],
        ),
    ]);
}

#[test]
fn zig_aliases_close_unless_the_file_or_another_one_uses_them_unchanged() {
    let member: Changed = (
        "rates.zig",
        "pub const Rates = struct {\n    pub fn total(value: i32) i32 {\n        return value;\n    }\n};\n",
        "pub const Rates = struct {\n    pub fn total(value: i32, rate: i32) i32 {\n        return value * rate;\n    }\n};\n",
    );
    assert_closed(&[
        // 同じ名前で取り込む宣言も、別の定義ではなく import。
        case(
            "import under the same name",
            ZIG,
            &[(
                "report.zig",
                "const total = @import(\"rates.zig\").total;\n\npub fn show() i32 {\n    return total(ARGS);\n}\n",
            )],
        ),
        case(
            "import in a function",
            ZIG,
            &[(
                "report.zig",
                "pub fn show() i32 {\n    const amount = @import(\"rates.zig\").total;\n    return amount(ARGS);\n}\n",
            )],
        ),
        case(
            "member of a struct",
            member,
            &[(
                "report.zig",
                "const amount = @import(\"rates.zig\").Rates.total;\n\npub fn show() i32 {\n    return amount(ARGS);\n}\n",
            )],
        ),
        case(
            "another function with the spelling of a private alias",
            ZIG,
            &[
                (
                    "report.zig",
                    "const amount = @import(\"rates.zig\").total;\n\npub fn show() i32 {\n    return amount(ARGS);\n}\n",
                ),
                (
                    "ledger.zig",
                    "fn amount(value: i32) i32 {\n    return value;\n}\n\npub fn keep() i32 {\n    return amount(1);\n}\n",
                ),
            ],
        ),
    ]);
    assert_blocking(&[
        case(
            "stale call under the same name",
            ZIG,
            &[(
                "report.zig",
                "const total = @import(\"rates.zig\").total;\n\npub fn show() i32 {\n    return total(ARGS) +\n        total(3);\n}\n",
            )],
        ),
        case(
            "member of the file itself",
            ZIG,
            &[(
                "report.zig",
                "const Self = @This();\nconst amount = @import(\"rates.zig\").total;\n\npub fn show() i32 {\n    return amount(ARGS) +\n        Self.amount(3);\n}\n",
            )],
        ),
        case(
            "public alias used by another file",
            ZIG,
            &[
                (
                    "report.zig",
                    "pub const amount = @import(\"rates.zig\").total;\n\npub fn show() i32 {\n    return amount(ARGS);\n}\n",
                ),
                (
                    "daily.zig",
                    "const report = @import(\"report.zig\");\n\npub fn show() i32 {\n    return report.amount(3);\n}\n",
                ),
            ],
        ),
        // 書いた型は、関数の型に合わせて直す。
        case(
            "declaration with a type",
            ZIG,
            &[(
                "report.zig",
                "const amount: fn (i32) i32 = @import(\"rates.zig\").total;\n\npub fn show() i32 {\n    return amount(ARGS);\n}\n",
            )],
        ),
    ]);
}

/// 変えた関数を指せない言語の import は、同じ名前の別の関数に別名を付けている。
#[test]
fn aliases_in_another_language_only_matter_when_it_can_reach_the_function() {
    const COUNT_IN_TYPESCRIPT: User = (
        "view.ts",
        "import { total as amount } from \"./cart\";\n\nexport const shown = amount(1);\n",
    );
    let typescript: Changed = (
        "rates.ts",
        "export function total(value: number): number {\n  return value;\n}\n",
        "export function total(value: number, rate: number): number {\n  return value * rate;\n}\n",
    );
    assert_closed(&[
        case(
            "Python function",
            PYTHON,
            &[PYTHON_ALIAS, COUNT_IN_TYPESCRIPT],
        ),
        case(
            "TypeScript function",
            typescript,
            &[
                (
                    "report.ts",
                    "import { total } from \"./rates\";\n\nconsole.log(total(ARGS));\n",
                ),
                (
                    "report.py",
                    "from numbers import total as amount\n\nprint(amount(1))\n",
                ),
            ],
        ),
    ]);
    // Rust の関数は、wasm-bindgen などが生成したモジュールから取り込める。
    assert_blocking(&[crate_with(
        "Rust function",
        "use crate::rates::total;\n\npub fn show() -> u32 {\n    total(ARGS)\n}\n",
        &[(
            "web/view.ts",
            "import { total as amount } from \"../pkg/shop\";\n\nexport const shown = amount(1);\n",
        )],
    )]);
}
