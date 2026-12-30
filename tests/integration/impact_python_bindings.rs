//! Python の同名直下関数と属性への書込みの帰属。

use super::support::*;

fn callers(result: &serde_json::Value, path: &str) -> Vec<(String, u64)> {
    result["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["path"] == path)
        .unwrap()["impacted_callers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|caller| {
            (
                caller["path"].as_str().unwrap().to_owned(),
                caller["line"].as_u64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn impact_python_from_import_alias_reports_the_call_and_preserves_refs() {
    let repo = TestRepo::new();
    repo.write("producer.py", "def total(x):\n    return x\n");
    repo.write("other.py", "def total(x):\n    return x\n");
    let runner = "from producer import (\n    total as calculate,\n)\n\ndef run():\n    return (calculate)(1)\n\ndef shadow(calculate):\n    return calculate(1)\n";
    repo.write("runner.py", runner);
    repo.write(
        "elsewhere.py",
        "from other import total as calculate\ncalculate(1)\n",
    );
    repo.write("unicode.py", "from producer import total as calculate\ndef run(ｃalculate=lambda x:x):\n    return calculate(1)\n");
    repo.write(
        "local.py",
        "def run():\n    from producer import total as work\n    return work(2)\n",
    );
    repo.init_git();
    repo.commit_all("base");
    repo.write("producer.py", "def total(x, required):\n    return x\n");
    for args in [&["--git"][..], &["--git", "--staged"][..]] {
        if args.contains(&"--staged") {
            repo.stage_all();
        }
        let context = repo.run_json("context", args);
        let mut actual = callers(&context, "producer.py");
        actual.sort();
        assert_eq!(
            actual,
            [("local.py".into(), 2), ("runner.py".into(), 5)],
            "{context}"
        );
        assert!(
            context["changes"][0]["impacted_callers"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["symbols"][0] == "total" && row["name"] == "run")
        );
        let imports = context["changes"][0]["informational_callers"]
            .as_array()
            .unwrap();
        assert!(
            imports
                .iter()
                .any(|row| row["path"] == "runner.py" && row["line"] == 1)
        );
        let out = cargo_bin()
            .args(["impact", "--dir"])
            .arg(repo.root())
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
    }
    let refs = repo.run_json("refs", &["--name", "total"]);
    let rows = refs["refs"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|row| row["path"] == "runner.py" && row["ln"] == 1)
    );
    assert!(
        !rows
            .iter()
            .any(|row| row["path"] == "runner.py" && row["ln"] == 5)
    );

    repo.write(
        "runner.py",
        runner.replace("(calculate)(1)", "(calculate)(1, 2)"),
    );
    repo.write(
        "local.py",
        "def run():\n    from producer import total as work\n    return work(2, 3)\n",
    );
    let impact = cargo_bin()
        .args(["impact", "--dir"])
        .arg(repo.root())
        .arg("--git")
        .output()
        .unwrap();
    assert!(impact.status.success(), "{impact:?}");

    // 値として使う行は載り、複数行の import は情報扱いのまま変わらない。
    repo.write("runner.py", runner.replace("(calculate)(1)", "calculate"));
    let context = repo.run_json("context", &["--git"]);
    let rows = callers(&context, "producer.py");
    assert!(rows.contains(&("runner.py".into(), 5)), "{context}");
    assert!(!rows.contains(&("runner.py".into(), 1)), "{context}");
}

#[test]
fn impact_python_import_alias_uses_the_evaluation_scope_of_expressions() {
    let repo = TestRepo::new();
    repo.write("producer.py", "def total(x): return x\n");
    let lines = [
        "from producer import total as calculate",
        "def run(other=lambda x: x, handles=()):",
        "    [calculate(x) for x in [1]]",
        "    (lambda: calculate(1))()",
        "    def inner(x=calculate(1)): pass",
        "    [calculate for calculate in [calculate(1)]]",
        "    (lambda calculate: calculate(1))(other)",
        "    [calculate(1) for calculate in handles]",
        "    (lambda calculate=calculate(1): calculate)()",
        "    other.calculate = other",
        "    calculate(1)",
        "    if handles:",
        "        from producer import total as inside",
        "        return inside(1)",
        "    return other(1)",
        "def fallback(other, handles):",
        "    if handles:",
        "        from producer import total as inside",
        "    else:",
        "        inside = other",
        "        return inside(1)",
    ];
    repo.write("runner.py", lines.join("\n"));
    repo.init_git();
    repo.commit_all("base");
    repo.write("producer.py", "def total(x, required): return x\n");
    let context = repo.run_json("context", &["--git"]);
    let mut rows: Vec<_> = callers(&context, "producer.py")
        .into_iter()
        .map(|(_, line)| line)
        .collect();
    rows.sort();
    assert_eq!(rows, [2, 3, 4, 5, 8, 10, 13], "{context}");
}

const RATES: &str = "def convert(amount):\n    return amount * 110 // 100\n";
const VERSIONED: &str = "__version__ = \"1.0\"\n";

/// `module` の `convert` を別名で取り込んで呼ぶファイル。
fn alias_report(module: &str) -> String {
    format!(
        "from {module} import convert as with_tax\n\n\ndef report(amount):\n    return with_tax(amount)\n"
    )
}

fn write_with_parents(repo: &TestRepo, path: &str, content: impl AsRef<[u8]>) {
    repo.create_dir_all(std::path::Path::new(path).parent().unwrap());
    repo.write(path, content);
}

/// `convert` に必須の引数を足す。
fn add_parameter(repo: &TestRepo, path: &str) {
    let content = std::fs::read_to_string(repo.path(path)).unwrap();
    repo.write(path, content.replace("(amount)", "(amount, percent)"));
}

/// 別名で呼ぶファイルと内容、変えるとその `with_tax(amount)` の行が載るファイル。
type AliasUser<'a> = (&'a str, String, &'a [&'a str]);

/// `changed` をまとめて変え、別名の呼び出しの行が `users` のとおりに載るかを確かめる。
fn assert_alias_callers(repo: &TestRepo, changed: &[&str], users: &[AliasUser<'_>]) {
    for (user, content, _) in users {
        write_with_parents(repo, user, content);
    }
    repo.init_git();
    repo.commit_all("base");
    for path in changed {
        add_parameter(repo, path);
    }
    let context = repo.run_json("context", &["--git"]);
    for path in changed {
        let mut expected: Vec<_> = users
            .iter()
            .filter(|(_, _, sources)| sources.contains(path))
            .flat_map(|(user, content, _)| {
                let calls = content.lines().enumerate();
                calls
                    .filter(|(_, line)| line.contains("with_tax(amount)"))
                    .map(|(line, _)| (user.to_string(), line as u64))
            })
            .collect();
        expected.sort();
        let mut actual = callers(&context, path);
        actual.retain(|(caller, _)| users.iter().any(|(user, ..)| user == caller));
        actual.sort();
        assert_eq!(actual, expected, "{path}");
    }
}

#[test]
fn impact_python_alias_call_is_reported_wherever_the_changed_module_lives() {
    let repo = TestRepo::new();
    for (path, content) in [
        ("shop/__init__.py", ""),
        ("store/__init__.py", VERSIONED),
        ("store/web/__init__.py", ""),
        ("services/a/depot/__init__.py", VERSIONED),
    ] {
        write_with_parents(&repo, path, content);
    }
    // 変更するファイルと、それを別名で取り込んで呼ぶファイル。
    let layouts: [(&str, &[(&str, &str)]); 7] = [
        ("fees.py", &[("fee_report.py", "fees")]),
        // スクリプトを並べたフォルダ。
        ("tools/rates.py", &[("tools/daily.py", "rates")]),
        (
            "shop/prices.py",
            &[
                ("shop/daily.py", ".prices"),
                ("shop_report.py", "shop.prices"),
            ],
        ),
        // __init__.py に処理のあるパッケージ。
        (
            "store/stock.py",
            &[
                ("store/daily.py", ".stock"),
                ("store/web/daily.py", "..stock"),
                ("store_report.py", "store.stock"),
            ],
        ),
        // __init__.py の無いパッケージ。
        (
            "market/quotes.py",
            &[
                ("market/daily.py", ".quotes"),
                ("market_report.py", "market.quotes"),
            ],
        ),
        // root でも src でもないフォルダのパッケージ。
        (
            "services/a/depot/goods.py",
            &[
                ("jobs/daily.py", "depot.goods"),
                ("services/a/daily.py", "depot.goods"),
            ],
        ),
        // __init__.py が持つ関数。
        (
            "kiosk/__init__.py",
            &[("kiosk/daily.py", "."), ("kiosk_report.py", "kiosk")],
        ),
    ];
    for (changed, users) in layouts {
        write_with_parents(&repo, changed, RATES);
        for (user, module) in users {
            write_with_parents(&repo, user, alias_report(module));
        }
    }
    repo.init_git();
    repo.commit_all("base");
    for (changed, users) in layouts {
        add_parameter(&repo, changed);
        let expected = users
            .iter()
            .map(|(user, _)| format!("{user}:5 [convert]"))
            .collect();
        assert_eq!(unresolved(&repo), (Some(1), expected), "{changed}");
        repo.write(changed, RATES);
    }
}

#[test]
fn impact_python_alias_call_is_dropped_only_when_another_module_is_read() {
    let repo = TestRepo::new();
    for path in [
        "depot/__init__.py",
        "kit/shop/__init__.py",
        "pack/__init__.py",
        "services/a/shop/__init__.py",
        "web/shop/__init__.py",
    ] {
        write_with_parents(&repo, path, "");
    }
    let changed = [
        "batch/costs.py",
        "costs.py",
        "depot/goods.py",
        "fees.py",
        "jobs/costs.py",
        "jobs/fees.py",
        "pack/fees.py",
        "services/a/depot/goods.py",
        "services/a/shop/rates.py",
        "src/costs.py",
        "tools/rates.py",
    ];
    for path in changed.into_iter().chain([
        "pack/rates.py",
        "services/b/shop/rates.py",
        "tools/myrates.py",
        "tools/old/rates.py",
        "tools/other.py",
        "web/rates.py",
        "web/shop/rates.py",
    ]) {
        write_with_parents(&repo, path, RATES);
    }
    let rates = &["services/a/shop/rates.py", "tools/rates.py"][..];
    let after = |setup: &str, module: &str| format!("{setup}\n{}", alias_report(module));
    let users: [AliasUser<'_>; 23] = [
        ("tools/daily.py", alias_report("rates"), &["tools/rates.py"]),
        (
            "tools/multiline.py",
            alias_report("rates").replace("convert as with_tax", "(\n    convert as with_tax,\n)"),
            &["tools/rates.py"],
        ),
        // 経路の合わないモジュール。
        ("tools/by_other.py", alias_report("other"), &[]),
        ("tools/by_longer_name.py", alias_report("myrates"), &[]),
        (
            "tools/by_deeper_path.py",
            alias_report("tools.old.rates"),
            &[],
        ),
        ("web/by_relative.py", alias_report(".rates"), &[]),
        // 隣のモジュールを先に読む。
        ("web/daily.py", alias_report("rates"), &[]),
        ("web/by_package.py", alias_report("shop.rates"), &[]),
        (
            "web/by_arguments.py",
            after("from sys import argv\n", "rates"),
            &[],
        ),
        // 探す場所を変えるファイルは、隣も root も読むとは限らない。
        (
            "web/by_search_path.py",
            after("import sys\n\nsys.path.insert(0, \"tools\")\n", "rates"),
            rates,
        ),
        (
            "web/by_imported_path.py",
            after(
                "from sys import (\n    argv,\n    path as places,\n)\n\nplaces.insert(0, argv[1])\n",
                "rates",
            ),
            rates,
        ),
        (
            "web/by_star.py",
            after("from sys import *\n\npath.insert(0, \"tools\")\n", "rates"),
            rates,
        ),
        (
            "batch/by_search_path.py",
            after("import sys\n\nsys.path.insert(0, \"pack\")\n", "fees"),
            &["fees.py", "jobs/fees.py", "pack/fees.py"],
        ),
        // パッケージの中のファイル、隣のパッケージに `rates` が無いとき、隣が namespace package のとき。
        ("pack/daily.py", alias_report("rates"), rates),
        (
            "kit/daily.py",
            alias_report("shop.rates"),
            &["services/a/shop/rates.py"],
        ),
        (
            "services/b/daily.py",
            alias_report("shop.rates"),
            &["services/a/shop/rates.py"],
        ),
        // root にもある。隣のものも、スクリプトとして実行すれば読む。
        ("batch/fee_report.py", alias_report("fees"), &["fees.py"]),
        (
            "jobs/fee_report.py",
            alias_report("fees"),
            &["fees.py", "jobs/fees.py"],
        ),
        (
            "pack/fee_report.py",
            alias_report("fees"),
            &["fees.py", "pack/fees.py"],
        ),
        (
            "batch/goods_report.py",
            alias_report("depot.goods"),
            &["depot/goods.py"],
        ),
        (
            "services/a/goods_report.py",
            alias_report("depot.goods"),
            &["depot/goods.py", "services/a/depot/goods.py"],
        ),
        // root と `src` の両方にある。
        (
            "jobs/cost_report.py",
            alias_report("costs"),
            &["costs.py", "jobs/costs.py", "src/costs.py"],
        ),
        (
            "cost_report.py",
            alias_report("costs"),
            &["costs.py", "src/costs.py"],
        ),
    ];
    assert_alias_callers(&repo, &changed, &users);
}

#[test]
fn impact_python_alias_call_needs_no_plain_unique_definition() {
    let indented: String = RATES.lines().map(|line| format!("    {line}\n")).collect();
    let after = |tail: &str| format!("{RATES}\n\n{tail}");
    // `convert` を変えるファイル。どれも `from ... import convert` で取り込める。
    let reported = [
        after("def show(args):\n    print(vars(args))\n"),
        after("def names():\n    return sorted(globals())\n"),
        after("def fill(row, key, value):\n    setattr(row, key, value)\n"),
        after("class Rate:\n    def label(self):\n        return self.__class__.__name__\n"),
        after("class Rate:\n    def dump(self):\n        return dict(self.__dict__)\n"),
        after("class Rate:\n    def __getattr__(self, name):\n        return name\n"),
        after("def first[T](items: list[T]) -> T:\n    return items[0]\n"),
        after("def other():\n    convert = 1\n    return convert\n"),
        after("class Rate:\n    def convert(self, price):\n        return price\n"),
        format!("from typing import *\n\n\n{RATES}"),
        format!("import functools\n\n\n@functools.lru_cache\n{RATES}"),
        format!("import sys\n\nif sys.version_info:\n{indented}"),
        format!("try:\n{indented}except ImportError:\n    convert = None\n"),
        format!("with open(__file__) as source:\n{indented}"),
    ];
    // 同名のほかの定義だけを変えるファイル。`(price)` に引数を足す。
    let dropped = [
        "class Rate:\n    def convert(self, price):\n        return price\n",
        "def outer():\n    def convert(price):\n        return price\n\n    return convert\n",
        "def unrelated(price):\n    return price\n",
    ]
    .map(after);
    let repo = TestRepo::new();
    let changed: Vec<_> = reported
        .iter()
        .map(|content| (content, "amount", true))
        .chain(dropped.iter().map(|content| (content, "price", false)))
        .collect();
    for (index, (content, ..)) in changed.iter().enumerate() {
        repo.write(format!("rates{index}.py"), content);
        repo.write(
            format!("daily{index}.py"),
            alias_report(&format!("rates{index}")),
        );
    }
    repo.init_git();
    repo.commit_all("base");
    for (index, (content, parameter, _)) in changed.iter().enumerate() {
        repo.write(
            format!("rates{index}.py"),
            content.replace(&format!("{parameter})"), &format!("{parameter}, percent)")),
        );
    }
    let context = repo.run_json("context", &["--git"]);
    let wrong: Vec<_> = changed
        .iter()
        .enumerate()
        .filter(|(index, (.., reported))| {
            let user = format!("daily{index}.py");
            let rows = callers(&context, &format!("rates{index}.py"));
            let aliases: Vec<_> = rows
                .iter()
                .filter(|(path, _)| path.starts_with("daily"))
                .collect();
            aliases != reported.then_some(&(user, 4)).as_slice()
        })
        .map(|(_, (content, ..))| content)
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn impact_python_alias_call_is_kept_when_the_import_may_not_run() {
    let repo = TestRepo::new();
    repo.write("rates.py", RATES);
    let using =
        |binding: &str| format!("{binding}\n\ndef report(amount):\n    return with_tax(amount)\n");
    let import = "from rates import convert as with_tax\n";
    let users: [AliasUser<'_>; 7] = [
        (
            "try_both.py",
            using(&format!(
                "try:\n    from fast_rates import convert as with_tax\nexcept ImportError:\n    {import}"
            )),
            &["rates.py"],
        ),
        (
            "try_none.py",
            using(&format!(
                "try:\n    {import}except ImportError:\n    with_tax = None\n"
            )),
            &["rates.py"],
        ),
        (
            "if_block.py",
            using(&format!(
                "import sys\n\nif sys.version_info >= (3, 8):\n    {import}"
            )),
            &["rates.py"],
        ),
        (
            "rebound.py",
            using(&format!("{import}with_tax = print\n")),
            &["rates.py"],
        ),
        // 別のスコープの束縛に隠れている。
        (
            "parameter.py",
            format!("{import}\n\ndef report(amount, with_tax):\n    return with_tax(amount)\n"),
            &[],
        ),
        (
            "local.py",
            format!(
                "{import}\n\ndef report(amount):\n    with_tax = print\n    return with_tax(amount)\n"
            ),
            &[],
        ),
        (
            "inner.py",
            format!(
                "{import}\n\ndef report(amount):\n    def with_tax(value):\n        return value\n\n    return with_tax(amount)\n"
            ),
            &[],
        ),
    ];
    assert_alias_callers(&repo, &["rates.py"], &users);
}

#[test]
fn impact_python_alias_call_follows_the_modules_that_pass_the_function_on() {
    let repo = TestRepo::new();
    let importing = |module: &str| format!("from {module} import convert\n");
    for (path, content) in [
        ("api.py", importing("rates")),
        ("front.py", importing("api")),
        ("other.py", RATES.into()),
        ("outside.py", importing("fast_rates")),
        ("rates.py", RATES.into()),
        ("shop/__init__.py", importing(".prices")),
        ("shop/prices.py", RATES.into()),
        ("store/__init__.py", "from .stock import *\n".into()),
        ("store/stock.py", RATES.into()),
    ] {
        write_with_parents(&repo, path, content);
    }
    let users: [AliasUser<'_>; 6] = [
        ("by_package.py", alias_report("shop"), &["shop/prices.py"]),
        ("by_star.py", alias_report("store"), &["store/stock.py"]),
        ("by_module.py", alias_report("api"), &["rates.py"]),
        ("by_two_modules.py", alias_report("front"), &["rates.py"]),
        // 自分で定義しているモジュールと、外部のパッケージから取り込むモジュール。
        ("by_other.py", alias_report("other"), &[]),
        ("by_outside.py", alias_report("outside"), &[]),
    ];
    assert_alias_callers(
        &repo,
        &["rates.py", "shop/prices.py", "store/stock.py"],
        &users,
    );
}

#[test]
fn impact_python_alias_used_as_a_value_is_reported_like_the_plain_name() {
    // `NAME` を読む行に `# use` を付ける。
    let bodies = [
        "print(NAME(100))  # use\n",
        "print(list(map(NAME, [100, 250])))  # use\n",
        "print(sorted([100, 250], key=NAME))  # use\n",
        "from functools import partial\n\nprint(partial(NAME)(100))  # use\n",
        "def report(amounts, apply=NAME):  # use\n    return [apply(amount) for amount in amounts]\n",
        "taxed = NAME  # use\nprint(taxed(100))\n",
        "HANDLERS = {\"tax\": NAME}  # use\n",
        "def pick():\n    return NAME  # use\n",
        "@NAME  # use\ndef report():\n    pass\n",
        "def report(rate: NAME):  # use\n    return rate\n",
        // 1 行で 2 回使っても、1 回だけ載る。
        "print(NAME(100), NAME)  # use\n",
    ];
    let repo = TestRepo::new();
    repo.write("rates.py", RATES);
    let mut expected = Vec::new();
    for (index, body) in bodies.iter().enumerate() {
        for (name, item) in [("convert", "convert"), ("with_tax", "convert as with_tax")] {
            let path = format!("{name}{index}.py");
            let content = format!("from rates import {item}\n\n{}", body.replace("NAME", name));
            let line = content
                .lines()
                .position(|line| line.ends_with("# use"))
                .unwrap();
            repo.write(&path, content);
            expected.push(format!("{path}:{} [convert]", line + 1));
        }
    }
    repo.init_git();
    repo.commit_all("base");
    add_parameter(&repo, "rates.py");
    expected.sort();
    assert_eq!(unresolved(&repo), (Some(1), expected));
}

#[test]
fn impact_python_alias_that_does_not_read_the_changed_function_is_not_reported() {
    let import = "from rates import convert as with_tax";
    let repo = TestRepo::new();
    repo.write("rates.py", RATES);
    repo.write("other.py", RATES);
    for (index, (import, body)) in [
        (import, "print(\"ready\")\n"),
        // 別のモジュールの同名の関数。
        (
            "from other import convert as with_tax",
            "HANDLERS = {\"tax\": with_tax}\n",
        ),
        // 別の束縛に隠れた名前。
        (
            import,
            "def report(amounts, with_tax):\n    return list(map(with_tax, amounts))\n",
        ),
        (
            import,
            "def report(amounts):\n    with_tax = print\n    return list(map(with_tax, amounts))\n",
        ),
        (import, "with_tax = print\nHANDLERS = {\"tax\": with_tax}\n"),
        (
            import,
            "def with_tax(amount):\n    return amount\n\n\nHANDLERS = {\"tax\": with_tax}\n",
        ),
        // 変数を指さない名前。
        (
            import,
            "def report(book):\n    return map(book.with_tax, book.amounts(with_tax=1))\n",
        ),
        (import, "__all__ = [\"with_tax\"]\n"),
    ]
    .into_iter()
    .enumerate()
    {
        repo.write(format!("daily{index}.py"), format!("{import}\n\n{body}"));
    }
    repo.init_git();
    repo.commit_all("base");
    add_parameter(&repo, "rates.py");
    assert_eq!(unresolved(&repo), (Some(0), vec![]));
}

#[test]
fn impact_python_alias_call_is_the_same_in_review_and_the_index() {
    let repo = TestRepo::new();
    let shop = format!("from .prices import convert\n\n{VERSIONED}");
    for (path, content) in [
        ("shop/__init__.py", shop.as_str()),
        ("shop/prices.py", RATES),
        ("tools/other.py", RATES),
        ("tools/rates.py", RATES),
        ("web/rates.py", RATES),
    ] {
        write_with_parents(&repo, path, content);
    }
    for (path, module) in [
        ("shop/daily.py", ".prices"),
        ("shop_report.py", "shop"),
        ("tools/by_other.py", "other"),
        ("tools/daily.py", "rates"),
        ("web/daily.py", "rates"),
    ] {
        write_with_parents(&repo, path, alias_report(module));
    }
    // 別名を値として使うファイル。
    repo.write(
        "tools/by_value.py",
        "from rates import convert as with_tax\n\nHANDLERS = [with_tax]\n",
    );
    repo.init_git();
    repo.commit_all("base");
    let occurrences = || {
        let refs = repo.run_json("refs", &["--name", "convert"]);
        refs["refs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| ["path", "ln", "col", "kind"].map(|key| row[key].clone()))
            .collect::<Vec<_>>()
    };
    let before = occurrences();
    add_parameter(&repo, "shop/prices.py");
    add_parameter(&repo, "tools/rates.py");
    assert_eq!(occurrences(), before);
    let expected = [
        "shop/daily.py:5 [convert]",
        "shop_report.py:5 [convert]",
        "tools/by_value.py:3 [convert]",
        "tools/daily.py:5 [convert]",
    ];
    for args in [&["--git"][..], &["--git", "--staged"][..]] {
        if args.contains(&"--staged") {
            repo.stage_all();
        }
        let (code, rows) = unresolved_with(&repo, args);
        assert_eq!(code, Some(1), "{args:?}");
        assert_eq!(rows, expected, "{args:?}");
        let output = cargo_bin()
            .args(["review", "--hook", "--dir"])
            .arg(repo.root())
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let hook: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        let mut rows: Vec<_> = hook["impacts"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|change| change["refs"].as_array().unwrap())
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
        assert_eq!(rows, expected, "{args:?}: {hook}");
    }
}

#[test]
fn namespace_lookup_keeps_same_named_local_callers_in_worktree_and_index() {
    let repo = TestRepo::new();
    let producer = "def total(x):\n    return x\n\ndef inside():\n    total = globals()['total']\n    return total(10)\n";
    let runner = "from producer import total\nfrom builtins import getattr as read\n\ndef run():\n    total = globals()['total']\n    return total(20)\n\ndef alias(module, key):\n    total = read(module, key)\n    return total(30)\n\ndef plain():\n    return total(40)\n\ndef local():\n    total = lambda x: x\n    return total(50)\n";
    repo.write("producer.py", producer);
    repo.write("runner.py", runner);
    repo.init_git();
    repo.commit_all("base");
    repo.write(
        "producer.py",
        producer.replace("total(x)", "total(x, required)"),
    );
    for args in [&["--git"][..], &["--git", "--staged"][..]] {
        if args.contains(&"--staged") {
            repo.stage_all();
        }
        let graph = repo.run_json("context", args);
        let actual = callers(&graph, "producer.py");
        for (path, line) in [
            ("producer.py", 5),
            ("runner.py", 5),
            ("runner.py", 9),
            ("runner.py", 12),
        ] {
            assert!(
                actual.contains(&(path.to_owned(), line)),
                "{path}:{line} {graph}"
            );
        }
        assert!(!actual.contains(&("runner.py".to_owned(), 4)), "{graph}");
        assert!(!actual.contains(&("runner.py".to_owned(), 8)), "{graph}");
        assert!(!actual.contains(&("runner.py".to_owned(), 16)), "{graph}");
    }
    let refs = repo.run_json("refs", &["--name", "total"]);
    assert!(
        refs["refs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["path"] == "runner.py" && r["ln"] == 16),
        "{refs}"
    );
}

#[test]
fn impact_python_direct_local_function_and_attribute_write_are_not_callers() {
    for staged in [false, true] {
        let repo = TestRepo::new();
        repo.write("pipeline.py", "def resample():\n    return 0\n");
        repo.write(
            "preprocess.py",
            "def resample():\n    return 1\n\ndef run():\n    return resample()\n",
        );
        repo.write(
            "losses.py",
            "class Loss:\n    def __init__(self, transform):\n        self.resample = transform\n",
        );
        repo.write("consumer.py", "from pipeline import resample\nresample()\n");
        repo.init_git();
        repo.commit_all("initial");
        let refs_before = repo.run_json("refs", &["--name", "resample"]);
        repo.write("pipeline.py", "def resample(required):\n    return 0\n");
        if staged {
            repo.stage_all();
        }
        let args = if staged {
            &["--git", "--staged"][..]
        } else {
            &["--git"][..]
        };
        let context = repo.run_json("context", args);
        let actual = callers(&context, "pipeline.py");
        if staged {
            // caller は作業ツリーから読むため、index の新しい証拠としては使わない。
            assert!(
                actual.iter().any(|(path, _)| path == "preprocess.py"),
                "{context}"
            );
            assert!(
                actual.iter().any(|(path, _)| path == "losses.py"),
                "{context}"
            );
        } else {
            assert_eq!(actual, [("consumer.py".to_owned(), 1)], "{context}");
        }
        let review = repo.run_json("review", args);
        assert_eq!(
            callers(&review["impact"], "pipeline.py"),
            [("consumer.py".to_owned(), 1)],
            "{review}"
        );
        let refs_after = repo.run_json("refs", &["--name", "resample"]);
        let occurrences = |result: &serde_json::Value| {
            result["refs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    (
                        row["path"].clone(),
                        row["ln"].clone(),
                        row["col"].clone(),
                        row["kind"].clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(occurrences(&refs_before), occurrences(&refs_after));
        let output = cargo_bin()
            .args(["impact", "--dir", repo.root().to_str().unwrap()])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("consumer.py"), "{stderr}");
        if !staged {
            assert!(
                !stderr.contains("preprocess.py") && !stderr.contains("losses.py"),
                "{stderr}"
            );
        }

        repo.write(
            "consumer.py",
            "from pipeline import resample\nresample(1)\n",
        );
        if staged {
            repo.stage_all();
        }
        let output = cargo_bin()
            .args(["impact", "--dir", repo.root().to_str().unwrap()])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.success(), !staged, "{output:?}");
    }
}

#[test]
fn impact_python_local_function_proof_preserves_ambiguous_bindings() {
    for consumer in [
        "def resample():\n    return 1\nresample = other\nresample()\n",
        "def resample():\n    return 1\nfrom pipeline import resample\nresample()\n",
        "from pipeline import resample\ndef resample():\n    return 1\nresample()\n",
        "def resample():\n    return 1\ndef resample():\n    return 2\nresample()\n",
        "@decorate\ndef resample():\n    return 1\nresample()\n",
        "if condition:\n    def resample():\n        return 1\nresample()\n",
        "def resample():\n    return 1\nfrom pipeline import *\nresample()\n",
        "def resample():\n    return 1\ndef overwrite():\n    global resample\n    resample = other\nresample()\n",
        "def resample():\n    return 1\nglobals().update(values)\nresample()\n",
        "resample()\ndef resample():\n    return 1\n",
        "def resample():\n    return 1\nresample()\ndef broken(\n",
    ] {
        let repo = TestRepo::new();
        repo.write("pipeline.py", "def resample():\n    return 0\n");
        repo.write("consumer.py", consumer);
        repo.init_git();
        repo.commit_all("initial");
        repo.write("pipeline.py", "def resample(required):\n    return 0\n");
        let context = repo.run_json("context", &["--git"]);
        assert!(
            callers(&context, "pipeline.py")
                .iter()
                .any(|(path, _)| path == "consumer.py"),
            "{consumer}: {context}"
        );
    }
}

#[test]
fn impact_python_attribute_write_proof_preserves_reads_and_non_root_changes() {
    for consumer in [
        "obj.resample(1)\n",
        "callback = obj.resample\n",
        "obj.resample += value\n",
        "from pipeline import resample\nobj.resample = resample\n",
        "obj.resample = value\ndef broken(\n",
    ] {
        let repo = TestRepo::new();
        repo.write("pipeline.py", "def resample():\n    return 0\n");
        repo.write("consumer.py", consumer);
        repo.init_git();
        repo.commit_all("initial");
        repo.write("pipeline.py", "def resample(required):\n    return 0\n");
        let context = repo.run_json("context", &["--git"]);
        assert!(
            !callers(&context, "pipeline.py").is_empty(),
            "{consumer}: {context}"
        );
    }
    for before in [
        "class Service:\n    def resample(self):\n        return 0\n",
        "@decorate\ndef resample():\n    return 0\n",
        "def resample():\n    return 0\nresample = decorate(resample)\n",
    ] {
        let repo = TestRepo::new();
        repo.write("pipeline.py", before);
        repo.write(
            "consumer.py",
            "from pipeline import Service\nobj.resample = value\n",
        );
        repo.init_git();
        repo.commit_all("initial");
        repo.write(
            "pipeline.py",
            before
                .replace("resample(self)", "resample(self, required)")
                .replace("resample()", "resample(required)"),
        );
        let context = repo.run_json("context", &["--git"]);
        assert!(
            !callers(&context, "pipeline.py").is_empty(),
            "{before}: {context}"
        );
    }
}

const INVOICE: &str = "def total(prices):\n    return sum(prices)\n";
const CHANGED_INVOICE: &str = "def total(prices, tax):\n    return sum(prices) + tax\n";
const RECEIPT: &str = "def total(lines):\n    return len(lines)\n\n\ndef summary(lines):\n    return total(lines)\n\n\n";
const ANNOTATED: &str =
    "def names(lines) -> list[str]:\n    return [str(line) for line in lines]\n";

/// `impact --git` の終了コードと、未解決に挙がった行 (`receipt.py:6 [total]` の形)。
fn unresolved(repo: &TestRepo) -> (Option<i32>, Vec<String>) {
    unresolved_with(repo, &["--git"])
}

fn unresolved_with(repo: &TestRepo, args: &[&str]) -> (Option<i32>, Vec<String>) {
    let output = cargo_bin()
        .args(["impact", "--dir"])
        .arg(repo.root())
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

#[test]
fn impact_python_syntax_that_binds_other_names_keeps_the_proof() {
    let tails = [
        ANNOTATED,
        "def names(lines: list[int]):\n    return lines\n",
        "ITEMS: list[int] = []\n",
        "class Box:\n    items: dict[str, int]\n",
        "def names(lines):\n    out: list[int] = list(lines)\n    return out\n",
        "def names(model):\n    return model.eval()\n",
        "def names(lines):\n    if (size := len(lines)) > 3:\n        return size\n    return 0\n",
        "def names(lines):\n    match lines:\n        case 0:\n            return 1\n    return 0\n",
    ];
    let importer = |module: &str| {
        format!(
            "from {module} import total\n\n\ndef summary(lines):\n    return total(lines)\n\n\n"
        )
    };
    let repo = TestRepo::new();
    repo.write("invoice.py", INVOICE);
    for (index, tail) in tails.iter().enumerate() {
        repo.write(format!("local{index}.py"), format!("{RECEIPT}{tail}"));
    }
    // 相対 import では、呼ぶ側と取り込まれる側のどちらに注釈があってもよい。
    repo.create_dir_all("shop");
    repo.write("shop/__init__.py", "");
    repo.write("shop/receipt.py", RECEIPT);
    repo.write("shop/report.py", importer(".receipt") + ANNOTATED);
    repo.write("shop/annotated.py", format!("{RECEIPT}{ANNOTATED}"));
    repo.write("shop/usage.py", importer(".annotated"));
    repo.init_git();
    repo.commit_all("base");
    repo.write("invoice.py", CHANGED_INVOICE);
    assert_eq!(unresolved(&repo), (Some(0), vec![]));
    let review = repo.run_json("review", &["--git"]);
    assert!(
        callers(&review["impact"], "invoice.py").is_empty(),
        "{review}"
    );

    // 変更した関数を import して呼ぶ行は、同じ構文があっても残る。
    repo.write("invoice.py", INVOICE);
    for (index, tail) in tails.iter().enumerate() {
        repo.write(format!("real{index}.py"), importer("invoice") + tail);
    }
    repo.commit_all("import the changed function");
    repo.write("invoice.py", CHANGED_INVOICE);
    let expected = (0..tails.len())
        .map(|index| format!("real{index}.py:5 [total]"))
        .collect();
    assert_eq!(unresolved(&repo), (Some(1), expected));
}

#[test]
fn impact_python_alias_call_survives_annotations_in_the_changed_file() {
    let repo = TestRepo::new();
    repo.write("invoice.py", format!("{INVOICE}\n\n{ANNOTATED}"));
    repo.write(
        "report.py",
        "from invoice import total as t\n\n\ndef summary(lines):\n    return t(lines)\n",
    );
    repo.init_git();
    repo.commit_all("base");
    repo.write("invoice.py", format!("{CHANGED_INVOICE}\n\n{ANNOTATED}"));
    assert_eq!(
        unresolved(&repo),
        (Some(1), vec!["report.py:5 [total]".to_owned()])
    );
}

#[test]
fn impact_python_syntax_that_can_rebind_the_name_keeps_the_caller() {
    let tails = [
        "def first[T](items: T) -> T:\n    return items\n",
        "if (total := other):\n    pass\n",
        "match other:\n    case total:\n        pass\n",
        "match other:\n    case {\"k\": total}:\n        pass\n",
        "match other:\n    case Point(x=total):\n        pass\n",
        "match other:\n    case [*total]:\n        pass\n",
        "match other:\n    case (1 | 2) as total:\n        pass\n",
        "match other:\n    case {**total}:\n        pass\n",
        "builtins.exec(\"total = other\")\n",
        "import builtins as b\n\nb.exec(\"total = other\")\n",
        "__builtins__[\"exec\"](\"total = other\")\n",
        "x: list[exec(\"total = other\")]\n",
        "exec \"total = other\"\n",
        "monkeypatch.setattr(module, \"total\", other)\n",
        "import importlib\n\nimportlib.__import__(\"builtins\").exec(\"total = other\")\n",
    ];
    let repo = TestRepo::new();
    repo.write("invoice.py", INVOICE);
    for (index, tail) in tails.iter().enumerate() {
        repo.write(format!("local{index}.py"), format!("{RECEIPT}{tail}"));
    }
    repo.init_git();
    repo.commit_all("base");
    repo.write("invoice.py", CHANGED_INVOICE);
    let (code, rows) = unresolved(&repo);
    assert_eq!(code, Some(1));
    let excluded: Vec<_> = tails
        .iter()
        .enumerate()
        .filter(|(index, _)| !rows.contains(&format!("local{index}.py:6 [total]")))
        .collect();
    assert!(excluded.is_empty(), "{excluded:?}: {rows:?}");
}

/// `total` を取り込まないファイルの、同じ名前の変数・引数の名前・クラスの属性。どれも変えた関数を指さない。
const OWN_NAMES: [(&str, &str); 14] = [
    (
        "argument",
        "def show(render, n):\n    return render(total=n)\n",
    ),
    ("dict_argument", "def row(n):\n    return dict(total=n)\n"),
    (
        "class_argument",
        "from typing import TypedDict\n\n\nclass Movie(TypedDict, total=False):\n    name: str\n",
    ),
    ("variable", "total = 0\n\n\ndef show():\n    return total\n"),
    (
        "annotated",
        "total: int = 0\n\n\ndef show():\n    return total\n",
    ),
    ("loop", "for total in values:\n    print(total)\n"),
    ("class_attribute", "class Row:\n    total = 0\n"),
    (
        "field",
        "from dataclasses import dataclass\n\n\n@dataclass\nclass Row:\n    total: int\n",
    ),
    (
        "comprehension",
        "SIZES = [total for total in range(3) if total]\n",
    ),
    ("handle", "with opened() as total:\n    print(total)\n"),
    (
        "assigned_result",
        "def show(cart):\n    if (total := len(cart)) > 1:\n        return total\n    return 0\n",
    ),
    (
        "captured",
        "match values:\n    case [total, *_]:\n        print(total)\n",
    ),
    (
        "declared_global",
        "def load():\n    global total\n    total = 1\n\n\ndef show():\n    return total\n",
    ),
    // 同じ名前の属性を引かない `getattr`。
    (
        "other_lookup",
        "total = getattr(args, \"verbose\", None)\nprint(total)\n",
    ),
];

/// 1 行ずつ、`name.py:3 [total]` の形にする。
fn rows_of(files: &[(&str, &str, &[usize])]) -> Vec<String> {
    let mut rows: Vec<_> = files
        .iter()
        .flat_map(|(name, _, lines)| {
            lines
                .iter()
                .map(move |line| format!("{name}.py:{line} [total]"))
        })
        .collect();
    rows.sort();
    rows
}

/// `review --hook` の終了コードと `impacts` に挙がったファイル。
fn hook_impacts(repo: &TestRepo, args: &[&str]) -> (Option<i32>, Vec<String>) {
    let output = cargo_bin()
        .args(["review", "--hook", "--dir"])
        .arg(repo.root())
        .args(args)
        .output()
        .unwrap();
    let text = [output.stdout, output.stderr].concat();
    let hook: serde_json::Value = serde_json::from_slice(&text)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&text)));
    let mut files: Vec<_> = hook["impacts"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|impact| impact["refs"].as_array().unwrap())
        .map(|row| row["p"].as_str().unwrap().to_owned())
        .collect();
    files.sort();
    files.dedup();
    (output.status.code(), files)
}

fn hook_impact_files(repo: &TestRepo, args: &[&str]) -> Vec<String> {
    hook_impacts(repo, args).1
}

const PAINT: &str =
    "class Paint:\n    async def _draw(self, text, dark=False):\n        return text\n";
const PREVIEW: &str = "class Preview:\n    async def _draw(self, size=2):\n        return size\n\n    async def run(self):\n        return await self._draw()\n";

#[test]
fn impact_python_self_calls_are_local_to_their_class() {
    for stale in [false, true] {
        let repo = TestRepo::new();
        let mut paint = PAINT.to_owned();
        if stale {
            paint.push_str(
                "\n    async def run(self):\n        return await self._draw('x', dark=True)\n",
            );
        }
        repo.write("paint.py", &paint);
        repo.write("preview.py", PREVIEW);
        repo.init_git();
        repo.commit_all("base");
        repo.write("paint.py", paint.replace("dark=False", "light=False"));

        let expected = if stale {
            (Some(1), vec!["paint.py:6 [_draw]".to_owned()])
        } else {
            (Some(0), vec![])
        };
        assert_eq!(unresolved(&repo), expected);
        let hook = if stale {
            (Some(1), vec!["paint.py".to_owned()])
        } else {
            (Some(0), vec![])
        };
        assert_eq!(hook_impacts(&repo, &["--git"]), hook);
        let refs = repo.run_json("refs", &["--name", "_draw"]);
        assert!(
            refs["refs"].as_array().unwrap().iter().any(|row| {
                row["path"] == "preview.py" && row["ln"] == 5 && row["kind"] == "ref"
            }),
            "{refs}"
        );

        repo.stage_all();
        repo.write(
            "preview.py",
            PREVIEW.replace("self._draw()", "other._draw()"),
        );
        assert_eq!(hook_impacts(&repo, &["--git", "--staged"]), hook);
    }
}

#[test]
fn impact_python_self_calls_keep_uncertain_owners() {
    let repo = TestRepo::new();
    repo.write("paint.py", PAINT);
    let cases = [
        (
            "inherited",
            "class Preview(Paint):",
            "def run(self): return self._draw()",
        ),
        (
            "decorated",
            "@wrap\nclass Preview:",
            "def run(self): return self._draw()",
        ),
        (
            "static",
            "class Preview:",
            "@staticmethod\n    def run(self): return self._draw()",
        ),
        (
            "rebound",
            "class Preview:",
            "def run(self, other): self = other; return self._draw()",
        ),
        (
            "second",
            "class Preview:",
            "def run(obj, self): return self._draw()",
        ),
        (
            "assigned",
            "class Preview:",
            "def run(self, f): self._draw = f; return self._draw()",
        ),
        (
            "nested",
            "class Preview:",
            "def run(self):\n        def inner(): return self._draw()",
        ),
        (
            "callback",
            "class Preview:",
            "def run(self): return self._draw",
        ),
        (
            "duplicate",
            "class Preview:",
            "def _draw(self): pass\n    def run(self): return self._draw()",
        ),
        (
            "dynamic",
            "class Preview:",
            "def __getattribute__(self, name): pass\n    def run(self): return self._draw()",
        ),
        (
            "mixed",
            "class Preview:",
            "def run(self, other): return self._draw(), other._draw()",
        ),
    ];
    for (file, class, body) in cases {
        repo.write(
            format!("{file}.py"),
            format!("{class}\n    def _draw(self): pass\n    {body}\n"),
        );
    }
    repo.write("plain.py", PREVIEW);
    repo.write(
        "sync.py",
        "class Shape:\n    def run(self):\n        self.size = 2\n        return self._draw()\n    def _draw(self): return self.size\n",
    );
    repo.write(
        "wrapped.py",
        PREVIEW.replace("async def _draw", "@wrap\n    async def _draw"),
    );
    repo.write("missing.py", PREVIEW.replace("def _draw", "def _other"));
    repo.init_git();
    repo.commit_all("base");
    repo.write("paint.py", PAINT.replace("dark=False", "light=False"));
    let mut expected: Vec<_> = cases
        .iter()
        .map(|(file, _, _)| format!("{file}.py"))
        .collect();
    expected.extend(["wrapped.py".to_owned(), "missing.py".to_owned()]);
    expected.sort();
    assert_eq!(hook_impact_files(&repo, &["--git"]), expected);
}

/// 変更元が派生クラスなら、基底クラスから継承した run が派生側の _draw を呼びうる。
#[test]
fn impact_python_self_calls_keep_overrides_in_the_changed_class() {
    let repo = TestRepo::new();
    let derived = PAINT.replace(
        "class Paint:",
        "from preview import Preview\nclass Paint(Preview):",
    );
    repo.write("paint.py", &derived);
    repo.write("preview.py", PREVIEW);
    repo.init_git();
    repo.commit_all("base");
    repo.write("paint.py", derived.replace("dark=False", "light=False"));
    assert_eq!(
        unresolved(&repo),
        (Some(1), vec!["preview.py:6 [_draw]".to_owned()])
    );
}

#[test]
fn impact_python_variables_and_argument_names_are_not_callers() {
    let repo = TestRepo::new();
    repo.write("invoice.py", INVOICE);
    for (name, text) in OWN_NAMES {
        repo.write(format!("{name}.py"), text);
    }
    repo.init_git();
    repo.commit_all("base");
    let occurrences = || {
        let refs = repo.run_json("refs", &["--name", "total", "--token-budget", "unlimited"]);
        refs["refs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| ["path", "ln", "col", "kind"].map(|key| row[key].clone()))
            .collect::<Vec<_>>()
    };
    let before = occurrences();
    for (name, _) in OWN_NAMES {
        let path = format!("{name}.py");
        assert!(before.iter().any(|row| row[0] == path), "{path}");
    }
    repo.write("invoice.py", CHANGED_INVOICE);
    assert_eq!(unresolved(&repo), (Some(0), vec![]));
    assert!(hook_impact_files(&repo, &["--git"]).is_empty());
    assert_eq!(occurrences(), before);
    repo.stage_all();
    assert!(hook_impact_files(&repo, &["--git", "--staged"]).is_empty());
    // 直接の staged 解析は参照を作業ツリーから読むので、この証拠を使わない。
    let (code, rows) = unresolved_with(&repo, &["--git", "--staged"]);
    assert_eq!(code, Some(1));
    for (name, _) in OWN_NAMES {
        assert!(
            rows.iter()
                .any(|row| row.starts_with(&format!("{name}.py:"))),
            "{name}: {rows:?}"
        );
    }

    // 変えた関数を呼ぶ行と、受け手の分からない属性は残る。
    repo.write("invoice.py", INVOICE);
    let real: [(&str, &str, &[usize]); 4] = [
        (
            "real_name",
            "from invoice import total\n\ntotal([1])\n",
            &[3],
        ),
        ("real_star", "from invoice import *\n\ntotal([1])\n", &[3]),
        (
            "real_module",
            "import invoice\n\ninvoice.total([1])\n",
            &[3],
        ),
        (
            "real_receiver",
            "def show(cart):\n    return cart.total()\n",
            &[2],
        ),
    ];
    for (name, text, _) in real {
        repo.write(format!("{name}.py"), text);
    }
    repo.commit_all("call the changed function");
    repo.write("invoice.py", CHANGED_INVOICE);
    assert_eq!(unresolved(&repo), (Some(1), rows_of(&real)));
    let files: Vec<_> = ["module", "name", "receiver", "star"]
        .map(|name| format!("real_{name}.py"))
        .to_vec();
    assert_eq!(hook_impact_files(&repo, &["--git"]), files);
    repo.stage_all();
    assert_eq!(hook_impact_files(&repo, &["--git", "--staged"]), files);
}

/// 変数が変えた関数そのものになりうるか、確かめられないファイル。
#[test]
fn impact_python_variables_that_may_hold_the_function_stay_callers() {
    let kept: [(&str, &str, &[usize]); 17] = [
        ("star", "from invoice import *\n\ntotal = total\n", &[3]),
        (
            "in_try",
            "try:\n    from invoice import total\nexcept ImportError:\n    total = None\n\nprint(total)\n",
            &[4, 6],
        ),
        (
            "in_function",
            "def load():\n    from invoice import total\n\n    return total\n\n\ntotal = 0\n",
            &[4, 7],
        ),
        (
            "renamed_other",
            "from other import size as total\n\ntotal(1)\nprint(total)\n",
            &[3, 4],
        ),
        (
            "exec",
            "exec(\"from invoice import total\")\ntotal = total\n",
            &[2],
        ),
        (
            "globals",
            "import invoice\n\nglobals()[\"total\"] = invoice.total\nprint(total)\n",
            &[3, 4],
        ),
        (
            "argument_value",
            "from invoice import total\n\n\ndef show(render):\n    return render(total=total)\n",
            &[5],
        ),
        (
            "broken",
            "total = 0\nrender(total=1)\n\n\ndef broken(\n",
            &[1, 2],
        ),
        // 関数の値を、同じ名前の変数で渡す。
        (
            "attribute_value",
            "import invoice\n\ntotal = invoice.total\nprint(sorted([[1]], key=total))\n",
            &[3, 4],
        ),
        (
            "loop_value",
            "import invoice\n\nfor total in [invoice.total]:\n    print(sorted([[1]], key=total))\n",
            &[3, 4],
        ),
        (
            "alias_value",
            "from invoice import total as t\n\n\nclass Row:\n    total = staticmethod(t)\n",
            &[5],
        ),
        (
            "looked_up",
            "import invoice\n\ntotal = getattr(invoice, \"total\")\nprint(sorted([[1]], key=total))\n",
            &[4],
        ),
        (
            "matched",
            "import invoice\n\nmatch invoice:\n    case object(total=total):\n        print(sorted([[1]], key=total))\n",
            &[4, 5],
        ),
        (
            "patched",
            "import invoice\nfrom unittest.mock import patch\n\npatch.multiple(invoice, total=len).start()\n",
            &[4],
        ),
        // ノートブックの `%run` は、別のファイルを同じ名前空間で実行する。
        (
            "notebook",
            "# MAGIC %run ./invoice\nscale = 2\ntotal = total\n",
            &[3],
        ),
        // 束縛の無い名前は、実行する側が足すことがある。
        ("unbound", "print(sorted([[1]], key=total))\n", &[1]),
        // 値の出所の分からない変数の呼び出し。
        (
            "called",
            "from plugins import HANDLERS\n\nfor total in HANDLERS:\n    total([1])\n",
            &[4],
        ),
    ];
    let repo = TestRepo::new();
    repo.write("invoice.py", INVOICE);
    for (name, text, _) in kept {
        repo.write(format!("{name}.py"), text);
    }
    repo.init_git();
    repo.commit_all("base");
    repo.write("invoice.py", CHANGED_INVOICE);
    let (code, rows) = unresolved(&repo);
    assert_eq!(code, Some(1));
    let missing: Vec<_> = rows_of(&kept)
        .into_iter()
        .filter(|row| !rows.contains(row))
        .collect();
    assert!(missing.is_empty(), "{missing:?}: {rows:?}");
}

/// 関数の変更前と変更後と、変えたクラスのほかの宣言。`{name}` は、場合ごとに別の名前にする。
struct FunctionChange {
    path: &'static str,
    before: &'static str,
    after: &'static str,
}

/// 場合ごとに、引数の名前と変数だけに同じ名前を使うファイルの行が載るか。
fn callers_of_same_named_names(cases: &[FunctionChange]) -> Vec<bool> {
    let repo = TestRepo::new();
    let named = |text: &str, index: usize| text.replace("total", &format!("total_{index:02}"));
    let path = |index: usize, file: &str| format!("case{index:02}/{file}");
    for (index, case) in cases.iter().enumerate() {
        repo.create_dir_all(path(index, ""));
        repo.write(path(index, case.path), named(case.before, index));
        repo.write(
            path(index, "report.py"),
            named("total = 0\nrender(total=total)\n", index),
        );
    }
    repo.init_git();
    repo.commit_all("base");
    for (index, case) in cases.iter().enumerate() {
        repo.write(path(index, case.path), named(case.after, index));
    }
    let (_, rows) = unresolved(&repo);
    (0..cases.len())
        .map(|index| {
            let lines: Vec<_> = [1, 2]
                .map(|line| {
                    let row = format!("{}:{line} ", path(index, "report.py"));
                    rows.iter().any(|found| found.starts_with(&row))
                })
                .to_vec();
            assert_eq!(lines[0], lines[1], "{index}: {rows:?}");
            lines[0]
        })
        .collect()
}

#[test]
fn impact_python_own_names_need_only_the_function_change() {
    let cases = [
        // 装飾・条件付きの定義・別のスコープの変数があってもよい。
        FunctionChange {
            path: "invoice.py",
            before: "@cached\ndef total(prices):\n    return sum(prices)\n",
            after: "@cached\ndef total(prices, tax):\n    return sum(prices) + tax\n",
        },
        FunctionChange {
            path: "invoice.py",
            before: "if FAST:\n    def total(prices):\n        return sum(prices)\n",
            after: "if FAST:\n    def total(prices, tax):\n        return sum(prices) + tax\n",
        },
        FunctionChange {
            path: "invoice.py",
            before: "def total(prices):\n    return sum(prices)\n\n\ndef show(total):\n    return total\n",
            after: "def total(prices, tax):\n    return sum(prices) + tax\n\n\ndef show(total):\n    return total\n",
        },
        // 変えていないメソッドとフィールド。
        FunctionChange {
            path: "invoice.py",
            before: "class Row:\n    def total(self):\n        return 0\n\n\n# rows\n# rows\n# rows\n# rows\ndef total(prices):\n    return sum(prices)\n",
            after: "class Row:\n    def total(self):\n        return 0\n\n\n# rows\n# rows\n# rows\n# rows\ndef total(prices, tax):\n    return sum(prices) + tax\n",
        },
        FunctionChange {
            path: "invoice.py",
            before: "class Row:\n    total: int = 0\n\n\n# rows\n# rows\n# rows\n# rows\ndef total(prices):\n    return sum(prices)\n",
            after: "class Row:\n    total: int = 0\n\n\n# rows\n# rows\n# rows\n# rows\ndef total(prices, tax):\n    return sum(prices) + tax\n",
        },
    ];
    assert_eq!(callers_of_same_named_names(&cases), [false; 5]);
}

/// 引数の名前は、同じファイルで変えたメソッドの引数やクラスのフィールドを指しうる。
#[test]
fn impact_python_own_names_stay_beside_changed_members() {
    let cases = [
        FunctionChange {
            path: "invoice.py",
            before: "class Row:\n    def total(self):\n        return 0\n\n\ndef total(prices):\n    return sum(prices)\n",
            after: "class Row:\n    def total(self, tax):\n        return tax\n\n\ndef total(prices, tax):\n    return sum(prices) + tax\n",
        },
        FunctionChange {
            path: "invoice.py",
            before: "class Row:\n    total = 0\n\n\ndef total(prices):\n    return sum(prices)\n",
            after: "class Row:\n    total = 1\n\n\ndef total(prices, tax):\n    return sum(prices) + tax\n",
        },
        FunctionChange {
            path: "invoice.py",
            before: "@dataclass\nclass Row:\n    size: int\n    total: int\n\n\ndef total(prices):\n    return sum(prices)\n",
            after: "@dataclass\nclass Row:\n    size: int\n\n\ndef total(prices, tax):\n    return sum(prices) + tax\n",
        },
        FunctionChange {
            path: "invoice.py",
            before: "class total:\n    size = 0\n\n\ndef total(prices):\n    return sum(prices)\n",
            after: "class total:\n    size = 1\n\n\ndef total(prices, tax):\n    return sum(prices) + tax\n",
        },
        // 型スタブの関数は、実装のファイルが自分の変数として読む。
        FunctionChange {
            path: "report.pyi",
            before: "def total(prices: list) -> int: ...\n",
            after: "def total(prices: list, tax: int) -> int: ...\n",
        },
    ];
    assert_eq!(callers_of_same_named_names(&cases), [true; 5]);
}
