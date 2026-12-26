//! 別名の import で取り込んだ宣言の利用を、変えた宣言の影響に載せる (Issue #850)。

use super::support::*;

/// 変えるファイルと、変えた後の内容にするための置き換え。
struct Producer {
    path: &'static str,
    before: &'static str,
    edits: &'static [(&'static str, &'static str)],
}

const KOTLIN: Producer = Producer {
    path: "kotlin/shop/Rates.kt",
    before: "package demo.shop

fun convert(amount: Int): Int {
    return amount
}

infix fun Int.scale(percent: Int): Int {
    return this * percent
}

class Rates(val amount: Int) {
    companion object {
        fun of(amount: Int): Int = amount
    }

    class Entry(val amount: Int)
}

object Registry {
    fun lookup(key: Int): Int = key
}
",
    edits: &[
        ("convert(amount: Int)", "convert(amount: Int, percent: Int)"),
        ("scale(percent: Int)", "scale(percent: Long)"),
        ("class Rates", "abstract class Rates"),
        ("of(amount: Int)", "of(amount: Int, percent: Int)"),
        ("class Entry", "abstract class Entry"),
        ("lookup(key: Int)", "lookup(key: Int, base: Int)"),
    ],
};
const JAVA: Producer = Producer {
    path: "kotlin/shop/Money.java",
    before: "package demo.shop;

public class Money {
    public static int parse(int amount) {
        return amount;
    }
}
",
    edits: &[
        ("public class", "public abstract class"),
        ("parse(int amount)", "parse(int amount, int percent)"),
    ],
};
const PHP: Producer = Producer {
    path: "php/rates.php",
    before: "<?php
namespace Demo\\Shop;

function convert(int $amount): int
{
    return $amount;
}

class Rates
{
}

trait Audit
{
}
",
    edits: &[
        ("(int $amount)", "(int $amount, int $percent)"),
        ("class Rates", "abstract class Rates"),
        (
            "trait Audit\n{\n}",
            "trait Audit { abstract public function log(): void; }",
        ),
    ],
};
const ZIG: Producer = Producer {
    path: "zig/rates.zig",
    before: "pub fn convert(amount: u32) u32 {
    return amount;
}

pub const Rates = struct {
    amount: u32,

    pub fn total(amount: u32) u32 {
        return amount;
    }
};
",
    edits: &[
        ("convert(amount: u32)", "convert(amount: u32, percent: u32)"),
        ("Rates = struct", "Rates = extern struct"),
        ("total(amount: u32)", "total(amount: u32, percent: u32)"),
    ],
};
const PYTHON: Producer = Producer {
    path: "python/rates.py",
    before: "class Base:
    pass


class Rates(Base):
    def total(self, amount):
        return amount
",
    edits: &[
        ("Rates(Base)", "Rates(Base, kind=1)"),
        ("(self, amount)", "(self, amount, percent)"),
    ],
};

impl Producer {
    fn after(&self) -> String {
        self.edits
            .iter()
            .fold(self.before.to_owned(), |source, (old, new)| {
                assert_eq!(source.matches(old).count(), 1, "{}: {old}", self.path);
                source.replace(old, new)
            })
    }
}

/// `producers` を変える前の内容で、ほかのファイルとともにコミットし、`producers` だけを変える。
fn changed_repo(producers: &[Producer], others: &[(&str, &str)]) -> TestRepo {
    let repo = TestRepo::new();
    let write = |path: &str, content: &str| {
        repo.create_dir_all(std::path::Path::new(path).parent().unwrap());
        repo.write(path, content);
    };
    for producer in producers {
        write(producer.path, producer.before);
    }
    for (path, content) in others {
        write(path, content);
    }
    repo.init_git();
    repo.commit_all("base");
    for producer in producers {
        repo.write(producer.path, producer.after());
    }
    repo
}

