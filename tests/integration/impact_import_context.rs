use super::support::*;

#[test]
fn impact_ts_rebound_const_follows_worktree_and_index() {
    let repo = TestRepo::new();
    let producer = "export function retries(): number {\n  return 3;\n}\n";
    let user = "const SERVER = 'http://old';\nexport const PATTERN = `${SERVER}/*`;\n";
    repo.write("config.ts", producer);
    repo.write("build.ts", user);
    repo.init_git();
    repo.commit_all("initial");
    let changed =
        producer.replace("return 3", "return 5") + "export const SERVER = 'https://new';\n";
    let imported = user.replace(
        "const SERVER = 'http://old';",
        "import { SERVER } from './config';",
    );
    repo.write("config.ts", &changed);
    repo.write("build.ts", &imported);
    for staged in [false, true] {
        if staged {
            repo.stage_all();
            repo.write("config.ts", producer);
            repo.write("build.ts", user);
        }
        let hook = review_hook(&repo, staged, 0);
        assert_eq!(hook["blocking_categories"], serde_json::json!([]), "{hook}");
    }
}

#[test]
fn impact_ts_rebound_const_requires_new_export_matching_type_and_exact_import() {
    let repo = TestRepo::new();
    let config = "export function retry() {\n return 3;\n}\n";
    let reader = "const SERVER = 'old';\nexport const base = `${SERVER}`;\n";
    repo.write("config.ts", config);
    repo.write("reader.ts", reader);
    repo.write(
        "unchanged.ts",
        "import { SERVER } from './config';\nconsole.log(SERVER);\n",
    );
    repo.create_dir_all("other");
    repo.write("other/config.ts", "export const SERVER = 'other';\n");
    repo.init_git();
    repo.commit_all("initial");
    for (value, import, proven) in [
        ("'new'", "import { SERVER } from './config';", true),
        ("12", "import { SERVER } from './config';", false),
        ("'new'", "import type { SERVER } from './config';", false),
        ("'new'", "import { type SERVER } from './config';", false),
        ("'new'", "import { SERVER } from './other/config';", false),
    ] {
        repo.write(
            "config.ts",
            config.replace("return 3", "return 4") + &format!("export const SERVER = {value};\n"),
        );
        repo.write("reader.ts", reader.replace("const SERVER = 'old';", import));
        let context = repo.run_json("context", &["--git"]);
        let high = callers(&context, "impacted_callers");
        assert!(high.contains(&("unchanged.ts".to_owned(), 1)), "{context}");
        assert_eq!(
            !high.contains(&("reader.ts".to_owned(), 1)),
            proven,
            "{context}"
        );
        if proven {
            assert!(
                callers(&context, "informational_callers").contains(&("reader.ts".to_owned(), 1)),
                "{context}"
            );
        }
    }
}

