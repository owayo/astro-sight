//! 無関係な `include!` があっても、Rust の非公開の関数の変更で名指せない同名の参照を出さない
//! (Issue #744)。
//!
//! 引数が 1 つの文字列リテラルの組み込みの `include!` は、取り込む中身 (入れ子を含む) に決められない
//! 取り込み・`#[path]`・外部の子モジュール・マクロの定義が無ければ、中身をその位置に書いたのと同じに
//! 扱う。変更元が別のファイルを取り込む場合や、変更元やその子を別の場所に取り込む場合は呼び出しの候補を残す。

mod items;

use super::support::*;

/// `files` をコミットしてから `changes` を作業ツリーに書いたリポジトリ。
fn changed_repo(files: &[(&str, &str)], changes: &[(&str, &str)]) -> TestRepo {
    let repo = TestRepo::new();
    for (path, content) in files {
        if let Some(parent) = std::path::Path::new(path).parent() {
            repo.create_dir_all(parent);
        }
        repo.write(path, content);
    }
    repo.init_git();
    repo.commit_all("initial");
    for (path, content) in changes {
        repo.write(path, content);
    }
    repo
}

/// `review --git --hook` の終了コードと、`impacts` に出た参照 (パス, 0 起点の行)。
fn hook(repo: &TestRepo) -> (i32, Vec<(String, u64)>) {
    hook_with(repo, &[])
}

