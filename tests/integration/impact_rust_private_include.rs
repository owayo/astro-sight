//! 無関係な `include!` があっても、Rust の非公開の関数の変更で名指せない同名の参照を出さない
//! (Issue #744)。
//!
//! 引数が 1 つの文字列リテラルの組み込みの `include!` は、取り込む中身 (入れ子を含む) に決められない
//! 取り込み・`#[path]`・外部の子モジュール・マクロの定義が無ければ、中身をその位置に書いたのと同じに
//! 扱う。変更元が別のファイルを取り込む場合や、変更元やその子を別の場所に取り込む場合は呼び出しの候補を残す。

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
    let output = cargo_bin()
        .current_dir(repo.root())
        .env(
            "__CARGO_TEST_ROOT",
            std::fs::canonicalize(repo.root()).unwrap(),
        )
        .args(["review", "--dir", ".", "--git", "--hook"])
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
    let context = repo.run_json("context", &["--git"]);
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

/// `include!` が変更した関数に届く中身を取り込むなら、その参照は残す: 変更元のモジュールの中に
/// 取り込んだファイルの `super::run`・裸の `run` の呼び出しと、変更元のファイルそのものを取り込んだ
/// モジュールの呼び出し (Issue #744 の見逃しの対照)。どのモジュールにも宣言されないファイルと
/// インラインの `mod` の中の裸の名前の呼び出しは、修正前と同じく低確信度に残る (除外しない)。
/// どの構成も、変更元を葉と証明しないので bin の `run` の呼び出しで hook は止まる。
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
            false,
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
