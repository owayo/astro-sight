//! Python の絶対 import と、モジュールの属性として呼ぶ関数の帰属。

use super::support::*;

const INVOICE: &str = "def total(prices):\n    return sum(prices)\n";
const CHANGED_INVOICE: &str = "def total(prices, tax):\n    return sum(prices) + tax\n";
const RECEIPT: &str = "def total(lines):\n    return len(lines)\n";

/// `import` の行と呼び出しだけのファイル。呼び出しは 5 行目 (0 始まりで 4)。
///
/// 置くファイルの名前は `test_*.py` にしない。その参照は、定義元によらずテストのコードとして影響から外れる。
fn caller(import: &str, call: &str) -> String {
    format!("{import}\n\n\ndef summary(lines):\n    return {call}\n")
}

fn repo_with<P: AsRef<str>, T: AsRef<str>>(files: &[(P, T)]) -> TestRepo {
    let repo = TestRepo::new();
    write_all(&repo, files);
    repo.init_git();
    repo.commit_all("base");
    repo
}

fn write_all<P: AsRef<str>, T: AsRef<str>>(repo: &TestRepo, files: &[(P, T)]) {
    for (path, text) in files {
        if let Some((directory, _)) = path.as_ref().rsplit_once('/') {
            repo.create_dir_all(directory);
        }
        repo.write(path.as_ref(), text.as_ref());
    }
}

/// `impact` の終了コードと、未解決に挙がった行 (`report.py:5 [total]` の形)。
fn unresolved(repo: &TestRepo, args: &[&str]) -> (Option<i32>, Vec<String>) {
    let output = cargo_bin()
        .args(["impact", "--dir"])
        .arg(repo.root())
        .arg("--git")
        .args(args)
        .output()
        .unwrap();
    let mut rows: Vec<_> = String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter_map(|line| line.trim().strip_prefix("→ ").map(str::to_owned))
        .collect();
    rows.sort();
    (output.status.code(), rows)
}

/// `review --hook` の `impacts` に挙がった行 (`report.py:5 [total]` の形)。
fn hook_impacts(repo: &TestRepo, args: &[&str]) -> Vec<String> {
    let output = cargo_bin()
        .args(["review", "--hook", "--dir"])
        .arg(repo.root())
        .arg("--git")
        .args(args)
        .output()
        .unwrap();
    let text = [output.stdout, output.stderr].concat();
    let result: serde_json::Value = serde_json::from_slice(&text)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&text)));
    let mut rows: Vec<_> = result["impacts"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|impact| impact["refs"].as_array().unwrap())
        .map(|row| {
            format!(
                "{}:{} [{}]",
                row["p"].as_str().unwrap(),
                row["ln"].as_u64().unwrap() + 1,
                row["s"][0].as_str().unwrap()
            )
        })
        .collect();
    rows.sort();
    rows
}

/// `refs --name total` の出現一覧。
fn occurrences(repo: &TestRepo) -> Vec<String> {
    let refs = repo.run_json(
        "refs",
        &[
            "--name",
            "total",
            "--max-results",
            "unlimited",
            "--token-budget",
            "unlimited",
        ],
    );
    refs["refs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            format!(
                "{}:{}:{} {}",
                row["path"], row["ln"], row["col"], row["kind"]
            )
        })
        .collect()
}

fn row(path: &str) -> String {
    format!("{path}:5 [total]")
}