/// [`hook`] に `--staged` などの引数 `extra` を足したもの。
fn hook_with(repo: &TestRepo, extra: &[&str]) -> (i32, Vec<(String, u64)>) {
    let output = cargo_bin()
        .current_dir(repo.root())
        .env(
            "__CARGO_TEST_ROOT",
            std::fs::canonicalize(repo.root()).unwrap(),
        )
        .args(["review", "--dir", ".", "--git", "--hook"])
        .args(extra)
        .output()
        .unwrap();
    let code = output.status.code().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let hook = [stderr.trim(), stdout.trim()]
        .into_iter()
        .find_map(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .unwrap_or_default();
    let mut refs = Vec::new();
    for group in hook["impacts"].as_array().into_iter().flatten() {
        for reference in group["refs"].as_array().into_iter().flatten() {
            refs.push((
                reference["p"].as_str().unwrap().to_owned(),
                reference["ln"].as_u64().unwrap(),
            ));
        }
    }
    refs.sort();
    (code, refs)
}

/// `context --git` のどの振り分け先にも出た caller (パス, 0 起点の行)。
fn callers(repo: &TestRepo) -> Vec<(String, u64)> {
    callers_with(repo, &[])
}

/// [`callers`] に `--staged` などの引数 `extra` を足したもの。
fn callers_with(repo: &TestRepo, extra: &[&str]) -> Vec<(String, u64)> {
    let context = repo.run_json("context", &[&["--git"], extra].concat());
    let mut found = Vec::new();
    for change in context["changes"].as_array().unwrap() {
        for bucket in [
            "impacted_callers",
            "low_confidence_callers",
            "informational_callers",
        ] {
            for caller in change[bucket].as_array().into_iter().flatten() {
                found.push((
                    caller["path"].as_str().unwrap().to_owned(),
                    caller["line"].as_u64().unwrap(),
                ));
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

fn line_of(source: &str, needle: &str) -> u64 {
    source
        .lines()
        .position(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("{needle} in {source}")) as u64
}

const WORKSPACE: &str = "[workspace]\nmembers = [\"engine\"]\nresolver = \"3\"\n";
const ENGINE: &str = "[package]\nname = \"engine\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
const LIB: &str = "mod probe;\n\npub fn go() -> usize {\n    probe::start()\n}\n";
const GENERATED: &str = "\nmod generated {\n    include!(\"generated/types.rs\");\n}\n";
const PROBE: &str =
    "pub(crate) fn start() -> usize {\n    run(1)\n}\n\nfn run(a: usize) -> usize {\n    a\n}\n";
const PROBE_CHANGED: &str = "pub(crate) fn start() -> usize {\n    run(1, 2)\n}\n\nfn run(a: usize, _b: usize) -> usize {\n    a\n}\n";
const MAIN: &str = "fn run(code: u32) -> u32 {\n    code\n}\n\nfn main() {\n    println!(\"{}\", run(engine::go() as u32));\n}\n";

#[test]
fn private_function_in_a_documented_module_stays_local_with_generated_data() {
    let module = r#"//! Platform handlers.
thread_local! { static COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
fn key(n: u16) -> bool { n > 0 }

pub fn dispatch() -> bool {
    COUNT.with(|c| c.set(c.get() + 1));
    key(1)
}
"#;
    let readers = r#"use std::collections::*;
struct Event;
impl Event { fn key(&self) -> bool { true } }
fn put(_: &str) {}
fn write(doc: &HashMap<String, bool>, event: &Event) {
    for (key, _) in doc {
        put(key);
        let _ = doc[key];
    }
    let _ = vec![event.key()];
}
"#;
    let root = r#"#[path = "platform.rs"]
mod ui;
const TABLE: &[u8] = include!(concat!(env!("OUT_DIR"), "/table.rs"));
"#;
    let path = "engine/src/platform.rs";
    let files = [
        (
            "Cargo.toml",
            "[workspace]\nmembers=['engine','other']\nresolver='3'\n",
        ),
        ("engine/Cargo.toml", ENGINE),
        ("engine/src/lib.rs", root),
        (path, module),
        (
            "other/Cargo.toml",
            "[package]\nname='other'\nversion='0.1.0'\nedition='2024'\n",
        ),
        ("other/src/lib.rs", readers),
    ];
    let stale = module.replace("n: u16", "n: u16, _extended: bool");
    let repo = changed_repo(&files, &[(path, &stale)]);
    let impact = || {
        let output = cargo_bin()
            .current_dir(repo.root())
            .args(["impact", "--dir", ".", "--git"])
            .output()
            .unwrap();
        (
            output.status.code(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    // 変更ファイル内の呼び出しは impact の出力前に解決済みとなるので、context で確かめる。
    assert!(callers(&repo).contains(&(path.to_owned(), line_of(module, "key(1)"))));
    repo.write(path, stale.replace("key(1)", "key(1, false)"));
    assert_eq!(impact(), (Some(0), String::new()));
    repo.write(path, format!("{module}\nmod child;\n"));
    repo.write(
        "engine/src/child.rs",
        "pub fn old() -> bool { super::key(1) }\n",
    );
    repo.commit_all("add child");
    repo.write(
        path,
        format!("{}\nmod child;\n", stale.replace("key(1)", "key(1, false)")),
    );
    let (code, report) = impact();
    assert_eq!(code, Some(1), "{report}");
    assert!(report.contains("child.rs:1 [key]"), "{report}");
}

#[test]
fn rust_private_leaf_ignores_external_methods_with_generated_include() {
    let path = "units/shop/src/report.rs";
    let reader = "units/tally/tests/receipt.rs";
    let receipt = r#"use rates::{Count, PRICE};
fn receipt(label: &str, data: &[u8]) -> String {
    format!("{label}:{}", String::from_utf8(PRICE.total(data)).unwrap())
}
#[test]
fn print_receipt() { assert_eq!(receipt("a", b"b"), "a:b"); }
"#;
    let rates = r#"pub trait Count { fn total(&self, data: &[u8]) -> Vec<u8>; }
pub struct Rate;
pub const PRICE: Rate = Rate;
impl Count for Rate { fn total(&self, data: &[u8]) -> Vec<u8> { data.to_vec() } }
"#;
    let workspace = |report: &str, updated: &str, caller: &str| {
        changed_repo(
            &[
                (
                    "Cargo.toml",
                    "[workspace]\nmembers=['units/shop','units/tally','units/rates']\nresolver='2'\n",
                ),
                (
                    "units/shop/Cargo.toml",
                    "[package]\nname='shop'\nversion='0.1.0'\nedition='2021'\n[dependencies]\ntally={path='../tally'}\n",
                ),
                (
                    "units/shop/build.rs",
                    r#"fn main() {
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(out.join("prices.rs"), "const VALUE: usize = 1;").unwrap();
}
"#,
                ),
                (
                    "units/shop/src/lib.rs",
                    "mod report;\nmod data;\npub fn live() -> bool { tally::active() && data::constant() > report::measure() }\n",
                ),
                (
                    "units/shop/src/data.rs",
                    "include!(concat!(env!(\"OUT_DIR\"), \"/prices.rs\"));\npub fn constant() -> usize { VALUE }\n",
                ),
                (path, report),
                (
                    "units/tally/Cargo.toml",
                    "[package]\nname='tally'\nversion='0.1.0'\nedition='2021'\n[dev-dependencies]\nrates={path='../rates'}\n",
                ),
                (
                    "units/tally/src/lib.rs",
                    "pub fn active() -> bool { true }\n",
                ),
                (
                    "units/rates/Cargo.toml",
                    "[package]\nname='rates'\nversion='0.1.0'\nedition='2021'\n",
                ),
                ("units/rates/src/lib.rs", rates),
                (reader, caller),
            ],
            &[(path, updated)],
        )
    };
    let report = r#"// Sales.

fn total(data: &[u8]) -> usize { data.len() }

pub fn measure() -> usize { total(b"sale") }
"#;
    let stale = report
        .replace("data: &[u8]", "data: &[u8], tax: usize")
        .replace("data.len()", "data.len() + tax");
    let fixed = stale.replace("total(b\"sale\")", "total(b\"sale\", 1)");
    for comment in ["//", "//!"] {
        let header = |s: &str| s.replacen("//", comment, 1);
        let repo = workspace(&header(report), &header(&fixed), receipt);
        for args in STAGED {
            if !args.is_empty() {
                repo.stage_all();
            }
            assert_eq!(impact_with(&repo, args), (0, vec![]), "{comment} {args:?}");
            assert_eq!(hook_with(&repo, args), (0, vec![]), "{comment} {args:?}");
        }
        let refs = repo.run_json("refs", &["--name", "total"]);
        assert!(
            refs["refs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["path"] == reader && r["ln"] == 2),
            "{refs}"
        );
    }
    let repo = workspace(report, &stale, receipt);
    assert_eq!(
        impact_with(&repo, &[]),
        (1, vec![format!("→ {path}:5 [total]")])
    );
    assert_eq!(hook(&repo), (1, vec![(path.to_owned(), 4)]));

    // 局所的に差し替えたマクロの引数は、展開後もメソッドのままか分からない。
    for prefix in [
        "use std::format;",
        "macro_rules! format { ($($args:tt)*) => { std::format!($($args)*) } }",
    ] {
        let repo = workspace(report, &fixed, &format!("{prefix}\n{receipt}"));
        assert_eq!(hook(&repo), (1, vec![(reader.to_owned(), 3)]), "{prefix}");
    }
}

/// Issue #744 の workspace。`engine/src/probe.rs` の非公開の `run` に引数を足す。
fn probe_workspace(extra: &[(&str, &str)]) -> TestRepo {
    let mut files = vec![
        ("Cargo.toml", WORKSPACE),
        ("engine/Cargo.toml", ENGINE),
        ("engine/src/lib.rs", LIB),
        ("engine/src/main.rs", MAIN),
        ("engine/src/probe.rs", PROBE),
        ("engine/src/generated/types.rs", "pub struct Preedit;\n"),
    ];
    for (path, content) in extra {
        files.retain(|(existing, _)| existing != path);
        files.push((path, content));
    }
    let changed = extra
        .iter()
        .find(|(path, _)| *path == "engine/src/probe.rs")
        .map_or(PROBE_CHANGED.to_owned(), |(_, source)| {
            source.replace(PROBE, PROBE_CHANGED)
        });
    changed_repo(&files, &[("engine/src/probe.rs", &changed)])
}

/// workspace のどこかの無関係な `include!` (lib の根の `mod` の中・bin の `mod` の中・依存の無い別の
/// package の根) は、非公開の `run` の葉の証明を止めない。bin の自前の `fn run` の呼び出しは出ない
/// (Issue #744)。`include!` を使わずに同じ中身を書いた対照も同じ結果になる。
#[test]
fn rust_private_function_ignores_unrelated_literal_includes() {
    let lib = format!("{LIB}{GENERATED}");
    let main = format!("{MAIN}{GENERATED}");
    let direct = format!("{LIB}\nmod generated {{\n    pub struct Preedit;\n}}\n");
    let other_names = [
        MAIN,
        r#"
mod peer { pub fn run() {} }
struct Work { run: u8 }
impl Work {
    fn run(&self) -> u8 {
        let run = self.run;
        run
    }
}
fn check(work: &Work) {
    peer::run();
    let _ = work.run();
}
"#,
    ]
    .concat();
    let cases: [(&str, Vec<(&str, &str)>); 5] = [
        ("lib", vec![("engine/src/lib.rs", lib.as_str())]),
        ("bin", vec![("engine/src/main.rs", main.as_str())]),
        (
            "other package",
            vec![
                (
                    "Cargo.toml",
                    "[workspace]\nmembers = [\"engine\", \"other\"]\nresolver = \"3\"\n",
                ),
                (
                    "other/Cargo.toml",
                    "[package]\nname = \"other\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
                ),
                ("other/src/lib.rs", "include!(\"types.rs\");\n"),
                ("other/src/types.rs", "pub struct Preedit;\n"),
            ],
        ),
        (
            "qualified call, method, field and local",
            vec![
                ("engine/src/lib.rs", lib.as_str()),
                ("engine/src/main.rs", other_names.as_str()),
            ],
        ),
        ("direct", vec![("engine/src/lib.rs", direct.as_str())]),
    ];
    for (name, extra) in cases {
        let repo = probe_workspace(&extra);
        assert_eq!(hook(&repo), (0, Vec::new()), "{name}");
        assert!(
            !callers(&repo)
                .iter()
                .any(|(path, _)| path == "engine/src/main.rs"),
            "{name}"
        );
        // refs は名前の出現をそのまま返す (除くのは impact の側だけ)。
        let refs = repo.run_json("refs", &["--name", "run"]);
        assert!(
            refs["refs"].as_array().unwrap().iter().any(|reference| {
                reference["path"] == "engine/src/main.rs"
                    && reference["ln"] == line_of(MAIN, "println!")
            }),
            "{name}: {refs}"
        );
    }
}

/// `super::run` と、変更元を直接取り込むインラインモジュールの `run(5)` は hook を止める。
/// 呼び出し側が取り込まれる `probe_tail.rs` の `run(4)` は低確信度の参照として残す。
/// どの構成でも bin の `run` の呼び出しは影響先に残る (Issue #744)。
#[test]
fn rust_private_function_keeps_callers_reached_through_includes() {
    let inner = "pub(crate) fn call() -> usize {\n    super::run(3)\n}\n";
    let tail = "pub(crate) fn tail() -> usize {\n    run(4)\n}\n";
    let main_copy = format!(
        "{MAIN}\nmod copy {{\n    include!(\"probe.rs\");\n\n    pub fn call() -> usize {{\n        run(5)\n    }}\n}}\n"
    );
    let probe_inner = format!("{PROBE}\nmod inner {{\n    include!(\"probe_inner.rs\");\n}}\n");
    let probe_tail = format!("{PROBE}\ninclude!(\"probe_tail.rs\");\n");
    for (extra, path, line, blocking) in [
        (
            vec![
                ("engine/src/probe.rs", probe_inner.as_str()),
                ("engine/src/probe_inner.rs", inner),
            ],
            "engine/src/probe_inner.rs",
            line_of(inner, "super::run"),
            true,
        ),
        (
            vec![
                ("engine/src/probe.rs", probe_tail.as_str()),
                ("engine/src/probe_tail.rs", tail),
            ],
            "engine/src/probe_tail.rs",
            line_of(tail, "run(4)"),
            false,
        ),
        (
            vec![("engine/src/main.rs", main_copy.as_str())],
            "engine/src/main.rs",
            line_of(&main_copy, "run(5)"),
            true,
        ),
    ] {
        let repo = probe_workspace(&extra);
        let (code, refs) = hook(&repo);
        assert_eq!(code, 1, "{path}: {refs:?}");
        assert!(
            refs.contains(&("engine/src/main.rs".to_owned(), line_of(MAIN, "println!"))),
            "{path}: {refs:?}"
        );
        assert_eq!(
            refs.contains(&(path.to_owned(), line)),
            blocking,
            "{path}: {refs:?}"
        );
        assert!(callers(&repo).contains(&(path.to_owned(), line)), "{path}");
    }
}

const PACKAGE: &str =
    "[package]\nname = \"repro\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n";
/// ソースを別の場所に置く構文がマクロの引数や別の拡張子のファイルにあっても、実際の呼び出しを残す。
#[test]
fn rust_private_function_keeps_callers_from_macro_module_and_include_tokens() {
    const OLD: &str = "fn run(_: u8) {}\n";
    const NEW: &str = "fn run(_: u8, _: u8) {}\n";
    let child = "pub(super) fn check() -> bool { crate::run(1); true }\n";
    let root = format!(
        "{OLD}pub fn check() {{ assert!({{ #[path=\"caller.rs\"] mod caller; caller::check() }}); }}\n"
    );
    let changed = root.replace(OLD, NEW);
    let repo = changed_repo(
        &[
            ("Cargo.toml", PACKAGE),
            ("src/lib.rs", &root),
            ("src/caller.rs", child),
            ("src/main.rs", "include!(\"../table.in\");\nfn main() {}\n"),
            ("table.in", "const T: u8 = 0;\n"),
        ],
        &[("src/lib.rs", &changed)],
    );
    assert_eq!(hook(&repo), (1, vec![("src/caller.rs".to_owned(), 0)]));

    for (root, extra) in [
        (
            "#[macro_use]\n#[path=\"defs.in\"]\nmod defs;\ninclude!(\"table.in\");\npub fn call() { run(1); }\n",
            vec![
                (
                    "src/defs.in",
                    "macro_rules! include { ($p:literal) => { ::core::include!(\"owner.rs\"); }; }\n",
                ),
                ("src/table.in", ""),
            ],
        ),
        (
            "macro_rules! load { ($x:ident.$op:ident) => { $op!(\"owner.rs\"); }; }\ninclude!(\"body.in\");\npub fn call() { run(1); }\n",
            vec![("src/body.in", "load!(loader.include);\n")],
        ),
        (
            "macro_rules! load { ($x:ident.$op:ident) => { $op!(\"owner.rs\"); }; }\nload!(loader.include);\npub fn call() { run(1); }\n",
            vec![
                ("src/main.rs", "include!(\"table.in\");\nfn main() {}\n"),
                ("src/table.in", "const T: u8 = 0;\n"),
            ],
        ),
    ] {
        let bare = line_of(root, "run(1)");
        let mut files = vec![("Cargo.toml", PACKAGE), ("src/owner.rs", OLD)];
        files.extend(extra);
        files.push(("src/lib.rs", root));
        let repo = changed_repo(&files, &[("src/owner.rs", NEW)]);
        // 裸の名前だけでは include で入った定義を特定できず、元の低確信度の参照として残る。
        let context = repo.run_json("context", &["--git"]);
        assert!(
            context["changes"][0]["low_confidence_callers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|caller| caller["path"] == "src/lib.rs" && caller["line"] == bare)
        );

        let qualified = format!("{root}pub fn qualified() {{ crate::run(1); }}\n");
        files.pop();
        files.push(("src/lib.rs", &qualified));
        let repo = changed_repo(&files, &[("src/owner.rs", NEW)]);
        assert_eq!(
            hook(&repo),
            (
                1,
                vec![
                    ("src/lib.rs".to_owned(), bare),
                    (
                        "src/lib.rs".to_owned(),
                        line_of(&qualified, "crate::run(1)")
                    )
                ]
            )
        );
    }
}

#[test]
fn rust_private_module_function_separates_workspace_paths() {
    let beam = "pub(crate) fn decode(data: u8) -> u8 { data }\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn empty() { assert_eq!(decode(0), 0); }\n}\n";
    let parent = "mod beam;\npub(crate) fn decode(data: u8) -> u8 {\n    beam::decode(data)\n}\n";
    let repo = changed_repo(
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"ocr\", \"errors\", \"codec\", \"app\"]\nresolver = \"2\"\n",
            ),
            (
                "ocr/Cargo.toml",
                "[package]\nname = \"ocr\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nerrors = { path = \"../errors\" }\n",
            ),
            (
                "ocr/src/lib.rs",
                "mod decode;\nmod engine;\nmod dictionary;\n",
            ),
            ("ocr/src/decode/mod.rs", parent),
            ("ocr/src/decode/beam.rs", beam),
            (
                "ocr/src/engine.rs",
                "use crate::decode;\npub fn run() -> u8 {\n    decode::decode(1)\n}\n",
            ),
            (
                "ocr/src/dictionary.rs",
                "use errors::Error;\npub fn fail() -> Error {\n    Error::decode(1)\n}\n",
            ),
            (
                "errors/Cargo.toml",
                "[package]\nname = \"errors\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "errors/src/lib.rs",
                "pub struct Error;\nimpl Error { pub fn decode(_n: u8) -> Self { Self } }\n",
            ),
            (
                "codec/Cargo.toml",
                "[package]\nname = \"codec\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nerrors = { path = \"../errors\" }\n",
            ),
            (
                "codec/src/lib.rs",
                "use errors::Error;\nmod png;\npub fn decode(n: u8) -> Error {\n    let _ = png::decode(n);\n    Error::decode(n)\n}\n",
            ),
            ("codec/src/png.rs", "pub fn decode(n: u8) -> u8 { n }\n"),
            (
                "app/Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ncodec = { path = \"../codec\" }\nocr = { path = \"../ocr\" }\npyo3 = \"0.23\"\n",
            ),
            (
                "app/src/lib.rs",
                "pub fn run() {\n    let _ = codec::decode(1);\n}\n#[pyfunction]\nfn decode(n: u8) -> u8 { n }\npub fn local() -> u8 { decode(1) }\nuse pyo3::{prelude::*, wrap_pyfunction};\npub fn bind(m: &Bound<PyModule>) -> PyResult<()> {\n    m.add_function(wrap_pyfunction!(decode, m)?)\n}\n",
            ),
        ],
        &[(
            "ocr/src/decode/beam.rs",
            &beam
                .replace("decode(data:", "decode(_extra: bool, data:")
                .replace("decode(0)", "decode(false, 0)"),
        )],
    );
    let impact = || {
        let out = cargo_bin()
            .current_dir(repo.root())
            .env(
                "__CARGO_TEST_ROOT",
                std::fs::canonicalize(repo.root()).unwrap(),
            )
            .args(["impact", "--git", "--dir", "."])
            .output()
            .unwrap();
        (
            out.status.code().unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    let (code, text) = impact();
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("ocr/src/decode/mod.rs:3"), "{text}");
    repo.write(
        "ocr/src/decode/mod.rs",
        parent.replace("beam::decode(data)", "beam::decode(false, data)"),
    );
    let (code, text) = impact();
    assert_eq!(code, 0, "{text}");
}

#[test]
fn rust_private_module_function_retains_accessible_paths() {
    for (parent, reader, call) in [
        (
            "pub(crate) mod beam;\n",
            "src/reader.rs",
            "crate::decode::beam::decode(1)",
        ),
        (
            "mod beam;\npub(crate) use beam::decode;\n",
            "src/reader.rs",
            "crate::decode::decode(1)",
        ),
        (
            "mod beam;\nmod sibling;\n",
            "src/decode/sibling.rs",
            "super::beam::decode(1)",
        ),
    ] {
        let repo = changed_repo(
            &[
                ("Cargo.toml", ENGINE),
                (
                    "src/lib.rs",
                    if reader == "src/reader.rs" {
                        "mod decode;\nmod reader;\n"
                    } else {
                        "mod decode;\n"
                    },
                ),
                ("src/decode/mod.rs", parent),
                (
                    "src/decode/beam.rs",
                    "pub(crate) fn decode(n: u8) -> u8 { n }\n",
                ),
                (reader, &format!("pub fn run() -> u8 {{\n    {call}\n}}\n")),
            ],
            &[(
                "src/decode/beam.rs",
                "pub(crate) fn decode(_flag: bool, n: u8) -> u8 { n }\n",
            )],
        );
        let (code, sites) = hook(&repo);
        assert_eq!(code, 1, "{parent} {sites:?}");
        assert!(
            sites.contains(&(reader.to_owned(), 1)),
            "{parent} {sites:?}"
        );
    }
}

#[test]
fn rust_private_module_function_retains_exported_macro_argument() {
    let repo = changed_repo(
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"engine\", \"macros\"]\nresolver = \"2\"\n",
            ),
            (
                "engine/Cargo.toml",
                "[package]\nname = \"engine\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nmacros = { path = \"../macros\" }\n",
            ),
            ("engine/src/lib.rs", "mod decode;\n"),
            (
                "engine/src/decode/mod.rs",
                "mod beam;\nuse beam::decode;\npub fn run() -> u8 { macros::invoke!() }\n",
            ),
            (
                "engine/src/decode/beam.rs",
                "pub(crate) fn decode(n: u8) -> u8 { n }\n",
            ),
            (
                "macros/Cargo.toml",
                "[package]\nname = \"macros\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "macros/src/lib.rs",
                "macro_rules! emit { ($f:ident) => { #[macro_export] macro_rules! invoke { () => { $f(1) } } }; }\nemit!(decode);\n",
            ),
        ],
        &[(
            "engine/src/decode/beam.rs",
            "pub(crate) fn decode(_flag: bool, n: u8) -> u8 { n }\n",
        )],
    );
    let (code, sites) = hook(&repo);
    assert_eq!(code, 1, "{sites:?}");
    assert!(
        sites.contains(&("macros/src/lib.rs".to_owned(), 1)),
        "{sites:?}"
    );
}

const SHOP_WORKSPACE: &str = "[workspace]\nmembers = [\"shop\", \"tally\"]\nresolver = \"3\"\n";
const SHOP: &str = "[package]\nname = \"shop\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
const TALLY: &str = "[package]\nname = \"tally\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
const SHOP_MAIN: &str = "mod prices;\nmod stock;\n\nfn main() {\n    println!(\"{} {}\", prices::first(), stock::run());\n}\n";
const PRICES: &str =
    "include!(\"prices_table.rs\");\n\npub fn first() -> u32 {\n    PRICES[0]\n}\n";
const PRICES_TABLE: &str = "const PRICES: [u32; 2] = [120, 80];\n";
/// 変更元。非公開の `count` を、外部の子モジュール `detail` も呼ぶ。
const STOCK: &str = "mod detail;\n\nfn count(name: &str) -> usize {\n    name.len()\n}\n\npub fn run() -> usize {\n    count(\"pens\") + detail::size()\n}\n";
const DETAIL: &str = "pub fn size() -> usize {\n    super::count(\"ink\")\n}\n";
/// `shop` に依存しない package の、標準のマクロの中のメソッドの呼び出し。
const TALLY_MAIN: &str = "fn main() {\n    let sizes = vec![[\"a\", \"b\"].iter().count(), 3];\n    println!(\"{sizes:?}\");\n}\n";

/// `count` に引数を足し、同じファイルの呼び出しも直した版。
fn extended(source: &str) -> String {
    source
        .replace("fn count(name: &str)", "fn count(name: &str, extra: usize)")
        .replace("name.len()", "name.len() + extra")
        .replace("count(\"pens\")", "count(\"pens\", 1)")
        .replace("count(\"ink\")", "count(\"ink\", 1)")
}

/// Issue #833 の workspace。`extra` で足すか置き換え、`shop/src/stock.rs` と `updated` のファイルの
/// `count` の呼び出しを新しい引数に直す。
fn shop_workspace(extra: &[(&str, &str)], updated: &[&str]) -> TestRepo {
    let mut files = vec![
        ("Cargo.toml", SHOP_WORKSPACE),
        ("shop/Cargo.toml", SHOP),
        ("tally/Cargo.toml", TALLY),
        ("shop/src/main.rs", SHOP_MAIN),
        ("shop/src/prices.rs", PRICES),
        ("shop/src/prices_table.rs", PRICES_TABLE),
        ("shop/src/stock.rs", STOCK),
        ("shop/src/stock/detail.rs", DETAIL),
        ("tally/src/main.rs", TALLY_MAIN),
    ];
    for (path, content) in extra {
        files.retain(|(existing, _)| existing != path);
        files.push((path, content));
    }
    let changes: Vec<(&str, String)> = files
        .iter()
        .filter(|(path, _)| *path == "shop/src/stock.rs" || updated.contains(path))
        .map(|(path, content)| (*path, extended(content)))
        .collect();
    let changes: Vec<(&str, &str)> = changes
        .iter()
        .map(|(path, content)| (*path, content.as_str()))
        .collect();
    changed_repo(&files, &changes)
}

/// `impact --git` の終了コードと、未解決の影響の行。
fn impact_with(repo: &TestRepo, extra: &[&str]) -> (i32, Vec<String>) {
    let output = cargo_bin()
        .current_dir(repo.root())
        .env(
            "__CARGO_TEST_ROOT",
            std::fs::canonicalize(repo.root()).unwrap(),
        )
        .args(["impact", "--dir", ".", "--git"])
        .args(extra)
        .output()
        .unwrap();
    let lines = String::from_utf8(output.stderr)
        .unwrap()
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('→'))
        .map(str::to_owned)
        .collect();
    (output.status.code().unwrap(), lines)
}

const STAGED: [&[&str]; 2] = [&[], &["--staged"]];

/// 独自の include! が別の関数を取り込む場合や、同名のローカル関数は対象外。
#[test]
fn rust_private_function_called_beside_its_include_respects_shadowing() {
    let custom = "macro_rules! include { ($path:literal) => { use crate::other::*; }; }\n";
    let call = "include!(\"units.rs\");\npub fn cost() -> i32 { weigh(4) }\n";
    let local = r#"include!("units.rs");
pub fn cost() -> i32 {
    fn weigh(k: i32) -> i32 { k }
    weigh(4)
}
pub fn extra() -> i32 {
    let weigh = |k| k;
    weigh(2)
}
"#;
    for (prefix, bill) in [
        ("", format!("{custom}{call}")),
        (custom, call.to_owned()),
        ("", local.to_owned()),
    ] {
        let lib = format!("{prefix}mod units;\nmod other;\nmod bill;\npub use bill::cost;\n");
        let repo = changed_repo(
            &[
                ("Cargo.toml", ENGINE),
                ("src/lib.rs", &lib),
                ("src/units.rs", "fn weigh(k: i32) -> i32 { k * 2 }\n"),
                ("src/bill.rs", &bill),
                ("src/other.rs", "pub(crate) fn weigh(k: i32) -> i32 { k }\n"),
            ],
            &[(
                "src/units.rs",
                "fn weigh(k: i32, bias: i32) -> i32 { k * 2 + bias }\n",
            )],
        );
        assert_eq!(hook(&repo), (0, Vec::new()), "{lib}{bill}");
    }
}

/// 同じファイルの兄弟モジュールが別の同名ファイルを取り込んでも、呼び出しを混ぜない。
#[test]
fn rust_private_function_called_beside_its_include_in_inline_modules() {
    let old = "fn weigh(k: i32) -> i32 { k * 2 }\n";
    let lib = r#"mod bill {
    pub fn cost() -> i32 { weigh(4) }
    include!("./units.rs");
}
mod other {
    include!("other/units.rs");
    pub fn cost() -> i32 { weigh(2) }
}
pub fn total() -> i32 { bill::cost() + other::cost() }
"#;
    let repo = changed_repo(
        &[
            ("Cargo.toml", ENGINE),
            ("src/lib.rs", lib),
            ("src/units.rs", old),
            ("src/other/units.rs", old),
        ],
        &[(
            "src/units.rs",
            "fn weigh(k: i32, bias: i32) -> i32 { k * 2 + bias }\n",
        )],
    );
    assert_eq!(hook(&repo), (1, vec![("src/lib.rs".to_owned(), 1)]));
}

/// 直に取り込んだ非公開関数の未修正の呼び出しは、修飾がなくても影響先になる (Issue #944)。
#[test]
fn rust_private_function_called_beside_its_include() {
    let units = "src/units.rs";
    let bill = "src/bill.rs";
    let old = "fn weigh(k: i32) -> i32 { k * 2 }\n";
    let new = "fn weigh(k: i32, bias: i32) -> i32 { k * 2 + bias }\n";
    for prefix in ["", "self::"] {
        let call =
            format!("include!(\"units.rs\");\npub fn cost() -> i32 {{ {prefix}weigh(4) }}\n");
        let files = [
            ("Cargo.toml", ENGINE),
            (
                "src/lib.rs",
                "mod units;\nmod bill;\nmod other;\npub use bill::cost;\n",
            ),
            (units, old),
            (bill, &call),
            (
                "src/other.rs",
                "fn weigh(k: i32) -> i32 { k }\nfn price() -> i32 { weigh(2) }\n",
            ),
        ];
        let repo = changed_repo(&files, &[(units, new)]);
        for flags in STAGED {
            if !flags.is_empty() {
                repo.stage_all();
            }
            let context = repo.run_json("context", &[&["--git"], flags].concat());
            let change = &context["changes"][0];
            let caller = &change["impacted_callers"][0];
            assert_eq!(caller["path"], bill, "{prefix} {flags:?}: {context}");
            assert_eq!(caller["line"], 1, "{prefix} {flags:?}: {context}");
            assert_eq!(
                impact_with(&repo, flags),
                (1, vec![format!("→ {bill}:2 [weigh]")]),
                "{prefix} {flags:?}"
            );
            assert_eq!(
                hook_with(&repo, flags),
                (1, vec![(bill.to_owned(), 1)]),
                "{prefix} {flags:?}"
            );
        }
        repo.write(bill, call.replace("weigh(4)", "weigh(4, 1)"));
        for flags in STAGED {
            if !flags.is_empty() {
                repo.stage_all();
            }
            assert_eq!(
                impact_with(&repo, flags),
                (0, Vec::new()),
                "{prefix} {flags:?}"
            );
            assert_eq!(
                hook_with(&repo, flags),
                (0, Vec::new()),
                "{prefix} {flags:?}"
            );
        }
    }
}

/// 変更元に外部の子モジュールがあり、同じ package の別のファイルに `include!` があっても、依存の無い
/// 別の package の同名の参照を影響に出さない (Issue #833)。参照元の target の置き方にはよらず、作業ツリーと
/// index で同じ判定になる。
#[test]
fn rust_private_function_with_children_ignores_packages_beside_an_include() {
    let shelf = "struct Shelf;\n\nimpl Shelf {\n    fn count(items: &[u32]) -> usize {\n        items.len()\n    }\n}\n\nfn main() {\n    let total = Shelf::count(&[1, 2]);\n    println!(\"{total}\");\n}\n";
    let assertion = "fn main() {\n    assert_eq!([\"a\", \"b\"].iter().count(), 2);\n}\n";
    let target = format!("{TALLY}\n[[bin]]\nname = \"tally\"\npath = \"src/main.rs\"\n");
    for (name, extra) in [
        ("vec", vec![]),
        ("assert_eq", vec![("tally/src/main.rs", assertion)]),
        ("associated function", vec![("tally/src/main.rs", shelf)]),
        (
            "binary targets",
            vec![
                ("tally/Cargo.toml", target.as_str()),
                ("tally/src/bin/tool.rs", TALLY_MAIN),
            ],
        ),
    ] {
        let repo = shop_workspace(&extra, &["shop/src/stock/detail.rs"]);
        for extra in STAGED {
            if !extra.is_empty() {
                repo.stage_all();
            }
            assert_eq!(
                impact_with(&repo, extra),
                (0, Vec::new()),
                "{name} {extra:?}"
            );
            assert_eq!(hook_with(&repo, extra), (0, Vec::new()), "{name} {extra:?}");
        }
        if name != "associated function" {
            continue;
        }
        // 変更元を呼ぶ子モジュールは、直した後も context に残る。
        assert_eq!(callers(&repo), [("shop/src/stock/detail.rs".to_owned(), 1)]);
        // refs は名前の出現をそのまま返す。
        let refs = repo.run_json("refs", &["--name", "count"]);
        assert!(
            refs["refs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|reference| reference["path"] == "tally/src/main.rs"),
            "{refs}"
        );
    }
}

/// 取り込み先の拡張子と入れ子、子モジュールが取り込む表、変更元の derive、子モジュールの呼び出しの位置
/// (マクロの引数・メソッドの本体)、自分の package の中を指す target、参照元の書き方によらず、同じ判定になる。
/// 変更元が参照元のライブラリに依存していても、そのマクロが標準のものと確かめられれば変わらない。
#[test]
fn rust_private_function_with_children_ignores_packages_in_ordinary_layouts() {
    let manifest = format!(
        "{SHOP}\n[[bin]]\nname = \"shop\"\npath = \"src/main.rs\"\n\n[dependencies]\ntally = {{ path = \"../tally\" }}\n"
    );
    let members = format!("{SHOP_WORKSPACE}\n[workspace.package]\nedition = \"2024\"\n");
    let tally = "[package]\nname = \"tally\"\nversion = \"0.1.0\"\nedition.workspace = true\n\n[lib]\npath = \"src/lib.rs\"\n";
    let stock = STOCK.replace(
        "fn count(",
        "#[derive(Debug)]\npub struct Item;\n\nfn count(",
    );
    let detail = "include!(\"scale.rs\");\n\npub struct Size(usize);\n\nimpl Size {\n    pub fn new() -> Self {\n        Self(super::count(\"ink\"))\n    }\n}\n\npub fn size() -> usize {\n    println!(\"{} {:?}\", super::count(\"ink\"), super::Item);\n    Size::new().0 * SCALE\n}\n";
    let library = "pub mod util;\nuse util::count;\n\npub fn total() -> usize {\n    util::count(&[1]) + count(&[2])\n}\n";
    let main = r#"use std::fmt::{self, Write};

#[derive(Debug)]
struct Stats {
    count: usize,
}

impl fmt::Display for Stats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.count, self.count + 1)
    }
}

fn count(items: &[u32]) -> usize {
    items.len()
}

fn main() {
    let stats = Stats { count: count(&[1, 2]) };
    let Stats { count: total } = &stats;
    println!("{total} {} {stats} {stats:?}", count(&[1]));
    assert!(matches!(stats, Stats { count } if count > 1), "{}", count(&[3]));
    let count = [1, 2].iter().count();
    let mut line = String::new();
    writeln!(line, "{count} {}", vec![count, tally::util::count(&[4])].len()).unwrap();
    println!("{line}");
}
"#;
    let repo = shop_workspace(
        &[
            ("Cargo.toml", &members),
            ("shop/Cargo.toml", &manifest),
            ("tally/Cargo.toml", tally),
            (
                "shop/src/prices.rs",
                &PRICES.replace("prices_table.rs", "prices/table.in"),
            ),
            ("shop/src/prices/table.in", "include!(\"rows.inc\");\n"),
            ("shop/src/prices/rows.inc", PRICES_TABLE),
            ("shop/src/stock.rs", &stock),
            ("shop/src/stock/detail.rs", detail),
            ("shop/src/stock/scale.rs", "const SCALE: usize = 2;\n"),
            ("tally/src/lib.rs", library),
            (
                "tally/src/util.rs",
                "pub fn count(items: &[u32]) -> usize {\n    vec![items.len(), items.iter().count()].len()\n}\n",
            ),
            ("tally/src/main.rs", main),
        ],
        &["shop/src/stock/detail.rs"],
    );
    for extra in STAGED {
        if !extra.is_empty() {
            repo.stage_all();
        }
        assert_eq!(impact_with(&repo, extra), (0, Vec::new()), "{extra:?}");
        assert_eq!(hook_with(&repo, extra), (0, Vec::new()), "{extra:?}");
        assert!(
            callers_with(&repo, extra)
                .iter()
                .all(|(path, _)| path == "shop/src/stock/detail.rs"),
            "{extra:?}: {:?}",
            callers_with(&repo, extra)
        );
    }
}

/// 子モジュールの古い呼び出しは、その行だけを報告する。
#[test]
fn rust_private_function_beside_an_include_keeps_the_stale_child() {
    let repo = shop_workspace(&[], &[]);
    for extra in STAGED {
        if !extra.is_empty() {
            repo.stage_all();
        }
        assert_eq!(
            impact_with(&repo, extra),
            (1, vec!["→ shop/src/stock/detail.rs:2 [count]".to_owned()]),
            "{extra:?}"
        );
        assert_eq!(
            hook_with(&repo, extra),
            (1, vec![("shop/src/stock/detail.rs".to_owned(), 1)]),
            "{extra:?}"
        );
    }
}

/// `tally` のファイル。`shop` の `stock` の子としても、`tally` の中でもコンパイルできる。
const SHARED: &str = "pub fn total() -> usize {\n    super::count(\"shared\")\n}\n";
const SHARED_MAIN: &str = "mod shared;\n\nfn count(name: &str) -> usize {\n    name.len()\n}\n\nfn main() {\n    println!(\"{} {}\", shared::total(), count(\"own\"));\n}\n";

/// 変更元か参照元が `include!`・`#[path]` で別の場所にも入る構成では、別の package の参照を残す。
/// どの構成も変更の前はコンパイルでき、変更の後は `broken` の行が引数の不足で壊れる。
#[test]
fn rust_private_function_beside_an_include_keeps_shared_sources() {
    let detail_alone = "pub fn size() -> usize {\n    1\n}\n";
    let copy =
        "include!(\"stock.rs\");\n\npub fn again() -> usize {\n    count(\"old\") + run()\n}\n";
    let copy_main = SHOP_MAIN
        .replace("mod stock;", "mod copy;\nmod stock;")
        .replace("stock::run());", "stock::run() + copy::again());");
    let mounted_in_tally = "#[path = \"../../shop/src/stock.rs\"]\nmod stock;\n\nfn main() {\n    println!(\"{}\", stock::run());\n}\n";
    let included_in_tally = "mod stock {\n    include!(\"../../shop/src/stock.rs\");\n\n    pub fn again() -> usize {\n        count(\"old\") + run()\n    }\n}\n\nfn main() {\n    println!(\"{}\", stock::again());\n}\n";
    let with_shared = |module: &str| {
        STOCK
            .replace("mod detail;\n", &format!("mod detail;\n{module}\n"))
            .replace("detail::size()", "detail::size() + shared::total()")
    };
    let path_shared = with_shared("#[path = \"../../tally/src/shared.rs\"]\nmod shared;");
    let include_shared =
        with_shared("mod shared {\n    include!(\"../../tally/src/shared.rs\");\n}");
    let detail_calls = "use super::count;\ninclude!(\"calls.rs\");\n\npub fn size() -> usize {\n    count(\"ink\") + more()\n}\n";
    let detail_shared = "mod shared {\n    include!(\"../../../tally/src/shared.rs\");\n}\nuse super::count;\n\npub fn size() -> usize {\n    super::count(\"ink\") + shared::total()\n}\n";
    // (構成, 足すファイル, 壊れる行, 残す行)
    type Shared<'a> = (
        &'a str,
        Vec<(&'a str, &'a str)>,
        (&'a str, u64),
        Vec<(&'a str, u64)>,
    );
    let cases: Vec<Shared<'_>> = vec![
        (
            "shop includes the changed file",
            vec![
                ("shop/src/main.rs", &copy_main),
                ("shop/src/copy.rs", copy),
                ("shop/src/detail.rs", detail_alone),
            ],
            ("shop/src/copy.rs", 3),
            vec![("shop/src/copy.rs", 3), ("tally/src/main.rs", 1)],
        ),
        (
            "a child module includes its calls",
            vec![
                ("shop/src/stock/detail.rs", detail_calls),
                (
                    "shop/src/stock/calls.rs",
                    "pub fn more() -> usize {\n    count(\"old\")\n}\n",
                ),
            ],
            ("shop/src/stock/calls.rs", 1),
            vec![("tally/src/main.rs", 1)],
        ),
        (
            "tally mounts the changed file",
            vec![
                ("tally/src/main.rs", mounted_in_tally),
                (
                    "shop/src/detail.rs",
                    "pub fn size() -> usize {\n    super::count(\"mounted\")\n}\n",
                ),
            ],
            ("shop/src/detail.rs", 1),
            vec![("shop/src/detail.rs", 1)],
        ),
        (
            "tally includes the changed file",
            vec![
                ("tally/src/main.rs", included_in_tally),
                ("shop/src/detail.rs", detail_alone),
            ],
            ("tally/src/main.rs", 4),
            vec![("tally/src/main.rs", 4)],
        ),
        (
            "the changed file mounts a tally source",
            vec![
                ("shop/src/stock.rs", &path_shared),
                ("tally/src/main.rs", SHARED_MAIN),
                ("tally/src/shared.rs", SHARED),
            ],
            ("tally/src/shared.rs", 1),
            vec![("tally/src/shared.rs", 1)],
        ),
        (
            "the changed file includes a tally source",
            vec![
                ("shop/src/stock.rs", &include_shared),
                ("tally/src/main.rs", SHARED_MAIN),
                ("tally/src/shared.rs", SHARED),
            ],
            ("tally/src/shared.rs", 1),
            vec![("tally/src/shared.rs", 1)],
        ),
        (
            "a child module includes a tally source",
            vec![
                ("shop/src/stock/detail.rs", detail_shared),
                ("tally/src/main.rs", SHARED_MAIN),
                ("tally/src/shared.rs", SHARED),
            ],
            ("tally/src/shared.rs", 1),
            vec![("tally/src/shared.rs", 1)],
        ),
    ];
    for (name, extra, broken, kept) in cases {
        let repo = shop_workspace(&extra, &["shop/src/stock/detail.rs"]);
        let callers = callers(&repo);
        assert!(
            callers.contains(&(broken.0.to_owned(), broken.1)),
            "{name}: {callers:?}"
        );
        for flags in STAGED {
            if !flags.is_empty() {
                repo.stage_all();
            }
            let (code, refs) = hook_with(&repo, flags);
            assert_eq!(code, 1, "{name} {flags:?}: {refs:?}");
            for (path, line) in &kept {
                assert!(
                    refs.contains(&((*path).to_owned(), *line)),
                    "{name} {flags:?}: {refs:?}"
                );
            }
        }
    }
}

/// 名前を参照元の package で解決すると言えない構成では、今までどおり残す: 参照元が変更元に依存する、
/// 生成物の `include!` の中身が分からない、標準のものでないマクロの引数にある。変更元が参照元のライブラリに
/// 依存すると、標準のマクロと同じ名前の別のマクロ (`helper::vec!`) がトークンを変更元へ運び得る。
#[test]
fn rust_private_function_beside_an_include_keeps_unproven_references() {
    let library = "mod prices;\nmod stock;\n\npub fn report() -> usize {\n    prices::first() as usize + stock::run()\n}\n\n#[macro_export]\nmacro_rules! tally_up {\n    ($value:expr) => {\n        $value + $crate::report()\n    };\n}\n";
    let shop_main = "fn main() {\n    println!(\"{}\", shop::report());\n}\n";
    let depends = format!("{TALLY}\n[dependencies]\nshop = {{ path = \"../shop\" }}\n");
    let helper = format!("{TALLY}\n[dependencies]\nhelper = \"1\"\n");
    let dependent = "fn main() {\n    let sizes = vec![[\"a\", \"b\"].iter().count(), shop::tally_up!(3)];\n    println!(\"{sizes:?}\");\n}\n";
    let generated = PRICES.replace(
        "include!(\"prices_table.rs\")",
        "include!(concat!(env!(\"OUT_DIR\"), \"/prices_table.rs\"))",
    );
    let uses = format!("{SHOP}\n[dependencies]\ntally = {{ path = \"../tally\" }}\n");
    let imported = "use helper::vec;\n\npub fn sizes() -> Vec<usize> {\n    vec![[\"a\", \"b\"].iter().count(), 3]\n}\n";
    let main = "tally/src/main.rs";
    let conditional = "helper::cfg_if! {\n    if #[cfg(all())] {\n        pub fn total() -> usize {\n            Shelf::count(&[1, 2])\n        }\n    }\n}\n\nfn main() {\n    println!(\"{}\", total());\n}\n";
    for (name, extra, (path, line)) in [
        (
            "dependent package",
            vec![
                ("shop/src/lib.rs", library),
                ("shop/src/main.rs", shop_main),
                ("tally/Cargo.toml", depends.as_str()),
                (main, dependent),
            ],
            (main, 1),
        ),
        (
            "generated include",
            vec![("shop/src/prices.rs", generated.as_str())],
            (main, 1),
        ),
        (
            "imported macro",
            vec![
                ("shop/Cargo.toml", uses.as_str()),
                ("tally/Cargo.toml", helper.as_str()),
                ("tally/src/lib.rs", imported),
                (main, "fn main() {}\n"),
            ],
            ("tally/src/lib.rs", 3),
        ),
        (
            "unknown macro",
            vec![("tally/Cargo.toml", helper.as_str()), (main, conditional)],
            (main, 3),
        ),
    ] {
        let repo = shop_workspace(&extra, &["shop/src/stock/detail.rs"]);
        for flags in STAGED {
            if !flags.is_empty() {
                repo.stage_all();
            }
            assert_eq!(
                hook_with(&repo, flags),
                (1, vec![(path.to_owned(), line)]),
                "{name} {flags:?}"
            );
        }
    }
}