/// `// use <名前>` か `# use <名前>` を付けた行が、その名前の変更の影響に出る。
fn expected(files: &[(&str, &str)]) -> Vec<String> {
    let mut rows: Vec<_> = files
        .iter()
        .flat_map(|(path, content)| {
            (1..).zip(content.lines()).filter_map(move |(row, line)| {
                let (_, symbol) = line
                    .rsplit_once("// use ")
                    .or_else(|| line.rsplit_once("# use "))?;
                Some(format!("{path}:{row} [{symbol}]"))
            })
        })
        .collect();
    rows.sort();
    rows
}

/// `impact` の終了コードと、影響に出た行。
fn impact(repo: &TestRepo, args: &[&str]) -> (i32, Vec<String>) {
    let output = cargo_bin()
        .args(["impact", "--git", "--dir"])
        .arg(repo.root())
        .args(args)
        .output()
        .unwrap();
    let mut rows: Vec<_> = String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter_map(|line| line.trim().strip_prefix("→ "))
        .map(str::to_owned)
        .collect();
    rows.sort();
    (output.status.code().unwrap(), rows)
}

fn assert_uses(producers: &[Producer], files: &[(&str, &str)]) {
    let repo = changed_repo(producers, files);
    let rows = expected(files);
    assert_eq!(impact(&repo, &[]), (i32::from(!rows.is_empty()), rows));
}

/// `context` の `key` の行 (`パス:行番号 [名前]`)。
fn context_rows(context: &serde_json::Value, key: &str) -> Vec<String> {
    let mut rows: Vec<_> = context["changes"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|change| change[key].as_array().into_iter().flatten())
        .map(|caller| {
            format!(
                "{}:{} [{}]",
                caller["path"].as_str().unwrap(),
                caller["line"].as_u64().unwrap() + 1,
                caller["symbols"][0].as_str().unwrap()
            )
        })
        .collect();
    rows.sort();
    rows
}

/// 言語ごとに 1 つずつの、別名で使うファイル。
const REPORTS: [(&str, &str); 4] = [
    (
        "kotlin/web/Report.kt",
        "package demo.web\n\nimport demo.shop.convert as conv\n\nfun report(): Int {\n    return conv(1) // use convert\n}\n",
    ),
    (
        "php/Report.php",
        "<?php\nnamespace App;\n\nuse function Demo\\Shop\\convert as conv;\n\nfunction report(): int\n{\n    return conv(1); // use convert\n}\n",
    ),
    (
        "python/report.py",
        "from rates import Rates as R\n\n\ndef report():\n    return R()  # use Rates\n",
    ),
    (
        "zig/report.zig",
        "const conv = @import(\"rates.zig\").convert;\n\npub fn report() u32 {\n    return conv(1); // use convert\n}\n",
    ),
];

#[test]
fn aliased_imports_report_their_uses_in_impact_context_and_review() {
    let repo = changed_repo(&[KOTLIN, PHP, PYTHON, ZIG], &REPORTS);
    let rows = expected(&REPORTS);
    // `refs` は、書いた綴りの出現だけを返す。
    let refs = repo.run_json("refs", &["--name", "convert"]);
    for row in refs["refs"].as_array().unwrap() {
        let context = row["ctx"].as_str().unwrap();
        assert!(!context.contains("conv(1)"), "{refs}");
    }
    for args in [&[][..], &["--staged"]] {
        if args.contains(&"--staged") {
            repo.stage_all();
        }
        assert_eq!(impact(&repo, args), (1, rows.clone()), "{args:?}");
        let context = repo.run_json("context", &[&["--git"], args].concat());
        assert_eq!(context_rows(&context, "impacted_callers"), rows, "{args:?}");
        // 影響に出す行は、囲む関数の名前を持つ。
        assert!(
            context["changes"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|change| change["impacted_callers"].as_array().unwrap())
                .all(|caller| caller["name"] == "report"),
            "{context}"
        );
        // import の行は情報扱いのまま。
        let imports = context_rows(&context, "informational_callers");
        for (path, line, symbol) in [
            ("kotlin/web/Report.kt", 3, "convert"),
            ("php/Report.php", 4, "convert"),
            ("python/report.py", 1, "Rates"),
            ("zig/report.zig", 1, "convert"),
        ] {
            let row = format!("{path}:{line} [{symbol}]");
            assert!(imports.contains(&row), "{row}: {context}");
        }
        let output = cargo_bin()
            .args(["review", "--git", "--hook", "--dir"])
            .arg(repo.root())
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let hook: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        let mut blocking: Vec<_> = hook["impacts"]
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
        blocking.sort();
        assert_eq!(blocking, rows, "{args:?}: {hook}");
    }
}