#[test]
fn impact_python_resolves_module_attributes_and_absolute_imports() {
    let forms = [
        ("from . import receipt", "receipt.total(lines)"),
        ("from . import receipt as r", "r.total(lines)"),
        ("from shop import receipt", "receipt.total(lines)"),
        ("from shop import receipt as r", "r.total(lines)"),
        ("import shop.receipt", "shop.receipt.total(lines)"),
        ("import shop.receipt as r", "r.total(lines)"),
        ("from shop.receipt import total", "total(lines)"),
    ];
    let mut files = vec![
        ("tools/invoice.py".to_owned(), INVOICE.to_owned()),
        ("shop/__init__.py".to_owned(), String::new()),
        ("shop/receipt.py".to_owned(), RECEIPT.to_owned()),
        // パッケージを使わない、同じフォルダのスクリプト (下の階層と root)。
        ("tools/ledger.py".to_owned(), RECEIPT.to_owned()),
        (
            "tools/report.py".to_owned(),
            caller("import ledger", "ledger.total(lines)"),
        ),
        ("notes.py".to_owned(), RECEIPT.to_owned()),
        (
            "report.py".to_owned(),
            caller("import notes", "notes.total(lines)"),
        ),
        // `src` 配置。
        (
            "src/bank/__init__.py".to_owned(),
            "\"\"\"Bank.\"\"\"\n".to_owned(),
        ),
        ("src/bank/entry.py".to_owned(), RECEIPT.to_owned()),
        (
            "web/entry_module.py".to_owned(),
            caller("from bank import entry", "entry.total(lines)"),
        ),
        (
            "web/entry_name.py".to_owned(),
            caller("from bank.entry import total", "total(lines)"),
        ),
    ];
    for (index, (import, call)) in forms.iter().enumerate() {
        files.push((format!("shop/form{index}.py"), caller(import, call)));
    }
    let repo = repo_with(&files);
    let before = occurrences(&repo);
    repo.write("tools/invoice.py", CHANGED_INVOICE);
    assert_eq!(unresolved(&repo, &[]), (Some(0), vec![]));
    assert_eq!(hook_impacts(&repo, &[]), Vec::<String>::new());
    assert_eq!(occurrences(&repo), before);
    repo.stage_all();
    assert_eq!(hook_impacts(&repo, &["--staged"]), Vec::<String>::new());
    // 直接の staged 解析は参照を作業ツリーから読むので、index の新しい証拠にしない。上で外れた参照が
    // どれも残ることで、別の理由で外れていないことも分かる。
    let mut callers: Vec<_> = files
        .iter()
        .filter(|(_, text)| text.contains("def summary"))
        .map(|(path, _)| row(path))
        .collect();
    callers.sort();
    assert_eq!(callers.len(), forms.len() + 4);
    assert_eq!(unresolved(&repo, &["--staged"]), (Some(1), callers));

    // 変更した関数そのものを import して呼ぶ行は残る。
    repo.write("tools/invoice.py", INVOICE);
    let real = [
        ("tools/real0.py", "import invoice", "invoice.total(lines)"),
        ("tools/real1.py", "import invoice as r", "r.total(lines)"),
        (
            "tools/real2.py",
            "from invoice import total",
            "total(lines)",
        ),
    ];
    write_all(
        &repo,
        &real.map(|(path, import, call)| (path, caller(import, call))),
    );
    repo.commit_all("import the changed function");
    repo.write("tools/invoice.py", CHANGED_INVOICE);
    let expected: Vec<_> = real.iter().map(|(path, ..)| row(path)).collect();
    assert_eq!(unresolved(&repo, &[]), (Some(1), expected.clone()));
    assert_eq!(hook_impacts(&repo, &[]), expected);
    repo.stage_all();
    assert_eq!(hook_impacts(&repo, &["--staged"]), expected);
}

