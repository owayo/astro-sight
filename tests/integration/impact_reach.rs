//! 公開 API ではないが、別のファイルから見える関数・メソッドの影響。見える範囲は言語の規則で決まり、
//! その外にある同名の行は影響に出さない。

use super::support::*;

fn write_all<P: AsRef<str>, T: AsRef<str>>(repo: &TestRepo, files: &[(P, T)]) {
    for (path, text) in files {
        if let Some((directory, _)) = path.as_ref().rsplit_once('/') {
            repo.create_dir_all(directory);
        }
        repo.write(path.as_ref(), text.as_ref());
    }
}

/// `files` をコミットしてから、`changes` のファイルの中の文字列を置き換えたリポジトリ。
fn changed_repo(files: &[(&str, &str)], changes: &[(&str, &str, &str)]) -> TestRepo {
    let repo = TestRepo::new();
    write_all(&repo, files);
    repo.init_git();
    repo.commit_all("base");
    for (path, old, new) in changes {
        let (_, text) = files.iter().find(|(file, _)| file == path).unwrap();
        assert!(text.contains(old), "{path}: {old}");
        repo.write(path, text.replace(old, new));
    }
    repo
}

/// `impact` の終了コードと、未解決に挙がった行 (`report.go:4 [convert]` の形)。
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

fn assert_unresolved(repo: &TestRepo, expected: &[&str]) {
    let mut expected: Vec<_> = expected.iter().map(|row| (*row).to_owned()).collect();
    expected.sort();
    let code = i32::from(!expected.is_empty());
    assert_eq!(unresolved(repo, &[]), (Some(code), expected));
}

/// `path` のうち `// hit` と書いた行を、`impact` の行の形で返す。
fn marked(path: &str, source: &str, name: &str) -> Vec<String> {
    source
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains("// hit"))
        .map(|(index, _)| format!("{path}:{} [{name}]", index + 1))
        .collect()
}