/// 対照: 別名の利用を同じ差分で直せば、その行は未解決に出ない。
#[test]
fn aliased_uses_updated_in_the_same_diff_are_resolved() {
    let repo = changed_repo(&[KOTLIN, PHP, PYTHON, ZIG], &REPORTS);
    for (path, content) in REPORTS {
        repo.write(
            path,
            content.replace("(1)", "(1, 2)").replace("R()", "R(1)"),
        );
    }
    assert_eq!(impact(&repo, &[]), (0, vec![]));
}

#[test]
fn kotlin_aliases_report_the_imported_function_or_type() {
    assert_uses(
        &[KOTLIN, JAVA],
        &[
            (
                "kotlin/web/Functions.kt",
                "package demo.web

import demo.shop.convert as conv
import demo.shop.scale as sc
import demo.shop.Money.parse as read
import demo.shop.Rates.Companion.of as make
import demo.shop.Registry.lookup as `find`

val handlers = listOf(::conv) // use convert

class Report(val total: Int = conv(1)) { // use convert
    val taxed = listOf(1, 2).map { conv(it) } // use convert
    val text = \"${conv(3)}\" // use convert

    fun scaled(amount: Int): Int {
        val first = amount.sc(10) // use scale
        return first sc 20 // use scale
    }

    fun made(): Int = make(1) // use of

    fun found(): Int = find(1) // use lookup

    fun parsed(): Int = read(1) // use parse
}
",
            ),
            (
                "kotlin/web/Types.kt",
                "package demo.web

import demo.shop.Money as Cash
import demo.shop.Rates as R
import demo.shop.Rates.Entry as Row

typealias Handler = (R) -> Unit // use Rates

fun report(rates: List<R>): Int { // use Rates
    val first = R(1) // use Rates
    val row: Row? = null // use Entry
    val cash = object : Cash() {} // use Money
    return R.LIMIT // use Rates
}

fun <R> second(items: List<R>): R = items[1]
",
            ),
        ],
    );
}

#[test]
fn kotlin_primary_constructor_changes_only_affect_calls_through_aliases() {
    let producer = Producer {
        edits: &[
            ("Rates(val amount: Int)", "Rates(val amount: String)"),
            ("Entry(val amount: Int)", "Entry(val amount: String)"),
        ],
        ..KOTLIN
    };
    assert_uses(
        &[producer],
        &[(
            "kotlin/web/Types.kt",
            "package demo.web

import demo.shop.Rates as R
import demo.shop.Rates.Entry as Row

typealias Handler = (R) -> Unit
fun report(rates: List<R>): R {
    val row: Row? = null
    val other = Row(2) // use Entry
    return R(1) // use Rates
}
",
        )],
    );
}

#[test]
fn php_aliases_report_the_imported_function_or_type() {
    assert_uses(
        &[PHP],
        &[
            (
                "php/Functions.php",
                "<?php
namespace App;

use function demo\\shop\\CONVERT as conv;
use function Demo\\{Shop\\convert as nested, other};

echo CONV(1); // use convert
$handlers = [conv(...), 'conv']; // use convert
echo nested(2); // use convert
",
            ),
            (
                "php/Types.php",
                "<?php
namespace App;

use Demo\\Shop\\{function convert as conv, Rates as R, Audit as Logs};

#[R] // use Rates
class Report extends R // use Rates
{
    use Logs; // use Audit

    public function show(?R $rates): r // use Rates
    {
        return new R(); // use Rates
    }

    public function total(): int
    {
        $limit = R::LIMIT; // use Rates
        return conv($limit); // use convert
    }
}
",
            ),
        ],
    );
}