#[test]
fn impact_python_module_proof_covers_every_scope_that_reads_the_module_binding() {
    let shared = "\n\n\ndef summary(lines):\n";
    let bodies = [
        ("class_method", "from shop import receipt\n\n\nclass Report:\n    def summary(self, lines):\n        return receipt.total(lines)\n".to_owned()),
        ("lambda_body", "from shop import receipt\n\nsummary = lambda lines: receipt.total(lines)\n".to_owned()),
        ("comprehension", format!("from shop import receipt{shared}    return [receipt.total(line) for line in lines]\n")),
        ("nested", format!("from shop import receipt{shared}    def inner():\n        return receipt.total(lines)\n\n    return inner()\n")),
        ("default_value", "from shop import receipt\n\n\ndef summary(size=receipt.total([1])):\n    return size\n".to_owned()),
        ("same_name_local", format!("from shop import receipt{shared}    total = receipt.total(lines)\n    return total\n")),
        ("attribute_target", "from shop import receipt\n\n\nclass Report:\n    def __init__(self, lines):\n        self.total = receipt.total(lines)\n".to_owned()),
        ("named_method", "from shop.receipt import total\n\n\nclass Report:\n    def summary(self, lines):\n        return [total(line) for line in lines]\n".to_owned()),
        ("relative_method", "from .receipt import total\n\n\nclass Report:\n    def summary(self, lines):\n        return (lambda: total(lines))()\n".to_owned()),
        ("script", format!("import sys\n\nimport shop.receipt{shared}    return shop.receipt.total(sys.argv[1:]) or sys.exit(1)\n")),
        ("sibling_modules", format!("import shop.ledger\nimport shop.receipt{shared}    return shop.receipt.total(lines) + shop.ledger.count(lines)\n")),
        ("renamed_import", format!("from invoice import total as invoice_total\nfrom shop.receipt import total{shared}    return total(lines)\n")),
    ];
    let mut files = vec![
        ("invoice.py".to_owned(), INVOICE.to_owned()),
        ("shop/__init__.py".to_owned(), String::new()),
        ("shop/receipt.py".to_owned(), RECEIPT.to_owned()),
        (
            "shop/ledger.py".to_owned(),
            "def count(lines):\n    return 0\n".to_owned(),
        ),
        // 作用を持たない初期化子や、名前を付け替えない配布の設定は証明を妨げない。
        ("tests/shop/__init__.py".to_owned(), String::new()),
        ("tests/shop/test_receipt.py".to_owned(), String::new()),
        (
            "pyproject.toml".to_owned(),
            "[project]\nname = \"shop\"\n".to_owned(),
        ),
    ];
    let paths = bodies.each_ref().map(|(name, _)| format!("shop/{name}.py"));
    for ((_, text), path) in bodies.into_iter().zip(&paths) {
        files.push((path.clone(), text));
    }
    let repo = repo_with(&files);
    repo.write("invoice.py", CHANGED_INVOICE);
    assert_eq!(unresolved(&repo, &[]), (Some(0), vec![]));
    // 相対 import で取り込んだ関数の証明しか使わない直接の staged 解析では、ほかはどれも残る。
    repo.stage_all();
    let (_, rows) = unresolved(&repo, &["--staged"]);
    for path in &paths {
        let reported = rows.iter().any(|row| row.starts_with(&format!("{path}:")));
        assert_eq!(
            reported,
            path != "shop/relative_method.py",
            "{path}: {rows:?}"
        );
    }
}