#[test]
fn impact_uses_shebang_for_reference_language() {
    let script = "#!/bin/bash\n/bin/bash ./helper.sh install\n";
    let repo = changed_repo(
        &[
            ("tool.rs", "pub fn install() {}\n"),
            ("postinstall", script),
            ("caller.sh", script),
        ],
        &[("tool.rs", "install()", "install(_target: &str)")],
    );
    let refs = repo.run_json("refs", &["--name", "install"]);
    for path in ["postinstall", "caller.sh"] {
        assert!(
            refs["refs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|hit| hit["path"] == path && hit["ln"] == 1),
            "{refs}"
        );
    }
    assert_unresolved(&repo, &[]);
    let review = repo.run_json("review", &["--git"]);
    let change = &review["impact"]["changes"][0];
    assert_eq!(
        change["signature_changes"][0]["name"], "install",
        "{review}"
    );
    assert!(change.get("impacted_callers").is_none(), "{review}");
}

#[test]
fn impact_keeps_shebang_callers_from_the_same_language() {
    let repo = changed_repo(
        &[
            ("tool.py", "def install():\n    pass\n"),
            (
                "setup",
                "#!/usr/bin/env python3\nfrom tool import install\ninstall()\n",
            ),
            (
                "caller.py",
                "#!/bin/bash\nfrom tool import install\ninstall()\n",
            ),
            ("postinstall", "#!/bin/bash\ninstall\n"),
        ],
        &[("tool.py", "install()", "install(target)")],
    );
    assert_unresolved(&repo, &["setup:3 [install]", "caller.py:3 [install]"]);
}

const GO_RATES: &str = "package shop\n\nfunc convert(amount int) int {\n\treturn amount\n}\n";
const GO_REPORT: &str = "package shop\n\nfunc report() int {\n\treturn convert(1)\n}\n";
const GO_CHANGE: (&str, &str) = ("amount int)", "amount int, percent int)");

/// 言語の規則で見える宣言なら、公開 API でなくても、ほかのファイルの古い呼び出しが影響に出る。
#[test]
fn impact_reports_callers_of_non_public_declarations() {
    let c_source = "static int convert(int amount) {\n    return amount;\n}\n\nint NAME(void) {\n    return convert(1);\n}\n";
    let c_rates = c_source.replace("NAME", "rates");
    let c_report = c_source.replace("NAME", "report");
    let repo = changed_repo(
        &[
            ("go/rates.go", GO_RATES),
            ("go/report.go", GO_REPORT),
            (
                "go/cart.go",
                "package shop\n\ntype cart struct{ id int }\n\nfunc (c cart) settle(amount int) int {\n\treturn amount\n}\n",
            ),
            (
                "go/checkout.go",
                "package shop\n\nfunc checkout(c cart) int {\n\treturn c.settle(1)\n}\n",
            ),
            (
                "swift/Rates.swift",
                "func plainRate(_ amount: Int) -> Int { return amount }\ninternal func internalRate(_ amount: Int) -> Int { return amount }\npackage func packageRate(_ amount: Int) -> Int { return amount }\npublic func publicRate(_ amount: Int) -> Int { return amount }\nclass Cart {\n    func cartRate(_ amount: Int) -> Int { return amount }\n}\n",
            ),
            (
                "swift/Report.swift",
                "func report(_ cart: Cart) -> Int {\n    var sum = plainRate(1)\n    sum += internalRate(1)\n    sum += packageRate(1)\n    sum += publicRate(1)\n    sum += cart.cartRate(1)\n    return sum\n}\n",
            ),
            (
                "python/rates.py",
                "__all__ = [\"listed\"]\n\n\ndef listed(amount):\n    return amount\n\n\ndef unlisted(amount):\n    return amount\n\n\ndef _hidden(amount):\n    return amount\n\n\nclass Loader:\n    def _load(self, amount):\n        return amount\n",
            ),
            (
                "python/report.py",
                "from rates import Loader, _hidden, listed, unlisted\n\n\nclass Special(Loader):\n    def run(self):\n        return self._load(1)\n\n\ndef report():\n    a = listed(1)\n    b = unlisted(1)\n    c = _hidden(1)\n    return a + b + c\n",
            ),
            (
                "php/Rates.php",
                "<?php\nclass Rates {\n    protected function inherited($amount) {\n        return $amount;\n    }\n}\n",
            ),
            (
                "php/Report.php",
                "<?php\nclass Report extends Rates {\n    public function run() {\n        return $this->inherited(1);\n    }\n}\n",
            ),
            (
                "php/Rounding.php",
                "<?php\ntrait Rounding {\n    private function mixedIn($amount) {\n        return $amount;\n    }\n}\n",
            ),
            (
                "php/User.php",
                "<?php\nclass User {\n    use Rounding;\n    public function run() {\n        return $this->mixedIn(1);\n    }\n}\n",
            ),
            ("c/rates.c", &c_rates),
            ("c/report.c", &c_report),
        ],
        &[
            ("go/rates.go", GO_CHANGE.0, GO_CHANGE.1),
            ("go/cart.go", GO_CHANGE.0, GO_CHANGE.1),
            (
                "swift/Rates.swift",
                "amount: Int)",
                "amount: Int, _ percent: Int)",
            ),
            ("python/rates.py", "amount)", "amount, percent)"),
            ("php/Rates.php", "$amount)", "$amount, $percent)"),
            ("php/Rounding.php", "$amount)", "$amount, $percent)"),
        ],
    );
    // 変えたファイルの中の呼び出しは直してあり、別のファイルの `static` 関数は関係ない。
    repo.write(
        "c/rates.c",
        c_rates
            .replace("int amount)", "int amount, int percent)")
            .replace("convert(1)", "convert(1, 2)"),
    );
    assert_unresolved(
        &repo,
        &[
            "go/report.go:4 [convert]",
            "go/checkout.go:4 [settle]",
            "swift/Report.swift:2 [plainRate]",
            "swift/Report.swift:3 [internalRate]",
            "swift/Report.swift:4 [packageRate]",
            "swift/Report.swift:5 [publicRate]",
            "swift/Report.swift:6 [cartRate]",
            "python/report.py:6 [_load]",
            "python/report.py:10 [listed]",
            "python/report.py:11 [unlisted]",
            "python/report.py:12 [_hidden]",
            "php/Report.php:4 [inherited]",
            "php/User.php:5 [mixedIn]",
        ],
    );
}

/// `context` と `review --hook` にも同じ行が出る。公開 API の差分と未使用の判定は変わらない。
#[test]
fn context_and_review_report_non_public_callers_without_api_changes() {
    let unused = "\nfunc unused() {}\n";
    let repo = changed_repo(
        &[
            ("rates.go", &format!("{GO_RATES}{unused}")),
            ("report.go", GO_REPORT),
            (
                "other.go",
                "package shop\n\nfunc other(convert int) int {\n\treturn convert\n}\n",
            ),
        ],
        &[],
    );
    repo.write("rates.go", GO_RATES.replace(GO_CHANGE.0, GO_CHANGE.1));
    let context = repo.run_json("context", &["--git"]);
    let change = &context["changes"][0];
    assert_eq!(change["path"], "rates.go", "{context}");
    assert_eq!(
        change["impacted_callers"],
        serde_json::json!([
            {"path": "report.go", "name": "report", "line": 3, "symbols": ["convert"]}
        ]),
        "{context}"
    );

    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let hook: serde_json::Value =
        serde_json::from_slice(&[output.stdout, output.stderr].concat()).unwrap();
    assert_eq!(
        hook["impacts"][0]["refs"],
        serde_json::json!([{"p": "report.go", "ln": 3, "s": ["convert"]}]),
        "{hook}"
    );
    assert_eq!(hook["impacts"].as_array().unwrap().len(), 1, "{hook}");
    for key in ["api", "dead"] {
        assert!(hook.get(key).is_none(), "{key}: {hook}");
    }

    let review = repo.run_json("review", &["--git"]);
    for key in ["added", "removed", "modified"] {
        assert_eq!(
            review["api_changes"][key],
            serde_json::json!([]),
            "{key}: {review}"
        );
    }
    assert_eq!(review["dead_symbols"], serde_json::json!([]), "{review}");
    // 出現の一覧は、ローカルの引数も返す。
    let refs = repo.run_json("refs", &["--name", "convert"]);
    let mut lines: Vec<_> = refs["refs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| format!("{}:{}", row["path"].as_str().unwrap(), row["ln"]))
        .collect();
    lines.sort();
    assert_eq!(
        lines,
        ["other.go:2", "other.go:3", "rates.go:2", "report.go:3"]
    );
}

const GO_FORMS: &str = "package shop

type row struct {
	total int
	sum   func(total int) (net int)
}

type totals interface {
	total() int
}

func locals(xs []int) int {
	total := total(xs) // hit
	total++
	for _, total := range xs {
		use(total)
	}
	return total
}

func params(total int) int {
	return total
}

func results(xs []int) (total int) {
	total = len(xs)
	return
}

func members(r row, t totals) int {
	r.total = 1
	_ = row{total: 2}
	_ = []row{{total: 3}}
	return r.total + t.total()
}

func literals(xs []int) int {
	double := func(total int) int { return total * 2 }
	if total := double(1); total > 0 {
		use(total)
	}
	switch total := any(xs).(type) {
	case []int:
		use(len(total))
	}
	const tax = 1
	var total = tax
	return total
}

func calls(xs []int) int {
	run(total)               // hit
	defer total(xs)          // hit
	_ = row{total: total(xs)} // hit
	return total(xs) + 1     // hit
}
";

/// 小文字の関数は同じディレクトリの同じパッケージだけから指せる。同じパッケージでも、ローカルの宣言に
/// 隠れた名前・フィールド・複合リテラルのキーは出さない。
#[test]
fn go_function_impact_stays_in_the_package_and_respects_scopes() {
    let total = "package shop\n\nfunc total(xs []int) int {\n\treturn len(xs)\n}\n";
    let user = "package shop\n\nfunc user() int {\n\treturn total(nil)\n}\n";
    let broken = "package shop\n\nfunc broken() {\n\ttotal := 1\n\tuse(total\n}\n";
    let repo = changed_repo(
        &[
            ("shop/total.go", total),
            ("shop/forms.go", GO_FORMS),
            // 構文エラーのあるファイルでは、隠れた名前か決められない。
            ("shop/broken.go", broken),
            // 自分で同じ名前の関数を宣言したファイル (ビルドの条件や、main ごとに分けた実装)。
            (
                "shop/total_windows.go",
                "package shop\n\nfunc total(xs []int) int { return 0 }\n\nfunc local() int {\n\treturn total(nil)\n}\n",
            ),
            // 同じディレクトリの別のパッケージ。
            (
                "shop/gen.go",
                "//go:build ignore\n\npackage main\n\nfunc total(n int) int { return n }\n\nfunc main() {\n\tuse(total(1))\n}\n",
            ),
            // テストの中の呼び出しは、公開の関数と同じく影響に出さない。
            ("shop/total_test.go", user),
            // 同じ名前のパッケージでも、ディレクトリが違えば別物。
            ("internal/shop/total.go", total),
            ("internal/shop/user.go", user),
            ("shop/sub/user.go", user),
            ("user.go", user),
        ],
        &[("shop/total.go", "xs []int)", "xs []int, tax int)")],
    );
    let mut expected = marked("shop/forms.go", GO_FORMS, "total");
    assert_eq!(expected.len(), 5);
    expected.extend(["shop/broken.go:4 [total]", "shop/broken.go:5 [total]"].map(str::to_owned));
    let expected: Vec<_> = expected.iter().map(String::as_str).collect();
    assert_unresolved(&repo, &expected);
}

/// 大文字の関数は、別のパッケージから選択式で呼べる (ドット import があれば裸の名前でも)。自分で同じ
/// 名前の関数を宣言したファイルの裸の名前は、その関数を指す。
#[test]
fn go_exported_function_impact_separates_packages_and_locals() {
    let shop = "package shop\n\nfunc Convert(amount int) int {\n\treturn amount\n}\n";
    let local = "package shop\n\nfunc local(r rates) int {\n\tConvert := Convert(1) // hit\n\tuse(Convert)\n\treturn r.Convert(1) + Row{Convert: 1}.id\n}\n";
    let page = "package web\n\nimport \"example.com/shop\"\n\nfunc page(r shop.Row) int {\n\tuse(r.Convert(1))       // hit\n\treturn shop.Convert(1) // hit\n}\n";
    let dot = "package dot\n\nimport . \"example.com/shop\"\n\nfunc page() int {\n\tuse(Convert(1)) // hit\n\tConvert := 2\n\treturn Convert\n}\n";
    let repo = changed_repo(
        &[
            ("shop/rates.go", shop),
            ("shop/local.go", local),
            ("web/page.go", page),
            (
                "web/own.go",
                "package web\n\nfunc Convert(n int) int { return n }\n\nfunc own() int {\n\treturn Convert(1)\n}\n",
            ),
            ("dot/page.go", dot),
        ],
        &[("shop/rates.go", GO_CHANGE.0, GO_CHANGE.1)],
    );
    let expected = [
        marked("shop/local.go", local, "Convert"),
        marked("web/page.go", page, "Convert"),
        marked("dot/page.go", dot, "Convert"),
    ]
    .concat();
    assert_eq!(expected.len(), 4);
    let expected: Vec<_> = expected.iter().map(String::as_str).collect();
    assert_unresolved(&repo, &expected);
}

/// メソッドを指すのは選択式と、同じ名前を求めるインターフェース。裸の名前とフィールドは指さない。
/// 関数とメソッドを書き換えたときは、変更前の形の呼び出しも出る。
#[test]
fn go_method_impact_uses_selectors_and_follows_kind_changes() {
    let users = "package shop\n\ntype settler interface {\n\tsettle(amount int) int // hit\n}\n\ntype row struct {\n\tsettle int\n}\n\nfunc users(c *cart, s settler) int {\n\tuse(settle(1))\n\tuse(row{settle: 1})\n\tuse(s.settle(1)) // hit\n\treturn c.settle(1) // hit\n}\n";
    let moved = "package shop\n\nfunc moved(r rates) int {\n\tuse(toMethod(1)) // hit\n\treturn r.toMethod(1) // hit\n}\n";
    let repo = changed_repo(
        &[
            (
                "shop/cart.go",
                "package shop\n\ntype cart struct{}\n\nfunc (c *cart) settle(amount int) int {\n\treturn amount\n}\n",
            ),
            ("shop/users.go", users),
            (
                "shop/free.go",
                "package shop\n\nfunc settle(n int) int { return n }\n",
            ),
            (
                "shop/rates.go",
                "package shop\n\ntype rates struct{}\n\nfunc toMethod(amount int) int {\n\treturn amount\n}\n",
            ),
            ("shop/moved.go", moved),
        ],
        &[
            ("shop/cart.go", GO_CHANGE.0, GO_CHANGE.1),
            (
                "shop/rates.go",
                "func toMethod(amount int)",
                "func (r rates) toMethod(amount int, percent int)",
            ),
        ],
    );
    let expected = [
        marked("shop/users.go", users, "settle"),
        marked("shop/moved.go", moved, "toMethod"),
    ]
    .concat();
    assert_eq!(expected.len(), 5);
    let expected: Vec<_> = expected.iter().map(String::as_str).collect();
    assert_unresolved(&repo, &expected);
}

/// index の内容を調べるときも、同じ範囲で絞る。
#[test]
fn go_staged_impact_uses_the_same_scope() {
    let repo = changed_repo(
        &[
            ("shop/rates.go", GO_RATES),
            ("shop/report.go", GO_REPORT),
            ("other/report.go", GO_REPORT),
        ],
        &[("shop/rates.go", GO_CHANGE.0, GO_CHANGE.1)],
    );
    repo.stage_all();
    assert_eq!(
        unresolved(&repo, &["--staged"]),
        (Some(1), vec!["shop/report.go:4 [convert]".to_owned()])
    );
}

/// ファイルの外から見えない宣言を変えても、別のファイルの同名の呼び出しは出ない。
#[test]
fn impact_ignores_names_hidden_in_the_changed_file() {
    let swift = "private func hiddenRate(_ amount: Int) -> Int { return amount }
fileprivate func fileRate(_ amount: Int) -> Int { return amount }
private struct Secret {
    func secretRate(_ amount: Int) -> Int { return amount }
}
extension Secret {
    func extendedRate(_ amount: Int) -> Int { return amount }
}
private extension Cart {
    func extensionRate(_ amount: Int) -> Int { return amount }
}
func outer() -> Int {
    func localRate(_ amount: Int) -> Int { return amount }
    return localRate(1)
}
";
    let python = "class Loader:
    def __mangled(self, amount):
        return amount

    def run(self):
        return self.__mangled(1)


def outer():
    def local(amount):
        return amount

    return local(1)
";
    let php = "<?php
class Rates {
    private function own($amount) {
        return $amount;
    }
    public function run() {
        return new class {
            protected function anonymous($amount) {
                return $amount;
            }
        };
    }
}
";
    let repo = changed_repo(
        &[
            ("swift/Rates.swift", swift),
            // 別のファイルにも、同じ名前の宣言と呼び出しがある。
            ("swift/Other.swift", swift),
            (
                "swift/Report.swift",
                "func report(_ cart: Cart, _ secret: Secret) -> Int {\n    return hiddenRate(1) + fileRate(1) + secret.secretRate(1) + secret.extendedRate(1) + cart.extensionRate(1) + localRate(1)\n}\n",
            ),
            ("python/loader.py", python),
            ("python/other.py", python),
            (
                "python/report.py",
                "from loader import Loader\n\n\nclass Special(Loader):\n    def run(self):\n        return self.__mangled(1) + local(1)\n",
            ),
            ("php/Rates.php", php),
            (
                "php/Report.php",
                "<?php\nclass Report extends Rates {\n    public function run() {\n        return $this->own(1) + $this->anonymous(1);\n    }\n}\n",
            ),
        ],
        &[
            (
                "swift/Rates.swift",
                "amount: Int)",
                "amount: Int, _ percent: Int)",
            ),
            ("php/Rates.php", "$amount)", "$amount, $percent)"),
        ],
    );
    // 変えたファイルの中の呼び出しは直してある。
    repo.write(
        "python/loader.py",
        python
            .replace("amount)", "amount, percent)")
            .replace("(1)", "(1, 2)"),
    );
    assert_unresolved(&repo, &[]);
}

/// Swift の関数を変えたとき、関数を指さない位置の同名の行は出さない。関数を値として渡す形は出る。
#[test]
fn swift_function_impact_ignores_labels_cases_and_local_names() {
    let forms = "enum Kind {
    case convert
    case other(convert: Int)
}

func report(_ rates: Rates, _ kind: Kind, xs: [Int]) -> [Int] {
    render(convert: 1)
    send(.convert)
    if kind == .convert { render(1) }
    switch kind {
    case .convert: render(1)
    case .other(let value): render(value)
    }
    run(#selector(Rates.convert(_:))) // hit
    render(rates.convert(1)) // hit
    let named = Kind.convert // hit
    return xs.map(rates.convert) // hit
}

func locals(_ rates: Rates, xs: [Int], convert: (Int) -> Int) -> Int {
    xs.forEach { convert in render(convert) }
    if let convert = xs.first { render(convert) }
    let total = convert(1)
    return total + rates.convert(2) // hit
}

func shadowed(_ rates: Rates) -> Int {
    let convert = rates.convert(1) // hit
    return convert
}
";
    let rates = "class Rates {\n    func convert(_ amount: Int) -> Int { return amount }\n}\n";
    let expected = marked("Forms.swift", forms, "convert");
    assert_eq!(expected.len(), 6);
    let expected: Vec<_> = expected.iter().map(String::as_str).collect();
    // 公開の関数にも同じ規則が効く。
    for modifier in ["", "public "] {
        let rates = rates
            .replace("class", &format!("{modifier}class"))
            .replace("func", &format!("{modifier}func"));
        let repo = changed_repo(
            &[("Rates.swift", &rates), ("Forms.swift", forms)],
            &[(
                "Rates.swift",
                "amount: Int)",
                "amount: Int, _ percent: Int)",
            )],
        );
        assert_unresolved(&repo, &expected);
    }

    // プロパティを関数に書き換えた変更では、呼び出しでない利用も壊れる。
    let repo = changed_repo(
        &[
            (
                "Rates.swift",
                "class Rates {\n    static var standard: Rates { Rates() }\n}\n",
            ),
            (
                "Report.swift",
                "func report(_ rates: Rates) {\n    send(.standard)\n    send(Rates.standard)\n}\n",
            ),
        ],
        &[(
            "Rates.swift",
            "static var standard: Rates",
            "static func standard(_ amount: Int) -> Rates",
        )],
    );
    assert_unresolved(
        &repo,
        &["Report.swift:2 [standard]", "Report.swift:3 [standard]"],
    );
}

/// メソッドの所有型や Java のコンストラクターと同じ名前の関数を、別の言語で一緒に変えても、呼び出しは残る。
#[test]
fn owner_type_names_are_searched_even_if_another_language_changed_them() {
    let go = (
        "cart.go",
        "package shop\n\nfunc Cart(amount int) int {\n\treturn amount\n}\n",
    );
    let files = [
        go,
        (
            "Cart.swift",
            "public class Cart {\n    public func settle(_ amount: Int) {}\n    func refund(_ amount: Int) {}\n}\n",
        ),
        (
            "Report.swift",
            "func report(_ cart: Cart) {\n    cart.settle(1)\n    cart.refund(1)\n}\n",
        ),
        (
            "Cart.java",
            "public class Cart {\n    public Cart(int amount) {}\n}\n",
        ),
        (
            "Report.java",
            "class Report {\n    Object run() {\n        return new Cart(1);\n    }\n}\n",
        ),
    ];
    let repo = changed_repo(
        &files,
        &[
            (go.0, GO_CHANGE.0, GO_CHANGE.1),
            ("Cart.swift", "amount: Int)", "amount: Int, _ percent: Int)"),
            ("Cart.java", "int amount)", "int amount, int percent)"),
        ],
    );
    assert_unresolved(
        &repo,
        &[
            "Report.java:3 [Cart]",
            "Report.swift:2 [settle]",
            "Report.swift:3 [refund]",
        ],
    );
}

/// 本体を持たない PHP の宣言 (抽象メソッドとインターフェース) も、呼び出し側から見える。
#[test]
fn php_impact_covers_abstract_and_interface_methods() {
    let repo = changed_repo(
        &[
            (
                "Base.php",
                "<?php\nabstract class Base {\n    abstract protected function hook($amount);\n}\n",
            ),
            (
                "Child.php",
                "<?php\nclass Child extends Base {\n    protected function hook($amount) { return $amount; }\n    public function run() {\n        return $this->hook(1);\n    }\n}\n",
            ),
            (
                "Convertible.php",
                "<?php\ninterface Convertible {\n    public function convert($amount);\n}\n",
            ),
            (
                "Report.php",
                "<?php\nfunction report(Convertible $rates) {\n    return $rates->convert(1);\n}\n",
            ),
            // 所有型の名前が無いファイルの同名のメソッドは、公開のメソッドと同じく外す。
            (
                "Other.php",
                "<?php\nfunction other($rates) {\n    return $rates->convert(1) + $rates->hook(1);\n}\n",
            ),
        ],
        &[
            ("Base.php", "$amount)", "$amount, $percent)"),
            ("Convertible.php", "$amount)", "$amount, $percent)"),
        ],
    );
    // 古い引数のままの実装と、その呼び出しを別々に出す。
    assert_unresolved(
        &repo,
        &[
            "Child.php:3 [hook]",
            "Child.php:5 [hook]",
            "Report.php:3 [convert]",
        ],
    );
    repo.write(
        "Child.php",
        "<?php\nclass Child extends Base {\n    protected function hook($amount, $percent) { return $amount; }\n    public function run() {\n        return $this->hook(1, 2);\n    }\n}\n",
    );
    assert_unresolved(&repo, &["Report.php:3 [convert]"]);
}

/// `__init__` のような特殊メソッドはどのクラスも持つので、名前では探さない。同じ名前のクラスを自分で定義した
/// ファイルの `super().__init__()` は、変えたクラスと関係が無い。
#[test]
fn python_special_methods_are_not_searched_by_name() {
    let repo = changed_repo(
        &[
            (
                "cart.py",
                "class Cart(object):\n    def __init__(self, amount):\n        self.amount = amount\n",
            ),
            (
                "order.py",
                "class Base:\n    pass\n\n\nclass Cart(Base):\n    def __init__(self):\n        super().__init__()\n",
            ),
        ],
        &[("cart.py", "amount)", "amount, percent)")],
    );
    assert_unresolved(&repo, &[]);
}

/// 末尾に省略できる引数を足しただけなら、公開の関数と同じく呼び出しを直さなくてよい。
#[test]
fn python_optional_parameters_of_non_public_functions_are_not_blocking() {
    let rates = "def convert(amount):\n    return amount\n\n\ndef _convert(amount):\n    return amount\n\n\nclass Loader:\n    def _load(self, amount):\n        return amount\n\n    def _read(self, amount):\n        return amount\n";
    let report = "from rates import Loader, _convert, convert\n\n\nclass Special(Loader):\n    def run(self):\n        self._load(1)\n        self._read(1)\n        return convert(1) + _convert(1)\n";
    let changed = |load: &str, read: &str| {
        rates
            .replace("convert(amount)", "convert(amount, percent=1)")
            .replace("_load(self, amount)", load)
            .replace("_read(self, amount)", read)
    };
    let repo = changed_repo(&[("rates.py", rates), ("report.py", report)], &[]);
    repo.write(
        "rates.py",
        changed(
            "_load(self, amount, *, strict=False)",
            "_read(self, amount, size=None)",
        ),
    );
    assert_unresolved(&repo, &[]);
    let context = repo.run_json("context", &["--git"]);
    let informational: Vec<_> = context["changes"][0]["informational_callers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|caller| caller["line"].as_u64().unwrap() + 1)
        .collect();
    assert_eq!(informational, [1, 6, 7, 8], "{context}");

    // 必須の引数や、順番の変更は直す必要がある。
    repo.write(
        "rates.py",
        changed(
            "_load(self, amount, strict)",
            "_read(self, size=None, amount=0)",
        ),
    );
    assert_unresolved(&repo, &["report.py:6 [_load]", "report.py:7 [_read]"]);
}

/// C / C++ のソースの `static` 関数は、同じ翻訳単位からだけ指せる。
#[test]
fn c_static_function_impact_stays_in_the_translation_unit() {
    // (変更前の宣言, 変更後の宣言, 変えるファイル, ほかのファイル, 出る行)
    type Case<'a> = (
        &'a str,
        &'a str,
        &'a str,
        &'a [(&'a str, &'a str)],
        &'a [&'a str],
    );
    let own = "static int convert(int amount) {\n    return amount;\n}\n\nint report(void) {\n    return convert(1);\n}\n";
    let caller = "int report(void) {\n    return convert(1);\n}\n";
    let including = "#include \"rates.c\"\n\nint report(void) {\n    return convert(1);\n}\n";
    let (before, after) = (
        "static int convert(int amount)",
        "static int convert(int amount, int percent)",
    );
    let cases: &[Case<'_>] = &[
        (
            before,
            after,
            "rates.c",
            &[("report.c", own), ("other.h", caller)],
            &[],
        ),
        (before, after, "rates.cpp", &[("report.cpp", own)], &[]),
        // ソースを取り込むファイル。
        (
            before,
            after,
            "rates.c",
            &[("main.c", including), ("report.c", own)],
            &["main.c:4 [convert]"],
        ),
        // 2 つのソースを 1 つの翻訳単位にまとめるファイル。
        (
            before,
            after,
            "rates.c",
            &[
                ("all.c", "#include \"rates.c\"\n#include \"report.c\"\n"),
                ("report.c", caller),
            ],
            &["report.c:2 [convert]"],
        ),
        // ヘッダーの `static` 関数は、取り込む側から見える。
        (
            before,
            after,
            "rates.h",
            &[("report.c", caller)],
            &["report.c:2 [convert]"],
        ),
        // `static` を付けた変更では、変更前に見えていた呼び出しが壊れる。
        (
            "int convert(int amount)",
            after,
            "rates.c",
            &[("report.c", caller)],
            &["report.c:2 [convert]"],
        ),
        (
            "int convert(int amount)",
            "int convert(int amount, int percent)",
            "rates.c",
            &[("report.c", caller)],
            &["report.c:2 [convert]"],
        ),
    ];
    for &(before, after, changed, others, expected) in cases {
        let source = format!("{before} {{\n    return amount;\n}}\n");
        let files = [&[(changed, source.as_str())][..], others].concat();
        let repo = changed_repo(&files, &[(changed, before, after)]);
        let rows: Vec<_> = expected.iter().map(|row| (*row).to_owned()).collect();
        assert_eq!(
            unresolved(&repo, &[]),
            (Some(i32::from(!rows.is_empty())), rows),
            "{before} -> {after} ({changed}): {others:?}"
        );
    }
}

/// 公開 API でないメソッドを一緒に変えても、同じ名前の公開の関数・メソッドの呼び出しは残る。
#[test]
fn non_public_methods_do_not_hide_public_callers_of_the_same_name() {
    let repo = changed_repo(
        &[
            (
                "a.php",
                "<?php\nfunction total($amount) {\n    return $amount;\n}\n",
            ),
            (
                "b.php",
                "<?php\nclass Cart {\n    protected function total($amount) {\n        return $amount;\n    }\n}\n",
            ),
            (
                "use.php",
                "<?php\nfunction report() {\n    return total(1);\n}\n",
            ),
            (
                "Rates.swift",
                "public class Rates {\n    public func convert(_ amount: Int) -> Int { return amount }\n}\n",
            ),
            (
                "Zone.swift",
                "class Zone {\n    func convert(_ amount: Int) -> Int { return amount }\n}\n",
            ),
            (
                "Report.swift",
                "func report(_ rates: Rates) -> Int {\n    return rates.convert(1)\n}\n",
            ),
        ],
        &[
            ("a.php", "$amount)", "$amount, $percent)"),
            ("b.php", "$amount)", "$amount, $percent)"),
            (
                "Rates.swift",
                "amount: Int)",
                "amount: Int, _ percent: Int)",
            ),
            ("Zone.swift", "amount: Int)", "amount: Int, _ percent: Int)"),
        ],
    );
    assert_unresolved(&repo, &["use.php:3 [total]", "Report.swift:2 [convert]"]);
}