#[test]
fn impact_ts_rebound_const_literal_type_and_call_arguments_keep_blocking() {
    let repo = TestRepo::new();
    let config = "export function retry() {\n return 3;\n}\n";
    let before = r#"const SERVER = 'old';
export const link = `/${SERVER}`;
export const pinned: 'old' = SERVER;
function fixed(v: 'old') { return v; }
export const result = fixed(SERVER);
export const pinnedTemplate: '/old' = `/${SERVER}`;
"#;
    repo.write("config.ts", config);
    repo.write("user.ts", before);
    repo.init_git();
    repo.commit_all("initial");
    let changed = config.replace("return 3", "return 4") + "export const SERVER = 'old';\n";
    repo.write("config.ts", &changed);
    repo.write(
        "user.ts",
        before.replace(
            "const SERVER = 'old';",
            "import { SERVER } from './config';",
        ),
    );
    let hook = review_hook(&repo, false, 0);
    assert!(hook["impacts"].is_null(), "{hook}");
    repo.write("config.ts", changed.replace("'old'", "'new'"));
    for staged in [false, true] {
        if staged {
            repo.stage_all();
            repo.write("config.ts", config);
            repo.write("user.ts", before);
        }
        let hook = review_hook(&repo, staged, 1);
        let refs = hook["impacts"][0]["refs"].as_array().unwrap();
        assert_eq!(
            refs.iter()
                .map(|r| r["ln"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            [2, 4, 5],
            "{hook}"
        );
    }
}

fn review_hook(repo: &TestRepo, staged: bool, code: i32) -> serde_json::Value {
    let mut command = cargo_bin();
    command
        .current_dir(repo.root())
        .args(["review", "--dir", ".", "--git", "--hook"]);
    if staged {
        command.arg("--staged");
    }
    let output = command.output().unwrap();
    let hook: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(code), "{hook}");
    hook
}

fn callers(value: &serde_json::Value, bucket: &str) -> Vec<(String, u64)> {
    let mut result: Vec<_> = value["changes"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|change| change[bucket].as_array().cloned().unwrap_or_default())
        .map(|caller| {
            (
                caller["path"].as_str().unwrap().to_owned(),
                caller["line"].as_u64().unwrap(),
            )
        })
        .collect();
    result.sort();
    result
}

#[test]
fn equivalent_named_imports_keep_only_actual_uses_blocking() {
    let repo = TestRepo::new();
    let before = "export const palette = { stable: 1, code: 2 };\nexport function render(text) { return text; }\n";
    repo.init_git();
    repo.write("layout.js", before);
    for (file, imported) in [
        ("plain.js", "palette"),
        ("same.ts", "palette as palette"),
        ("quoted.tsx", "\"palette\" as palette"),
        ("escaped.js", r#""\u0070alette" as palette"#),
    ] {
        repo.write(file, format!("import {{ {imported} }} from './layout';\nimport {{ \"render\" as render }} from './layout';\nexport const a = palette.stable;\nexport const b = palette.code;\nexport const c = render('a');\n"));
    }
    repo.write(
        "renamed.ts",
        "import { palette as other } from './layout';\nexport const b = other.code;\n",
    );
    repo.write(
        "escaped_read.ts",
        "import { palette as palette } from './layout';\nexport const b = \\u0070alette.code;\n",
    );
    repo.commit_all("base");
    repo.write(
        "layout.js",
        before
            .replace("code: 2", "code: 3")
            .replace("render(text)", "render(text, extra)"),
    );
    for staged in [false, true] {
        if staged {
            repo.stage_all();
            repo.write("layout.js", before);
        }
        let args: &[&str] = if staged {
            &["--git", "--staged"]
        } else {
            &["--git"]
        };
        let context = repo.run_json("context", args);
        let blocking = callers(&context, "impacted_callers");
        let info = callers(&context, "informational_callers");
        for file in ["plain.js", "same.ts", "quoted.tsx", "escaped.js"] {
            for line in 0..=2 {
                let site = (file.to_owned(), line);
                assert!(
                    info.contains(&site) && !blocking.contains(&site),
                    "{site:?}: {context}"
                );
            }
            for line in [3, 4] {
                assert!(
                    blocking.contains(&(file.to_owned(), line)),
                    "{file}:{line}: {context}"
                );
            }
        }
        for file in ["renamed.ts", "escaped_read.ts"] {
            assert!(
                blocking.contains(&(file.to_owned(), 0)),
                "{file}: {context}"
            );
        }
    }
}

#[test]
fn impact_rust_import_context_ignores_literal_and_comment_semicolons() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    repo.write("src/lib.rs", "mod internal;\npub mod user;\n");
    repo.write("src/internal.rs", "pub fn helper() -> u8 { 1 }\n");
    repo.write(
        "src/user.rs",
        r##"use crate::internal::helper;
fn show<T>(_: T, _: u8) {}
pub fn run() {
    show("; use fake", helper());
    show(r#"; use fake"#, helper());
    show(';', /*; use fake */ helper());
    show({ /*; use fake */ 1 }, helper());
    { use crate::internal::helper; show("; use fake", helper()); }
    println!("; use {:?}", helper());
}
"##,
    );
    repo.init_git();
    repo.commit_all("initial");
    repo.write(
        "src/internal.rs",
        "pub fn helper(value: u8) -> u8 { value }\n",
    );
    let context = repo.run_json("context", &["--git"]);
    let impacted = callers(&context, "impacted_callers");
    for line in 3..=8 {
        assert!(
            impacted.contains(&("src/user.rs".to_owned(), line)),
            "{context}"
        );
    }
    let informational = callers(&context, "informational_callers");
    assert!(
        informational.contains(&("src/user.rs".to_owned(), 0)),
        "{context}"
    );
    for line in 3..=6 {
        assert!(
            !informational.contains(&("src/user.rs".to_owned(), line)),
            "{context}"
        );
    }
    let output = cargo_bin()
        .args(["impact", "--dir"])
        .arg(repo.root())
        .arg("--git")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", output);
}

#[test]
fn impact_ts_import_context_ignores_literals_and_comments_but_keeps_imports() {
    let repo = TestRepo::new();
    repo.write("api.ts", "export function helper(): number { return 1; }\n");
    repo.write(
        "user.ts",
        r#"import { helper } from "./api";
export { helper };
const show = (...values: unknown[]) => values;
show("; import fake", helper());
show('; export { fake }', helper());
show(`; import fake`, helper());
show(/; import fake/, helper());
show(/*; import fake */ helper());
import { helper as other } from "./api"; show("; import fake", other());
"#,
    );
    repo.init_git();
    repo.commit_all("initial");
    repo.write(
        "api.ts",
        "export function helper(value: number): number { return value; }\n",
    );
    let context = repo.run_json("context", &["--git"]);
    let impacted = callers(&context, "impacted_callers");
    for line in 3..=7 {
        assert!(
            impacted.contains(&("user.ts".to_owned(), line)),
            "{context}"
        );
    }
    let informational = callers(&context, "informational_callers");
    assert!(
        informational.contains(&("user.ts".to_owned(), 0)),
        "{context}"
    );
    assert!(
        informational.contains(&("user.ts".to_owned(), 1)),
        "{context}"
    );
    for line in 3..=7 {
        assert!(
            !informational.contains(&("user.ts".to_owned(), line)),
            "{context}"
        );
    }
}

#[test]
fn renamed_typescript_function_imports_report_only_calls_bound_to_the_changed_export() {
    let repo = TestRepo::new();
    repo.init_git();
    let before = "export function format(text: string): string { return text; }\n";
    repo.write("layout.ts", before);
    repo.write("independent.ts", before);
    repo.write(
        "barrel.ts",
        "export { format as pretty } from './layout.js';\n",
    );
    repo.write("reexport.ts", "import { pretty as other } from './barrel';\nexport const cb: (x: string) => string = other;\n");
    for (path, binding) in [
        ("direct.ts", "format as other"),
        ("quoted.tsx", r#""\u0066ormat" as other"#),
        ("other.mts", "format as o\\u0074her"),
    ] {
        repo.write(path, format!("import {{ {binding} }} from './layout.js';\nexport function run() {{ return (other)('a'); }}\nconst nested = (other: () => number) => other();\nexport const again = other?.('b');\n"));
    }
    repo.write(
        "independent-use.ts",
        "import { format as other } from './independent';\nexport const value = other('a');\n",
    );
    repo.write(
        "unrelated.ts",
        "const other = (text: string) => text;\nexport const value = other('a');\n",
    );
    repo.write("intrinsic.tsx", "import { format as other } from './layout';\ndeclare global { namespace JSX { interface IntrinsicElements { other: unknown } } }\nexport const view = <other/>;\n");
    repo.commit_all("before");
    repo.write(
        "layout.ts",
        before.replace("(text: string)", "(text: string, extra: string)"),
    );
    for staged in [false, true] {
        if staged {
            repo.stage_all();
            repo.write("layout.ts", before);
            repo.write("direct.ts", "// working tree only\n");
        }
        let args: &[&str] = if staged {
            &["--git", "--staged"]
        } else {
            &["--git"]
        };
        let context = repo.run_json("context", args);
        let sites = callers(&context, "impacted_callers");
        assert!(
            !sites.contains(&("intrinsic.tsx".to_owned(), 2)),
            "{context}"
        );
        assert!(sites.contains(&("reexport.ts".to_owned(), 1)), "{context}");
        for file in ["direct.ts", "quoted.tsx", "other.mts"] {
            for line in [1, 3] {
                assert!(
                    sites.contains(&(file.to_owned(), line)),
                    "{file}:{line} {context}"
                );
            }
            assert!(!sites.contains(&(file.to_owned(), 2)), "{context}");
        }
        assert!(
            !sites.iter().any(|(path, line)| path == "unrelated.ts"
                || (path == "independent-use.ts" && *line == 1)),
            "{context}"
        );
        let output = cargo_bin()
            .current_dir(repo.root())
            .args(["impact", "--dir", "."])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
    }
}

/// 利用側の 1 行に期待する扱い。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Site {
    /// 変えた宣言の名前が出ない。
    Other,
    /// 情報扱いの import。
    Import,
    /// blocking の利用。
    Use,
}
use Site::{Import, Other, Use};

/// 引数を足す宣言と、それを使う変更しないファイル。関数と同名のメソッドを同時に変えると、所有する型の名前で
/// 参照を絞る別の規則が働くので、Java と C# のメソッドは関数と違う名前にする。
struct Language {
    producer: &'static str,
    before: &'static str,
    /// 置き換える文字列と、後の文字列。
    edits: &'static [(&'static str, &'static str)],
    consumer: &'static str,
}

impl Language {
    fn after(&self) -> String {
        self.edits
            .iter()
            .fold(self.before.to_owned(), |source, (old, new)| {
                assert!(source.contains(old), "{}: {old}", self.producer);
                source.replacen(old, new, 1)
            })
    }
}

const KOTLIN: Language = Language {
    producer: "Rates.kt",
    before: "package demo\n\nclass Rates\n\nfun convert(amount: Int): Int {\n    return amount\n}\n",
    edits: &[
        ("class Rates", "open class Rates"),
        ("(amount: Int)", "(amount: Int, percent: Int)"),
    ],
    consumer: "Report.kt",
};
const JAVA: Language = Language {
    producer: "Rates.java",
    before: "package demo;\n\npublic class Rates {\n    public static int exchange(int amount) {\n        return amount;\n    }\n}\n",
    edits: &[
        ("public class", "public final class"),
        ("(int amount)", "(int amount, int percent)"),
    ],
    consumer: "Report.java",
};
const PYTHON: Language = Language {
    producer: "rates.py",
    before: "def convert(amount):\n    return amount\n",
    edits: &[("(amount)", "(amount, percent)")],
    consumer: "report.py",
};
const SWIFT: Language = Language {
    producer: "Rates.swift",
    before: "public class Rates {}\n\npublic func convert(_ amount: Int) -> Int {\n    return amount\n}\n",
    edits: &[
        ("public class", "public final class"),
        ("(_ amount: Int)", "(_ amount: Int, _ percent: Int)"),
    ],
    consumer: "Report.swift",
};
const GO: Language = Language {
    producer: "rates.go",
    before: "package rates\n\nfunc Convert(amount int) int {\n\treturn amount\n}\n",
    edits: &[("(amount int)", "(amount int, percent int)")],
    consumer: "report.go",
};
const PHP: Language = Language {
    producer: "Rates.php",
    before: "<?php\nnamespace Demo;\n\ntrait Audit {}\n\nfunction convert(string $amount): string\n{\n    return $amount;\n}\n",
    edits: &[
        (
            "trait Audit {}",
            "trait Audit { abstract public function log(): void; }",
        ),
        ("(string $amount)", "(string $amount, int $percent)"),
    ],
    consumer: "Report.php",
};
const CSHARP: Language = Language {
    producer: "Rates.cs",
    before: "namespace Demo {\n    public class Rates {\n        public static int Exchange(int amount) {\n            return amount;\n        }\n    }\n}\n",
    edits: &[
        ("public class", "public sealed class"),
        ("(int amount)", "(int amount, int percent)"),
    ],
    consumer: "Report.cs",
};
const C: Language = Language {
    producer: "rates.c",
    before: "int convert(int amount) {\n    return amount;\n}\n",
    edits: &[("(int amount)", "(int amount, int percent)")],
    consumer: "report.c",
};
const CPP: Language = Language {
    producer: "rates.cpp",
    before: "int rescale(int amount) {\n    return amount;\n}\n",
    edits: &[("(int amount)", "(int amount, int percent)")],
    consumer: "report.cpp",
};
const ZIG: Language = Language {
    producer: "rates.zig",
    before: "pub fn convert(amount: u32) u32 {\n    return amount;\n}\n",
    edits: &[("(amount: u32)", "(amount: u32, percent: u32)")],
    consumer: "report.zig",
};
const RUBY: Language = Language {
    producer: "rates.rb",
    before: "def convert(amount)\n  amount\nend\n\ndef require(name)\n  name\nend\n",
    edits: &[
        ("(amount)", "(amount, percent)"),
        ("(name)", "(name, version)"),
    ],
    consumer: "report.rb",
};
const BASH: Language = Language {
    producer: "rates.sh",
    before: "convert() {\n  echo \"$1\"\n}\n",
    // 引数を宣言しないので、2 つ目の定義を足して、どちらが使われるかを変える。
    edits: &[
        ("convert() {", "function convert {"),
        ("\n}\n", "\n}\n\nfunction convert {\n  echo \"$2\"\n}\n"),
    ],
    consumer: "report.sh",
};
const JAVASCRIPT: Language = Language {
    producer: "rates.js",
    before: "export function convert(amount) {\n  return amount;\n}\n",
    edits: &[("(amount)", "(amount, percent)")],
    consumer: "report.js",
};

/// 宣言だけを変えて、利用側の各行の扱いと `impact` の終了コードを確かめる。別の言語の宣言は参照の先に
/// ならないので、1 つのリポジトリにまとめて流す。
fn assert_import_sites(cases: &[(Language, &[(Site, &str)])]) {
    let repo = TestRepo::new();
    repo.init_git();
    for (index, (language, lines)) in cases.iter().enumerate() {
        repo.create_dir_all(index.to_string());
        repo.write(format!("{index}/{}", language.producer), language.before);
        let source: String = lines.iter().flat_map(|(_, line)| [line, "\n"]).collect();
        repo.write(format!("{index}/{}", language.consumer), source);
    }
    repo.commit_all("initial");
    for (index, (language, _)) in cases.iter().enumerate() {
        repo.write(format!("{index}/{}", language.producer), language.after());
    }
    let (code, blocking) = impact_lines(&repo);
    let context = repo.run_json("context", &["--git"]);
    let informational = callers(&context, "informational_callers");
    let mut wrong = Vec::new();
    for (index, (language, lines)) in cases.iter().enumerate() {
        let path = format!("{index}/{}", language.consumer);
        for (number, (expected, line)) in (1..).zip(*lines) {
            let actual = if blocking.contains(&format!("{path}:{number}")) {
                Use
            } else if informational.contains(&(path.clone(), number - 1)) {
                Import
            } else {
                Other
            };
            if actual != *expected {
                wrong.push(format!(
                    "{path}:{number} {actual:?} != {expected:?}: {line}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    let blocks = cases
        .iter()
        .flat_map(|(_, lines)| *lines)
        .any(|(site, _)| *site == Use);
    assert_eq!(code, i32::from(blocks));
}

/// `impact` の終了コードと、blocking の行 (`パス:行番号`)。
fn impact_lines(repo: &TestRepo) -> (i32, Vec<String>) {
    let output = cargo_bin()
        .args(["impact", "--git", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    let lines = String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter_map(|line| line.trim().strip_prefix("→ ")?.split(' ').next())
        .map(str::to_owned)
        .collect();
    (output.status.code().unwrap(), lines)
}

/// `require(...)` は JS 以外では普通の関数で、引数の中の呼び出しは import ではない。
#[test]
fn calls_inside_require_arguments_are_blocking_in_every_language() {
    assert_import_sites(&[
        (
            KOTLIN,
            &[
                (Other, "package demo"),
                (Other, "fun report() {"),
                (Use, "    require(convert(1) > 0)"),
                (Other, "}"),
            ],
        ),
        (
            KOTLIN,
            &[
                (Other, "package demo"),
                (Other, "fun report() {"),
                (Use, "    val rate = require(convert(1))"),
                (Use, "    val note = convert(1) // = require(x)"),
                (Use, "    val text = \"@import(x)\" + convert(1)"),
                (Other, "}"),
            ],
        ),
        (
            JAVA,
            &[
                (Other, "class Report {"),
                (Other, "    void run() {"),
                (Use, "        require(Rates.exchange(1));"),
                (Use, "        int rate = require(Rates.exchange(1));"),
                (Other, "    }"),
                (Other, "}"),
            ],
        ),
        (PYTHON, &[(Use, "require(convert(1))")]),
        (PYTHON, &[(Use, "x = require(convert(1))")]),
        (
            SWIFT,
            &[
                (Use, "require(convert(1) > 0)"),
                (Use, "let rate = require(convert(1))"),
            ],
        ),
        (
            GO,
            &[
                (Other, "package app"),
                (Other, "func report() {"),
                (Use, "\trequire(rates.Convert(1))"),
                (Use, "\trate := require(rates.Convert(1))"),
                (Other, "}"),
            ],
        ),
        (
            CSHARP,
            &[
                (Other, "class Report {"),
                (Other, "    void Run() {"),
                (Use, "        require(Rates.Exchange(1));"),
                (Use, "        var rate = require(Rates.Exchange(1));"),
                (Other, "    }"),
                (Other, "}"),
            ],
        ),
        (
            C,
            &[
                (Other, "void report(void) {"),
                (Use, "    require(convert(1));"),
                (Use, "    int rate = require(convert(1));"),
                (Other, "}"),
            ],
        ),
        (
            CPP,
            &[
                (Other, "void report() {"),
                (Use, "    require(rescale(1));"),
                (Use, "    auto rate = require(rescale(1));"),
                (Other, "}"),
            ],
        ),
    ]);
}

/// import の文に見える行でも、パスを組み立てる式・条件・型の中の参照と、import ではない `use` の参照は
/// 普通の利用。
#[test]
fn references_evaluated_on_import_like_lines_are_blocking() {
    assert_import_sites(&[
        (
            PHP,
            &[
                (Other, "<?php"),
                (Other, "namespace Demo;"),
                (Use, "require(convert('a'));"),
                (Use, "require convert('a');"),
                (Use, "require __DIR__ . convert('a');"),
                (Use, "$config = require(convert('a'));"),
                (Other, "$load = function ($path)"),
                (Use, "    use ($base) { return convert($path); };"),
                (Other, "class Report {"),
                (Use, "    use Audit;"),
                (Other, "}"),
            ],
        ),
        (
            RUBY,
            &[
                (Use, "require convert('a')"),
                (Use, "require(convert('a'))"),
                (Use, "require \"#{convert('a')}/x\""),
                (Use, "require 'x' if convert('a')"),
                (Use, "rate = require(convert('a'))"),
                (Use, "use Rack::Thing, convert('a')"),
                (Use, "require :name, String"),
            ],
        ),
        (
            ZIG,
            &[
                (Use, "const rate = @import(\"rates.zig\").convert(1);"),
                (Use, "const base = convert(@import(\"rates.zig\").base);"),
                (
                    Use,
                    "const f: *const fn (u32) u32 = @import(\"rates.zig\").convert;",
                ),
                (Other, "test {"),
                (Use, "    require(convert(1));"),
                (Use, "    const x = require(convert(1));"),
                (Use, "    handler = @import(\"rates.zig\").convert;"),
                (Other, "}"),
            ],
        ),
        (
            BASH,
            &[
                (Use, "require $(convert 1)"),
                (Use, "use $(convert 1)"),
                (Use, "import $(convert 1)"),
                (Use, "source \"$(convert 1)\""),
                (Use, "source ./lib.sh convert"),
            ],
        ),
    ]);
}

/// 対照: 1 行に書いた本物の import は情報扱いのままで、それだけのファイルでは終了コードが 0 になる。
#[test]
fn single_line_imports_stay_informational_in_every_language() {
    assert_import_sites(&[
        (
            KOTLIN,
            &[
                (Other, "package app"),
                (Import, "import demo.convert"),
                (Import, "import demo.convert as other"),
                (Import, "import demo.Rates.*"),
                (Import, "import demo.convert; import demo.Rates"),
            ],
        ),
        (
            JAVA,
            &[
                (Other, "package app;"),
                (Import, "import demo.Rates;"),
                (Import, "import static demo.Rates.*;"),
                (Import, "import static demo.Rates.exchange;"),
            ],
        ),
        (
            PYTHON,
            &[
                (Import, "from rates import convert"),
                (Import, "from rates import convert as other"),
                (Import, "import os; from rates import convert"),
            ],
        ),
        (
            SWIFT,
            &[
                (Import, "import class Demo.Rates"),
                (Import, "import func Demo.convert"),
            ],
        ),
        (
            GO,
            &[
                (Other, "package app"),
                (Import, "import Convert \"example.com/rates\""),
            ],
        ),
        (
            PHP,
            &[
                (Other, "<?php"),
                (Import, "use Demo\\Audit;"),
                (Import, "use function Demo\\convert;"),
                (Import, "use function Demo\\convert as other;"),
                (Import, "use function Demo\\{convert, rate};"),
            ],
        ),
        (C, &[(Import, "#include convert")]),
        (
            CPP,
            &[(Import, "#include rescale"), (Import, "import rescale;")],
        ),
        (
            ZIG,
            &[
                (Import, "const convert = @import(\"rates.zig\").convert;"),
                (Import, "pub const other = @import(\"rates.zig\").convert;"),
                (
                    Import,
                    "const picked = if (fast) @import(\"rates.zig\").convert else @import(\"slow.zig\").convert;",
                ),
                (Other, "const chosen = switch (kind) {"),
                (Import, "    .fast => @import(\"rates.zig\").convert,"),
                (Other, "};"),
                (Other, "test {"),
                (Import, "    _ = @import(\"rates.zig\").convert;"),
                (Other, "}"),
            ],
        ),
        (
            RUBY,
            &[(Import, "require 'json'"), (Import, "require('json')")],
        ),
    ]);
}

/// 対照: import でない関数の引数と、資源の管理や型の別名の `using` は、今までどおり blocking。
#[test]
fn ordinary_calls_and_resource_usings_stay_blocking() {
    assert_import_sites(&[
        (
            KOTLIN,
            &[
                (Import, "import demo.convert"),
                (Other, "fun report() {"),
                (Use, "    check(convert(1) > 0)"),
                (Use, "    val x = requireNotNull(convert(1))"),
                (Other, "}"),
            ],
        ),
        (
            JAVA,
            &[
                (Other, "class Report {"),
                (Use, "    int rate = ensure(Rates.exchange(1));"),
                (Other, "}"),
            ],
        ),
        (
            PYTHON,
            &[
                (Use, "from rates import convert; convert(1)"),
                (Use, "ensure(convert(1))"),
            ],
        ),
        (
            CSHARP,
            &[
                (Use, "using Other = Demo.Rates;"),
                (Other, "class Report {"),
                (Other, "    void Run() {"),
                (Use, "        using var a = Rates.Exchange(1);"),
                (Use, "        using (var b = Rates.Exchange(1)) { }"),
                (Use, "        using Stream c = Rates.Exchange(1);"),
                (Other, "    }"),
                (Other, "}"),
            ],
        ),
    ]);
}

/// 折り返した import や、行頭が import の文でない書き方も、構文木で確かめて情報扱いにする。
#[test]
fn wrapped_and_prefixed_imports_are_informational() {
    assert_import_sites(&[
        (
            JAVA,
            &[
                (Other, "import static demo"),
                (Import, "    .Rates"),
                (Import, "    .exchange;"),
            ],
        ),
        (
            PYTHON,
            &[
                (Other, "from rates import ("),
                (Import, "    convert,"),
                (Other, ")"),
                (Import, "if True: from rates import convert"),
            ],
        ),
        (SWIFT, &[(Import, "@testable import class Demo.Rates")]),
        (
            GO,
            &[
                (Other, "package app"),
                (Other, "import ("),
                (Import, "\tConvert \"example.com/rates\""),
                (Other, ")"),
            ],
        ),
        (
            PHP,
            &[
                (Other, "<?php"),
                (Other, "use function Demo\\{"),
                (Import, "    convert,"),
                (Other, "    rate"),
                (Other, "};"),
            ],
        ),
        (
            CSHARP,
            &[
                (Import, "global using static Demo.Rates;"),
                (Import, "using static Demo.Rates;"),
            ],
        ),
        (
            ZIG,
            &[
                (Other, "const other ="),
                (Other, "    @import(\"rates.zig\")"),
                (Import, "    .convert;"),
            ],
        ),
        (BASH, &[(Import, "source convert"), (Import, ". convert")]),
    ]);
}

/// 構文エラーのあるファイルは行の文字列で判定するが、使うのはその言語の規則だけにする。
#[test]
fn files_with_syntax_errors_use_the_import_rules_of_their_language() {
    assert_import_sites(&[
        (
            KOTLIN,
            &[
                (Import, "import demo.convert"),
                (Other, "fun report() {"),
                (Use, "    require(convert(1) > 0)"),
                (Other, "}"),
                (Other, "fun broken( {"),
            ],
        ),
        (
            PYTHON,
            &[
                (Import, "from rates import convert"),
                (Use, "x = require(convert(1))"),
                (Other, "def broken(:"),
            ],
        ),
        (
            PHP,
            &[
                (Other, "<?php"),
                (Import, "use function Demo\\convert;"),
                (Use, "require convert('a');"),
                (Other, "function broken( {"),
            ],
        ),
        (
            ZIG,
            &[
                (Import, "const convert = @import(\"rates.zig\").convert;"),
                (Use, "const rate = @import(\"rates.zig\").convert(1);"),
                (Other, "fn broken( {"),
            ],
        ),
        (
            RUBY,
            &[
                (Import, "require 'json'"),
                (Use, "require convert('a')"),
                (Other, "def broken("),
            ],
        ),
    ]);
}

/// 拡張子の無いスクリプトは、shebang の言語の規則で判定する。
#[test]
fn scripts_without_an_extension_use_the_language_of_the_shebang() {
    assert_import_sites(&[
        (
            Language {
                consumer: "report",
                ..PYTHON
            },
            &[
                (Other, "#!/usr/bin/env python3"),
                (Import, "from rates import convert"),
                (Use, "require(convert(1))"),
            ],
        ),
        (
            Language {
                consumer: "report",
                ..JAVASCRIPT
            },
            &[
                (Other, "#!/usr/bin/env node"),
                (Import, "import { convert } from './rates.js';"),
                (Use, "const rate = require('./rates.js').convert(1);"),
            ],
        ),
    ]);
}

/// Kotlin の `require(...)` の中の呼び出しで、`impact` と Stop hook の `review` が止まる。
#[test]
fn impact_and_review_hook_block_on_calls_inside_kotlin_require() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write(KOTLIN.producer, KOTLIN.before);
    repo.write(
        "Report.kt",
        "import demo.convert\n\nfun report() {\n    require(convert(1) > 0)\n}\n",
    );
    repo.commit_all("initial");
    repo.write(KOTLIN.producer, KOTLIN.after());
    assert_eq!(impact_lines(&repo), (1, vec!["Report.kt:4".to_owned()]));
    let hook = review_hook(&repo, false, 1);
    let lines = |key: &str| -> Vec<u64> {
        hook[key]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|impact| impact["refs"].as_array().unwrap())
            .map(|site| site["ln"].as_u64().unwrap())
            .collect()
    };
    assert_eq!(lines("impacts"), [3], "{hook}");
    assert_eq!(lines("impact_info"), [0], "{hook}");
}