/// 束縛し直せる書き方や、証明しない位置。どれも `invoice.total` を呼びうるか、確かめられない。
#[test]
fn impact_python_module_proof_keeps_callers_with_unproven_bindings() {
    let calls = "\n\n\ndef summary(lines):\n    return receipt.total(lines)\n";
    let bodies = [
        ("in_function", "def summary(lines):\n    from shop import receipt\n\n    return receipt.total(lines)\n".to_owned()),
        ("in_try", format!("try:\n    from shop import receipt\nexcept ImportError:\n    receipt = None{calls}")),
        ("in_if", format!("if FLAG:\n    from shop import receipt{calls}")),
        ("rebound", format!("from shop import receipt\n\nreceipt = invoice{calls}")),
        ("reimported", format!("from shop import receipt\nimport invoice as receipt{calls}")),
        ("parameter", "from shop import receipt\n\n\ndef summary(receipt, lines):\n    return receipt.total(lines)\n".to_owned()),
        ("passed", format!("from shop import receipt\n\nconfigure(receipt){calls}")),
        ("aliased_value", format!("from shop import receipt\n\nmodule = receipt\nmodule.total = invoice.total{calls}")),
        ("attribute_write", format!("from shop import receipt\n\nreceipt.total = invoice.total{calls}")),
        ("other_name_write", format!("from shop import receipt\nimport shop.receipt as other\n\nother.total = invoice.total{calls}")),
        ("package_write", "import shop\nimport shop.receipt as r\n\nshop.receipt.total = invoice.total\n\n\ndef summary(lines):\n    return r.total(lines)\n".to_owned()),
        ("star", format!("from shop import receipt\nfrom invoice import *{calls}")),
        ("dynamic", format!("from shop import receipt\n\nglobals()[\"receipt\"] = invoice{calls}")),
        ("search_path", format!("import sys\n\nsys.path.insert(0, \"legacy\")\nfrom shop import receipt{calls}")),
        ("class_body", "from shop import receipt\n\n\nclass Report(metaclass=Prepared):\n    size = receipt.total([1])\n".to_owned()),
        ("class_body_name", "from shop.receipt import total\n\n\nclass Report(metaclass=Prepared):\n    size = total([1])\n".to_owned()),
        ("method_default", "from shop import receipt\n\n\nclass Report(metaclass=Prepared):\n    def summary(self, size=receipt.total([1])):\n        return size\n".to_owned()),
        ("private_name", "import shop.receipt as __r\n\n\nclass Report:\n    def summary(self, lines):\n        return __r.total(lines)\n".to_owned()),
        ("before_import", "def summary(lines):\n    return receipt.total(lines)\n\n\nfrom shop import receipt\n".to_owned()),
        ("computed_receiver", "from shop import receipt\n\n\ndef summary(lines):\n    return receipt.load().total(lines)\n".to_owned()),
        // import した名前がモジュールの関数を指さない。
        ("borrowed", "from shop import borrowed\n\n\ndef summary(lines):\n    return borrowed.total(lines)\n".to_owned()),
        ("assigned", "from shop import assigned\n\n\ndef summary(lines):\n    return assigned.total(lines)\n".to_owned()),
        ("decorated", "from shop import decorated\n\n\ndef summary(lines):\n    return decorated.total(lines)\n".to_owned()),
    ];
    let mut files = vec![
        ("invoice.py".to_owned(), INVOICE.to_owned()),
        ("shop/__init__.py".to_owned(), String::new()),
        ("shop/receipt.py".to_owned(), RECEIPT.to_owned()),
        (
            "shop/borrowed.py".to_owned(),
            "from invoice import total\n".to_owned(),
        ),
        (
            "shop/assigned.py".to_owned(),
            format!("{RECEIPT}\n\ntotal = OTHER\n"),
        ),
        (
            "shop/decorated.py".to_owned(),
            format!("@replaced\n{RECEIPT}"),
        ),
        // 同じリポジトリで証明できる形。全部が残る理由が別にあると気付ける。
        (
            "proven.py".to_owned(),
            caller("from shop import receipt", "receipt.total(lines)"),
        ),
    ];
    // 呼び出しの行。束縛し直しの行に現れる `invoice.total` とは分けて見る。
    let expected: Vec<_> = bodies
        .iter()
        .map(|(name, text)| {
            let line = text
                .lines()
                .take_while(|line| !line.contains("total("))
                .count();
            format!("use_{name}.py:{} [total]", line + 1)
        })
        .collect();
    for (name, text) in bodies {
        files.push((format!("use_{name}.py"), text));
    }
    let repo = repo_with(&files);
    repo.write("invoice.py", CHANGED_INVOICE);
    let (code, rows) = unresolved(&repo, &[]);
    assert_eq!(code, Some(1));
    let missing: Vec<_> = expected.iter().filter(|row| !rows.contains(row)).collect();
    assert!(missing.is_empty(), "{missing:?}: {rows:?}");
    assert!(!rows.contains(&row("proven.py")), "{rows:?}");
}

/// モジュール名をファイル 1 つに決められない配置。
#[test]
fn impact_python_module_proof_keeps_callers_with_ambiguous_files() {
    let repo = repo_with(&[
        ("invoice.py", INVOICE),
        // 初期化子の無いディレクトリ。
        ("bare/bill.py", RECEIPT),
        // 初期化子が同じ名前を別のモジュールに束縛する。`total` は invoice の関数になる。
        ("active/__init__.py", "import invoice as entry\n"),
        ("active/entry.py", RECEIPT),
        // 同じ名前のモジュールが別の場所にもある。
        ("twice/__init__.py", ""),
        ("twice/slip.py", RECEIPT),
        ("other/twice/__init__.py", ""),
        ("other/twice/slip.py", INVOICE),
        // 先に見つかった同名のモジュールの属性を読みうる。
        ("shadowed/__init__.py", ""),
        ("shadowed/memo.py", RECEIPT),
        ("other/shadowed.py", "import invoice as memo\n"),
        // 配布の設定が `mapped` を `legacy` に付け替えうる。
        (
            "setup.cfg",
            "[options]\npackage_dir =\n    mapped = legacy\n",
        ),
        ("mapped/__init__.py", ""),
        ("mapped/note.py", RECEIPT),
        ("legacy/note.py", INVOICE),
        // 同じファイル名がほかに無ければ、付け替えられても別のファイルにはならない。
        ("mapped/unique.py", RECEIPT),
        (
            "use_bare.py",
            &caller("from bare import bill", "bill.total(lines)"),
        ),
        (
            "use_active.py",
            &caller("from active import entry", "entry.total(lines)"),
        ),
        (
            "use_twice.py",
            &caller("from twice.slip import total", "total(lines)"),
        ),
        (
            "use_shadowed.py",
            &caller("from shadowed import memo", "memo.total(lines)"),
        ),
        (
            "use_mapped.py",
            &caller("import mapped.note", "mapped.note.total(lines)"),
        ),
        (
            "proven.py",
            &caller("import mapped.unique", "mapped.unique.total(lines)"),
        ),
    ]);
    repo.write("invoice.py", CHANGED_INVOICE);
    let expected = ["active", "bare", "mapped", "shadowed", "twice"]
        .map(|name| row(&format!("use_{name}.py")))
        .to_vec();
    assert_eq!(unresolved(&repo, &[]), (Some(1), expected));
}