#[test]
fn zig_aliases_report_the_declaration_behind_the_path() {
    assert_uses(
        &[ZIG],
        &[
            // 値をそのまま渡すファイル。
            (
                "zig/lib.zig",
                "pub const convert = @import(\"rates.zig\").convert;\npub const shop = @import(\"rates.zig\");\n",
            ),
            (
                "zig/web/report.zig",
                "const lib = @import(\"../lib.zig\");
const conv = @import(\"../rates.zig\").convert;
const passed = @import(\"../lib.zig\").convert;
const R = @import(\"../lib.zig\").shop.Rates;
const picked = if (lib.fast) @import(\"../rates.zig\").convert else lib.slow;
const taxed: R = undefined; // use Rates

pub fn report() u32 {
    const total = @import(\"../rates.zig\").Rates.total;
    const first = conv(1); // use convert
    const second = passed(2); // use convert
    const third = picked(3); // use convert
    return first + second + third + total(4); // use total
}
",
            ),
        ],
    );
}

#[test]
fn python_class_aliases_report_every_read() {
    assert_uses(
        &[PYTHON],
        &[
            ("python/api.py", "from rates import Rates\n"),
            (
                "python/daily.py",
                "from typing import Optional

from api import Rates as Passed
from rates import (
    Rates as R,
)


class Report(R):  # use Rates
    rates: Optional[R] = None  # use Rates


def report(value):
    assert isinstance(value, R)  # use Rates
    return Passed()  # use Rates


def other(R):
    return R()
",
            ),
        ],
    );
}

/// 構文エラーで利用を追い切れないファイルでは、別名の import の行も影響に出す。
#[test]
fn aliased_imports_stay_blocking_in_files_with_syntax_errors() {
    assert_uses(
        &[KOTLIN, PHP, PYTHON, ZIG],
        &[
            (
                "kotlin/web/Broken.kt",
                "package demo.web

import demo.shop.convert as conv // use convert
import demo.other.convert as other
import demo.shop.Rates

fun report(): Int {
    return conv(1) // use convert
}

fun broken( {
",
            ),
            (
                "php/Broken.php",
                "<?php
use function Demo\\Shop\\convert as conv; // use convert
use function Demo\\Other\\convert as other;
use Demo\\Shop\\Rates;

function broken( {
",
            ),
            (
                "python/broken.py",
                "from rates import Rates as R  # use Rates
from other import Rates as Other


def broken(
",
            ),
            (
                "zig/broken.zig",
                "const conv = @import(\"rates.zig\").convert; // use convert
const other = @import(\"other.zig\").convert;

fn broken( {
",
            ),
            ("python/other.py", "class Rates:\n    pass\n"),
            ("zig/other.zig", "pub fn convert() void {}\n"),
        ],
    );
}

/// 対照: 別のパッケージ・名前空間・ファイル・種類の、同じ名前の宣言を別名で取り込む。
#[test]
fn aliases_of_other_declarations_are_not_reported() {
    assert_uses(
        &[KOTLIN, PHP, PYTHON, ZIG],
        &[
            (
                "kotlin/web/Other.kt",
                "package demo.web

import demo.convert as parent
import demo.other.Rates as R
import demo.other.convert as conv
import demo.shop.Cart.Entry as Row
import demo.shop.Rates.Companion.convert as made
import demo.shop.web.convert as child

fun report(rates: R): Int {
    val row = Row(1)
    return parent(1) + conv(2) + child(3) + made(4)
}
",
            ),
            (
                "php/Other.php",
                "<?php
namespace App;

use Demo\\Other\\Rates as R;
use Demo\\Shop\\convert as Converter;
use function Demo\\Other\\convert as conv;
use function Demo\\Shop\\Rates as exchange;
use const Demo\\Shop\\convert as LIMIT;

echo conv(LIMIT), exchange(1), new R(), new Converter();
",
            ),
            ("python/other.py", "class Rates:\n    pass\n"),
            (
                "python/by_other.py",
                "from other import Rates as R\n\nprint(R())\n",
            ),
            (
                "zig/other.zig",
                "pub fn convert(amount: u32) u32 {\n    return amount;\n}\n\npub const Rates = struct {};\n",
            ),
            (
                "zig/by_other.zig",
                "const conv = @import(\"other.zig\").convert;
const passed = @import(\"lib.zig\").convert;
const R = @import(\"other.zig\").Rates;
const wrapped = @import(\"std\").convert;

pub fn report(rates: R) u32 {
    return conv(1) + passed(2) + wrapped(3);
}
",
            ),
            (
                "zig/lib.zig",
                "pub const convert = @import(\"other.zig\").convert;\n",
            ),
        ],
    );
}

/// 対照: 別名と同じ綴りの、メンバー・引数・ほかの宣言の名前と、使わない別名。
#[test]
fn names_spelled_like_an_alias_are_not_reported() {
    let files = [
        (
            "kotlin/web/Names.kt",
            "package demo.web

import demo.shop.convert as conv

enum class Kind { conv, other }

class Report(val conv: Int) {
    fun total(book: Book): Int {
        book.conv(1)
        foo(conv = 1)
        return book.conv + this.conv
    }

    fun other(conv: Int): Int {
        val next = conv + 1
        return next
    }
}
",
        ),
        (
            "kotlin/web/Unused.kt",
            "package demo.web\n\nimport demo.shop.convert as conv\n",
        ),
        (
            "php/Names.php",
            "<?php
namespace App;

use function Demo\\Shop\\convert as conv;

class Report
{
    const conv = 1;

    public function conv(int $conv): int
    {
        foo(conv: $conv);
        return $this->conv(1) + self::conv + \\conv(1);
    }
}
",
        ),
        (
            "php/Unused.php",
            "<?php\nuse function Demo\\Shop\\convert as conv;\n",
        ),
        ("python/unused.py", "from rates import Rates as R\n"),
        (
            "zig/names.zig",
            "const Kind = enum { conv, other };

fn total(book: Book) u32 {
    const conv = @import(\"rates.zig\").convert;
    const kind: Kind = .conv;
    return book.conv(1) + book.conv;
}

fn other(conv: u32) u32 {
    return conv;
}
",
        ),
        (
            "zig/unused.zig",
            "const conv = @import(\"rates.zig\").convert;\n",
        ),
    ];
    assert_uses(&[KOTLIN, PHP, PYTHON, ZIG], &files);
}

/// 対照: 別名の無い import は今までどおり、綴りの同じ利用を出し、import の行は情報扱いにする。
#[test]
fn imports_without_an_alias_keep_their_results() {
    assert_uses(
        &[KOTLIN, PHP, PYTHON, ZIG],
        &[
            (
                "kotlin/web/Plain.kt",
                "package demo.web\n\nimport demo.shop.convert\n\nval total = convert(1) // use convert\n",
            ),
            (
                "kotlin/web/Same.kt",
                "package demo.web\n\nimport demo.shop.convert as convert\n\nval total = convert(1) // use convert\n",
            ),
            (
                "php/Plain.php",
                "<?php\nuse function Demo\\Shop\\convert;\n\necho convert(1); // use convert\n",
            ),
            (
                "python/plain.py",
                "from rates import Rates\n\nprint(Rates())  # use Rates\n",
            ),
            (
                "zig/plain.zig",
                "const convert = @import(\"rates.zig\").convert;\n\nconst total = convert(1); // use convert\n",
            ),
        ],
    );
}

/// 対照: Python のメソッドだけを変えたときは、クラスの別名の利用を出さない。
#[test]
fn python_class_aliases_ignore_changed_methods() {
    const METHOD: Producer = Producer {
        edits: &[("(self, amount)", "(self, amount, percent)")],
        ..PYTHON
    };
    assert_uses(
        &[METHOD],
        &[(
            "python/daily.py",
            "from rates import Rates as R\n\nrates = R()\nprint(rates)\n",
        )],
    );
}