/// 変更したファイルは、走査で見えなくても、移して消えていても、モジュールの候補に数える。
#[test]
fn impact_python_module_proof_counts_the_changed_files_as_candidates() {
    // git が移動と見分けられるように、変えない行を足す。
    let rest = "\n\ndef discount(prices, rate):\n    lowest = min(prices)\n    highest = max(prices)\n    return (highest - lowest) * rate\n";
    let moved = format!("{INVOICE}{rest}");
    let repo = repo_with(&[
        (".github/scripts/release.py", INVOICE),
        ("tools/release.py", RECEIPT),
        ("tools/notes.py", RECEIPT),
        ("shop/__init__.py", ""),
        ("shop/receipt.py", &moved),
        ("legacy/shop/__init__.py", ""),
        ("legacy/shop/receipt.py", RECEIPT),
        // `sys.path` に入るディレクトリは、参照のファイルからは分からない。
        (
            "pyproject.toml",
            "[tool.pytest.ini_options]\npythonpath = [\".github/scripts\", \"tools\", \".\"]\n",
        ),
        (
            "tests/release_name_helper.py",
            &caller("from release import total", "total(lines)"),
        ),
        (
            "tests/release_helper.py",
            &caller("import release", "release.total(lines)"),
        ),
        (
            "tests/receipt_helper.py",
            &caller("from shop.receipt import total", "total(lines)"),
        ),
        (
            "tests/notes_helper.py",
            &caller("import notes", "notes.total(lines)"),
        ),
    ]);
    repo.write(".github/scripts/release.py", CHANGED_INVOICE);
    repo.git(["mv", "shop/receipt.py", "shop/bill.py"]);
    repo.write("shop/bill.py", format!("{CHANGED_INVOICE}{rest}"));
    let (code, rows) = unresolved(&repo, &[]);
    assert_eq!(code, Some(1));
    // 変更した 2 つのファイルのそれぞれに載る。
    for path in [
        "tests/receipt_helper.py",
        "tests/release_helper.py",
        "tests/release_name_helper.py",
    ] {
        assert!(rows.contains(&row(path)), "{path}: {rows:?}");
    }
    assert!(!rows.contains(&row("tests/notes_helper.py")), "{rows:?}");
}

/// index の写しが書き出さなかった symlink や submodule は、モジュールの候補になりうる。
#[test]
fn staged_opaque_entries_keep_python_module_callers() {
    let absolute = caller("from shop import receipt", "receipt.total(lines)");
    let relative = caller("from . import receipt", "receipt.total(lines)");
    for (path, mode, expected) in [
        (None, "", vec![]),
        (
            Some("shop/receipt/__init__.py"),
            "120000",
            vec!["report.py", "shop/report.py"],
        ),
        (Some("other/shop"), "120000", vec!["report.py"]),
        (Some("vendor/lib"), "160000", vec!["report.py"]),
    ] {
        let repo = repo_with(&[
            ("invoice.py", INVOICE),
            ("shop/__init__.py", ""),
            ("shop/receipt.py", RECEIPT),
            ("shop/report.py", &relative),
            ("report.py", &absolute),
        ]);
        if let Some(path) = path {
            // Git の mode だけを置き、OS の symlink 作成権限に依存させない。
            repo.write("link-target.txt", "../elsewhere");
            let args: &[&str] = if mode == "160000" {
                &["rev-parse", "HEAD"]
            } else {
                &["hash-object", "-w", "link-target.txt"]
            };
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(repo.root())
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            let oid = String::from_utf8(output.stdout).unwrap();
            repo.remove_file("link-target.txt");
            repo.git([
                "update-index",
                "--add",
                "--cacheinfo",
                mode,
                oid.trim(),
                path,
            ]);
            repo.git(["commit", "-m", "opaque entry", "-q"]);
        }
        repo.write("invoice.py", CHANGED_INVOICE);
        repo.git(["add", "invoice.py"]);
        let expected: Vec<_> = expected.into_iter().map(row).collect();
        assert_eq!(hook_impacts(&repo, &["--staged"]), expected, "{path:?}");
    }
}

/// 呼び出す側のフォルダからも root からも見えないモジュールは、`sys.path` や pytest の設定で読まれうる
/// (Issue #827)。
#[test]
fn impact_python_keeps_callers_of_modules_outside_their_own_directories() {
    let main = "import sys\n\nsys.path.insert(0, \"tools\")\n\nfrom jobs.daily import summary\n";
    let module = caller("import invoice", "invoice.total(lines)");
    let name = caller("from invoice import total", "total(lines)");
    let mut wrong = Vec::new();
    for (changed, path, text, config) in [
        (
            "tools/invoice.py",
            "jobs/daily.py",
            &module,
            ("main.py", main),
        ),
        (
            "tools/invoice/__init__.py",
            "jobs/daily.py",
            &module,
            ("main.py", main),
        ),
        (
            "tools/invoice.py",
            "tests/invoice_helper.py",
            &module,
            ("pytest.ini", "[pytest]\npythonpath = tools\n"),
        ),
        // 前から残っていた形。
        (
            "tools/invoice.py",
            "jobs/daily.py",
            &name,
            ("main.py", main),
        ),
        (
            "tools/invoice.py",
            "tools/daily.py",
            &module,
            ("notes.txt", ""),
        ),
        (
            "tools/invoice.py",
            "jobs/daily.py",
            &module,
            ("pyproject.toml", "[project]\nname = \"demo\"\n"),
        ),
    ] {
        let repo = repo_with(&[(changed, INVOICE), (path, text.as_str()), config]);
        repo.write(changed, CHANGED_INVOICE);
        let found = unresolved(&repo, &[]);
        if found != (Some(1), vec![row(path)]) {
            wrong.push((changed, path, config.0, found));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// 同じ名前で読まれうるものが workspace のどこかにあれば残し、無ければ外部のモジュールとみなす。
#[test]
fn impact_python_external_modules_have_no_candidate_in_the_workspace() {
    // git が移動と見分けられるように、変えない行を足す。
    let rest = "\n\ndef discount(prices, rate):\n    lowest = min(prices)\n    highest = max(prices)\n    return (highest - lowest) * rate\n";
    let moved = format!("{INVOICE}{rest}");
    let kept = [
        ("alias", "import invoice as i", "i.total(lines)"),
        ("dotted", "import shop.entry", "shop.entry.total(lines)"),
        ("extension", "import native", "native.total(lines)"),
        ("ignored", "import ledger", "ledger.total(lines)"),
        ("moved", "import notes", "notes.total(lines)"),
        // 配布の設定が `libs/money/src` に付ける名前。
        ("remapped", "import billing", "billing.total(lines)"),
        ("stub", "import typed", "typed.total(lines)"),
    ];
    let external = [
        // 同じ名前のものは、ignore された仮想環境にだけある。
        ("library", "import numpy", "numpy.total(lines)"),
        (
            "dotted_library",
            "import scipy.stats",
            "scipy.stats.total(lines)",
        ),
        // 標準ライブラリの名前は、別の場所の同名のファイルに左右されない。
        ("standard", "import logging", "logging.total(lines)"),
        // 同じ名前のディレクトリに、Python のファイルが無い。
        ("data", "import tables", "tables.total(lines)"),
    ];
    let mut files: Vec<(String, String)> = [
        (".gitignore", "/generated/\n/venv/\n"),
        ("tools/invoice.py", INVOICE),
        ("libs/shop/entry.py", INVOICE),
        ("libs/money/src/__init__.py", INVOICE),
        (
            "libs/money/setup.py",
            "setup(package_dir={'billing': 'src'}, install_requires=['numpy'])\n",
        ),
        ("tools/notes.py", &moved),
        ("tools/native.pyd", ""),
        ("typings/typed.pyi", "def total(prices): ...\n"),
        ("myapp/logging.py", ""),
        ("assets/tables/rows.csv", ""),
    ]
    .map(|(path, text)| (path.to_owned(), text.to_owned()))
    .to_vec();
    for (name, import, call) in kept.iter().chain(&external) {
        files.push((format!("jobs/{name}.py"), caller(import, call)));
    }
    let repo = repo_with(&files);
    write_all(
        &repo,
        &[
            ("generated/ledger.py", INVOICE),
            ("venv/numpy/__init__.py", ""),
        ],
    );
    repo.git(["add", "--force", "generated/ledger.py"]);
    repo.git(["commit", "-m", "tracked but ignored", "-q"]);
    for path in [
        "tools/invoice.py",
        "libs/shop/entry.py",
        "libs/money/src/__init__.py",
        "generated/ledger.py",
    ] {
        repo.write(path, CHANGED_INVOICE);
    }
    repo.git(["mv", "tools/notes.py", "tools/memo.py"]);
    repo.write("tools/memo.py", format!("{CHANGED_INVOICE}{rest}"));

    let expected: Vec<_> = kept
        .iter()
        .map(|(name, ..)| row(&format!("jobs/{name}.py")))
        .collect();
    // 変更したファイルごとに載る行を、1 つにまとめる。
    let unique = |mut rows: Vec<String>| {
        rows.dedup();
        rows
    };
    let (code, rows) = unresolved(&repo, &[]);
    assert_eq!((code, unique(rows)), (Some(1), expected.clone()));
    assert_eq!(unique(hook_impacts(&repo, &[])), expected);
    repo.stage_all();
    assert_eq!(unique(hook_impacts(&repo, &["--staged"])), expected);
}

/// 外部のモジュールから取り込んだ名前と属性は、どの書き方でも、変えた関数を指さない。
#[test]
fn impact_python_names_of_external_modules_are_not_callers() {
    let external = [
        ("name", "from subprocess import total", "total(lines)"),
        ("dotted", "from scipy.stats import total", "total(lines)"),
        (
            "name_value",
            "from subprocess import total",
            "list(map(total, lines))",
        ),
        (
            "value",
            "import subprocess",
            "list(map(subprocess.total, lines))",
        ),
        ("submodule", "import os", "os.path.total(lines)"),
        ("submodule_name", "from os import path", "path.total(lines)"),
        ("nested", "import scipy as sp", "sp.linalg.total(lines)"),
        (
            "nested_name",
            "from torch import nn",
            "nn.functional.total(lines)",
        ),
        // `sys` を読んでも、`sys.path` に足しても、ワークスペースに候補の無いモジュールは外部のまま。
        (
            "arguments",
            "import subprocess, sys",
            "subprocess.total(sys.argv)",
        ),
        (
            "search_path",
            "import subprocess, sys; sys.path.insert(0, 'lib')",
            "subprocess.total(lines)",
        ),
    ];
    let kept = [
        // 同じ名前で読まれうるファイルがある。
        ("vendored", "from vendored import total", "total(lines)"),
        ("child", "from company import total", "total.total(lines)"),
        ("standard", "from queue import total", "total(lines)"),
        (
            "standard_value",
            "import queue",
            "list(map(queue.total, lines))",
        ),
        // `server` を、配備先で `app` という名前にして読むことがある。
        ("renamed", "from app.invoice import total", "total(lines)"),
        (
            "renamed_module",
            "from app import invoice",
            "invoice.total(lines)",
        ),
        // このファイルが、モジュールやその属性を置き換えうる。
        (
            "replaced",
            "import sys; sys.modules['fast'] = ledger; from fast import total",
            "total(lines)",
        ),
        (
            "passed",
            "import subprocess; install(subprocess)",
            "list(map(subprocess.total, lines))",
        ),
        // 利用者が関数を足しうるモジュールと、実行したファイル。
        ("builtins", "import builtins", "builtins.total(lines)"),
        ("main", "from __main__ import total", "total(lines)"),
    ];
    let mut files: Vec<(String, String)> = [
        ("server/invoice.py", INVOICE),
        ("lib/vendored.py", ""),
        ("lib/company/total.py", ""),
        ("lib/queue.py", ""),
        ("web/queue.py", ""),
    ]
    .map(|(path, text)| (path.to_owned(), text.to_owned()))
    .to_vec();
    for (name, import, call) in external.iter().chain(&kept) {
        files.push((format!("jobs/{name}.py"), caller(import, call)));
    }
    let repo = repo_with(&files);
    repo.write("server/invoice.py", CHANGED_INVOICE);
    let mut expected: Vec<_> = kept
        .iter()
        .map(|(name, ..)| row(&format!("jobs/{name}.py")))
        .collect();
    expected.sort();
    assert_eq!(unresolved(&repo, &[]), (Some(1), expected.clone()));
    assert_eq!(hook_impacts(&repo, &[]), expected);
    repo.stage_all();
    assert_eq!(hook_impacts(&repo, &["--staged"]), expected);
}

/// 外部のモジュールから取り込んだ値は、ワークスペースのクラスのオブジェクトでありうる。変えたのがメソッドなら、
/// モジュールと分かる受け手の属性だけを外す。
#[test]
fn impact_python_methods_reached_through_external_values_stay_callers() {
    let ledger = |parameters: &str| {
        format!("class Ledger:\n    def total(self, {parameters}):\n        return 0\n")
    };
    let kept = [
        (
            "name",
            "from flask import current_app",
            "current_app.total(lines)",
        ),
        ("nested", "import flask", "flask.current_app.total(lines)"),
        ("stream", "import sys", "sys.stdout.total(lines)"),
        (
            "value",
            "import flask",
            "list(map(flask.current_app.total, lines))",
        ),
    ];
    let external = [
        ("function", "from subprocess import total", "total(lines)"),
        (
            "module",
            "import subprocess",
            "list(map(subprocess.total, lines))",
        ),
        (
            "submodule",
            "import scipy.stats",
            "list(map(scipy.stats.total, lines))",
        ),
        ("path", "import os", "os.path.total(lines)"),
        ("path_name", "from os import path", "path.total(lines)"),
    ];
    let mut files = vec![("ledger.py".to_owned(), ledger("lines"))];
    for (name, import, call) in kept.iter().chain(&external) {
        files.push((format!("jobs/{name}.py"), caller(import, call)));
    }
    let repo = repo_with(&files);
    repo.write("ledger.py", ledger("lines, tax"));
    let mut expected: Vec<_> = kept
        .iter()
        .map(|(name, ..)| row(&format!("jobs/{name}.py")))
        .collect();
    expected.sort();
    assert_eq!(unresolved(&repo, &[]), (Some(1), expected));
}

/// `api.mod` の判定も、別のフォルダのモジュールを通した呼び出しを、変えたメソッドと無関係とみなさない。
#[test]
fn api_changes_keep_method_callers_through_modules_in_other_directories() {
    let invoice = |parameters: &str, arguments: &str| {
        format!(
            "class Invoice:\n    def total(self, {parameters}):\n        return 0\n\n\ndef summary(prices):\n    invoice = Invoice()\n    return invoice.total({arguments})\n"
        )
    };
    // モジュールをインスタンスに置き換えると、モジュールの属性がメソッドになる。
    let instance =
        "import sys\n\nfrom invoice import Invoice\n\nsys.modules[__name__] = Invoice()\n";
    let repo = repo_with(&[
        (".gitignore", "/generated/\n"),
        ("tools/invoice.py", &invoice("prices", "prices")),
        ("tools/ledger.py", instance),
    ]);
    write_all(&repo, &[("generated/vault.py", instance)]);
    repo.git(["add", "--force", "generated/vault.py"]);
    repo.create_dir_all("jobs");
    for (module, kept) in [
        ("ledger", true),
        // 走査で見つからない差分のファイル。
        ("vault", true),
        ("numpy", false),
    ] {
        repo.write("tools/invoice.py", invoice("prices", "prices"));
        repo.write("generated/vault.py", instance);
        repo.write(
            "jobs/daily.py",
            caller(
                &format!("import {module}"),
                &format!("{module}.total(lines)"),
            ),
        );
        repo.commit_all(module);
        repo.write("tools/invoice.py", invoice("prices, tax", "prices, 1"));
        repo.write("generated/vault.py", format!("# Vault\n{instance}"));
        for args in [&["--git"][..], &["--git", "--staged"]] {
            if args.contains(&"--staged") {
                repo.stage_all();
            }
            let review = repo.run_json("review", args);
            let modified: Vec<_> = review["api_changes"]["modified"]
                .as_array()
                .unwrap()
                .iter()
                .map(|change| change["name"].as_str().unwrap())
                .collect();
            let expected: &[&str] = if kept { &["Invoice.total"] } else { &[] };
            assert_eq!(modified, expected, "{module} {args:?}: {review}");
        }
    }
}
