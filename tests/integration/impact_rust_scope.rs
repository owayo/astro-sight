//! Rust のローカル束縛と変更関数の caller を区別する。

use super::support::*;

#[test]
fn rust_rebound_data_parameter_is_not_a_sibling_function_call() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.write(
        "Cargo.toml",
        "[package]\nname='data'\nversion='0.1.0'\nedition='2024'\n",
    );
    repo.write("src/lib.rs", "mod source; mod reader; mod real;\n");
    let before = "pub fn words(x: u32) -> u32 { x }\n";
    repo.write("src/source.rs", before);
    repo.write("src/real.rs", "fn actual() { crate::source::words(1); }\n");
    repo.write(
        "src/reader.rs",
        r#"use super::*;
fn collect(words: Vec<u32>) -> Vec<u32> {
    let mut words: Vec<u32> = words;
    words.sort_unstable();
    words
}
fn text(words: String) -> String {
    let r#words = words;
    words
}
fn scalar(words: u32) -> u32 {
    let words = words;
    words
}
fn shadow(words: Vec<u32>, incoming: fn(u32) -> u32) -> u32 {
    let words = incoming;
    let words = words;
    words(1)
}
"#,
    );
    repo.init_git();
    repo.commit_all("initial");
    repo.write(
        "src/source.rs",
        before.replace("x: u32)", "x: u32, _enabled: bool)"),
    );
    let context = repo.run_json("context", &["--git"]);
    let rows = context["changes"][0]["impacted_callers"]
        .as_array()
        .unwrap();
    let sites = rows
        .iter()
        .map(|r| (r["path"].as_str().unwrap(), r["line"].as_u64().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        sites,
        [
            ("src/reader.rs", 16),
            ("src/reader.rs", 17),
            ("src/real.rs", 0)
        ],
        "{rows:?}"
    );
}

#[test]
fn rust_rebound_parameter_preserves_a_glob_imported_vec_function_pointer() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.write(
        "Cargo.toml",
        "[package]\nname='aliases'\nversion='0.1.0'\nedition='2024'\n",
    );
    repo.write(
        "src/lib.rs",
        "mod source; use source::{Vec, CALLBACK}; mod reader;\n",
    );
    let before = "pub fn words(x: u32) -> u32 { x }\npub type Vec<T> = fn(T) -> T;\npub const CALLBACK: Vec<u32> = words;\n";
    repo.write("src/source.rs", before);
    repo.write("src/reader.rs", "use super::*;\nfn call(words: Vec<u32>) -> u32 {\n    let words: Vec<u32> = words;\n    words(1)\n}\nfn use_callback() { call(CALLBACK); }\n");
    repo.init_git();
    repo.commit_all("initial");
    repo.write(
        "src/source.rs",
        before
            .replace("x: u32)", "x: u32, _enabled: bool)")
            .replace("fn(T)", "fn(T, bool)"),
    );
    let context = repo.run_json("context", &["--git"]);
    let rows = context["changes"][0]["impacted_callers"]
        .as_array()
        .unwrap();
    assert!(
        rows.iter().any(|r| r["path"] == "src/reader.rs"
            && r["line"] == 3
            && r["symbols"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s == "words")),
        "{rows:?}"
    );
}

#[test]
fn rust_captured_closure_keeps_function_values_and_shadowing_callers() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.write(
        "Cargo.toml",
        "[package]\nname='callbacks'\nversion='0.1.0'\nedition='2024'\n",
    );
    repo.write(
        "src/lib.rs",
        "mod source; mod reader; mod real; mod via_glob;\n",
    );
    let signature =
        "pub(super) fn choose(x: u8) -> u8 { x }\npub(super) use self::choose as forwarding;\n";
    repo.write("src/source.rs", signature);
    repo.write(
        "src/via_glob.rs",
        "use super::source::*;\nfn f() {\n    let choose = |x| forwarding(x);\n    let _ = [1].map(|x| choose(x));\n}\n",
    );
    repo.write(
        "src/real.rs",
        "pub fn direct() { crate::source::choose(1); }\n",
    );
    let reader = r#"use super::*;
fn captured(xs: &[i32]) -> i32 {
    let choose = |x: i32| x + 1;
    xs.iter().map(|x| choose(*x)).sum()
}
fn forwarded() {
    let choose = crate::source::choose;
    let _ = [1].map(|x| choose(x));
}
fn wrapper() {
    let choose = |x| crate::source::choose(x);
    let _ = [1].map(|x| choose(x));
}
fn rebound(callback: fn(i32) -> i32) {
    let choose = |x: i32| x + 1;
    let choose = callback;
    let _ = [1].map(|x| choose(x));
}
fn reassigned() {
    let mut choose: fn(_) -> _ = |x| x;
    choose = crate::source::choose;
    let _ = [1].map(|x| choose(x));
}
fn shadowed(callbacks: &[fn(i32) -> i32]) {
    let choose = |x: i32| x + 1;
    callbacks.iter().for_each(|choose| { choose(1); });
}
"#;
    repo.write("src/reader.rs", reader);
    repo.init_git();
    repo.commit_all("initial");
    repo.write("src/source.rs", signature.replace("u8", "i32"));
    let context = repo.run_json("context", &["--git"]);
    let callers = context["changes"][0]["impacted_callers"]
        .as_array()
        .unwrap();
    assert!(
        callers.iter().any(|r| r["path"] == "src/real.rs"),
        "{callers:?}"
    );
    assert!(
        callers
            .iter()
            .any(|r| r["path"] == "src/via_glob.rs" && r["line"] == 3),
        "{callers:?}"
    );
    let hits = callers
        .iter()
        .filter(|r| r["path"] == "src/reader.rs")
        .map(|r| r["line"].as_u64().unwrap())
        .collect::<Vec<_>>();
    // captured の呼び出しだけを除き、関数値、ラッパー、再束縛、内側の引数の行を保つ。
    assert_eq!(hits, [6, 7, 10, 11, 16, 19, 20, 21, 25], "{callers:?}");
}

#[test]
fn rust_captured_closure_keeps_a_function_pointer_spelled_like_a_primitive() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.write(
        "Cargo.toml",
        "[package]\nname='callbacks'\nversion='0.1.0'\nedition='2024'\n",
    );
    repo.write(
        "src/lib.rs",
        "mod source; pub(crate) use source::{i32, CB}; mod reader;\n",
    );
    let source = "pub(crate) fn choose() {}\npub(crate) type i32 = fn();\npub(crate) const CB: i32 = choose;\n";
    repo.write("src/source.rs", source);
    repo.write("src/reader.rs", "use super::*;\nfn read() {\n    let choose = |x: i32| x;\n    let _ = [CB].map(|cb| choose(cb)());\n}\n");
    repo.init_git();
    repo.commit_all("initial");
    repo.write(
        "src/source.rs",
        source
            .replace("choose()", "choose(_: bool)")
            .replace("fn();", "fn(bool);"),
    );
    let context = repo.run_json("context", &["--git"]);
    let callers = context["changes"][0]["impacted_callers"]
        .as_array()
        .unwrap();
    assert!(
        callers
            .iter()
            .any(|r| r["path"] == "src/reader.rs" && r["line"] == 3),
        "{callers:?}"
    );
}

#[test]
fn rust_parent_visible_function_distinguishes_lexical_names_and_other_owners() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.write(
        "Cargo.toml",
        "[package]\nname='reports'\nversion='0.1.0'\nedition='2024'\n",
    );
    repo.write(
        "src/lib.rs",
        "mod producer; mod reader; mod rows; mod other; mod ambiguous;\n",
    );
    repo.write("src/other.rs", "pub fn record(value: u8) -> u8 { value }\n");
    repo.write(
        "src/producer.rs",
        "fn record(value: u8) -> u8 { value }\nfn trace() { record(1); }\n",
    );
    repo.write(
        "src/reader.rs",
        r#"use crate::other::record;
struct Row { data: u8 }
fn read(rows: Vec<Row>) {
    record(1);
    crate::other::record(2);
    let _ = rows.iter().map(|record| record.data);
    for record in rows { drop(record); }
    if let Some(record) = Some(Row { data: 3 }) { drop(record); }
}
"#,
    );
    repo.write(
        "src/ambiguous.rs",
        "use crate::producer::*; use crate::other::*;\nfn trace() { record(2); }\nfn entries() { for record in [1] { drop(record); } }\n",
    );
    repo.create_dir_all("src/rows");
    repo.write("src/rows.rs", "struct Row(u8); mod collect;\n");
    repo.write(
        "src/rows/collect.rs",
        r#"use super::*;
fn entries(rows: Vec<Row>) {
    let _ = rows.iter().map(|record| record.0);
    for record in rows { drop(record); }
    if let Some(record) = Some(Row(1)) { drop(record); }
    let record = || 1;
    let _ = record();
}
"#,
    );
    repo.init_git();
    repo.commit_all("initial");
    for (signature, args) in [
        ("pub(super) fn record(value: u8)", &["--git"][..]),
        (
            "pub(super) fn record(\n value: u8,\n)",
            &["--git", "--staged"][..],
        ),
    ] {
        repo.write(
            "src/producer.rs",
            format!("{signature} -> u8 {{ value }}\nfn trace() {{ record(1); }}\n"),
        );
        repo.stage_all();
        let result = repo.run_json("context", args);
        let callers = result["changes"][0]["impacted_callers"].as_array().unwrap();
        let paths: Vec<_> = callers
            .iter()
            .map(|row| row["path"].as_str().unwrap())
            .collect();
        assert_eq!(
            paths,
            ["src/ambiguous.rs", "src/ambiguous.rs", "src/producer.rs"],
            "{callers:?}"
        );
    }
    repo.write(
        "src/other.rs",
        "pub fn record(value: u8, extra: u8) -> u8 { value + extra }\n",
    );
    let result = repo.run_json("context", &["--git"]);
    let other = result["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["path"] == "src/other.rs")
        .unwrap();
    assert!(
        other["impacted_callers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["path"] == "src/reader.rs" && row["line"] == 3),
        "{other}"
    );
}

#[test]
fn rust_parent_visible_function_checks_each_binding_in_mixed_diffs() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    const PRODUCER: &str = "fn record(_: u8) {}\r\nfn inside() { record(0); }\r\n";
    const MODULES: &str = "mod producer;\nmod other;\nmod reader;\n";
    const READER: &str = "use crate::other;\nfn unrelated() {\n    other::record(1);\n    for record in [1] { std::hint::black_box(record); }\n}\n";
    const OTHER: &str = "pub(crate) fn record(_: u8) {}\n";
    repo.write(
        "Cargo.toml",
        "[package]\nname='mixed'\nversion='0.1.0'\nedition='2021'\n",
    );
    for (path, bytes) in [
        ("src/producer.rs", PRODUCER),
        ("src/lib.rs", MODULES),
        ("src/reader.rs", READER),
        ("src/other.rs", OTHER),
        ("README.md", "One.\n"),
    ] {
        repo.write(path, bytes);
    }
    repo.init_git();
    repo.git(["config", "core.autocrlf", "false"]);
    repo.commit_all("base");
    repo.write("src/producer.rs", format!("pub(super) {PRODUCER}"));
    repo.write("README.md", "Two.\n");
    let check = |cmd, flags: &[&str], expected: &[(&str, u64)]| {
        let result = repo.run_json(cmd, flags);
        let changes = result.get("impact").unwrap_or(&result)["changes"]
            .as_array()
            .unwrap();
        let producer = changes
            .iter()
            .find(|change| change["path"] == "src/producer.rs")
            .unwrap();
        let rows = producer["impacted_callers"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| {
                row["symbols"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| s == "record")
            })
            .map(|row| (row["path"].as_str().unwrap(), row["line"].as_u64().unwrap()))
            .collect::<Vec<_>>();
        assert_eq!(rows, expected, "{producer}");
    };
    check("context", &["--git"], &[("src/producer.rs", 1)]);
    repo.write("src/lib.rs", format!("{MODULES}mod audit;\n"));
    repo.write("src/audit.rs", "fn log() { crate::producer::record(3); }\n");
    repo.stage_all();
    let audit = [("src/audit.rs", 0), ("src/producer.rs", 1)];
    check("context", &["--git"], &audit);
    repo.write("src/producer.rs", PRODUCER);
    repo.write("src/reader.rs", READER.replace('\n', "\r\n"));
    check("context", &["--git", "--staged"], &audit);
    // 作業ツリーで同じ呼び出しが変更元を指しても、staged review は index の経路で照合する。
    repo.write(
        "src/reader.rs",
        READER.replace("use crate::other;", "use crate::producer as other;"),
    );
    check("review", &["--git", "--staged"], &audit);
    // direct staged は作業ツリーの参照位置を読む。import が違う行の所有元は確定しない。
    check(
        "context",
        &["--git", "--staged"],
        &[
            audit[0],
            audit[1],
            ("src/reader.rs", 2),
            ("src/reader.rs", 3),
        ],
    );
    repo.write("src/producer.rs", format!("pub(super) {PRODUCER}"));
    let rebound = [audit[0], audit[1], ("src/reader.rs", 2)];
    check("context", &["--git"], &rebound);
    repo.write("src/reader.rs", READER);
    repo.write("src/other.rs", "pub(super) use crate::producer::record;\n");
    check("context", &["--git"], &rebound);
    repo.write("src/other.rs", OTHER);
    repo.write("src/reader.rs", format!("{READER}use crate::other::*; use crate::producer::*;\nfn ambiguous() {{ record(2); }}\n"));
    check(
        "context",
        &["--git"],
        &[
            audit[0],
            audit[1],
            ("src/reader.rs", 3),
            ("src/reader.rs", 6),
        ],
    );
}

#[test]
fn rust_parent_glob_checks_each_widened_functions_module() {
    let repo = TestRepo::new();
    repo.create_dir_all("src/parent");
    repo.write(
        "Cargo.toml",
        "[package]\nname='owners'\nversion='0.1.0'\nedition='2021'\n",
    );
    repo.write("src/lib.rs", "mod producer; mod parent;\n");
    let files = [
        ("src/producer.rs", "fn first(_:u8) {}\n"),
        ("src/parent.rs", "fn second(_:u8) {}\nmod child;\n"),
    ];
    for (path, source) in files {
        repo.write(path, source);
    }
    repo.write("src/parent/child.rs", "use super::*;\nfn run(){\n    for second in [2]{drop(second);}\n    for first in [1]{drop(first);}\n    second(2);\n}\n");
    repo.init_git();
    repo.commit_all("base");
    for (path, source) in files {
        repo.write(path, format!("pub(super) {source}"));
    }
    let result = repo.run_json("context", &["--git"]);
    let changes = result["changes"].as_array().unwrap();
    let changed = |path| {
        changes
            .iter()
            .find(|change| change["path"] == path)
            .unwrap()
    };
    let callers = &changed("src/producer.rs")["impacted_callers"];
    assert!(callers.as_array().is_none_or(Vec::is_empty), "{callers}");
    let parent = changed("src/parent.rs");
    assert!(
        parent["impacted_callers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["path"] == "src/parent/child.rs"
                && row["line"] == 4
                && row["symbols"] == serde_json::json!(["second"])),
        "{parent}"
    );
}

#[test]
fn rust_parent_visible_function_checks_the_crate_root_of_a_dependency_glob() {
    for (declaration, expected) in [
        ("", false),
        ("extern crate self as dep;", true),
        (
            "macro_rules! alias { () => { extern crate self as dep; }; } alias!();",
            true,
        ),
    ] {
        let repo = TestRepo::new();
        repo.create_dir_all("src");
        repo.create_dir_all("dep/src");
        repo.write("Cargo.toml", "[package]\nname='reports'\nversion='0.1.0'\nedition='2024'\n[dependencies]\ndep={path='dep'}\n");
        repo.write(
            "dep/Cargo.toml",
            "[package]\nname='dep'\nversion='0.1.0'\nedition='2024'\n",
        );
        repo.write(
            "dep/src/lib.rs",
            "pub mod facade { pub fn something() {} }\n",
        );
        repo.write("src/lib.rs", format!("{declaration}\nmod producer; mod reader; mod other;\npub(crate) mod facade {{ pub(crate) use crate::producer::*; pub(crate) use crate::other::*; }}\n"));
        repo.write("src/other.rs", "pub(crate) fn record() {}\n");
        repo.write(
            "src/reader.rs",
            "use dep::facade::*;\nfn read() { for record in [1] { drop(record); } }\n",
        );
        repo.write("src/producer.rs", "fn record() {}\n");
        repo.init_git();
        repo.commit_all("initial");
        repo.write("src/producer.rs", "pub(super) fn record() {}\n");
        let result = repo.run_json("context", &["--git"]);
        let found = result["changes"][0]["impacted_callers"]
            .as_array()
            .is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["path"] == "src/reader.rs" && row["line"] == 1)
            });
        assert_eq!(found, expected, "{declaration}: {result}");
    }
}

#[test]
fn rust_private_function_distinguishes_tracing_fields_from_value_expressions() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.write("Cargo.toml", "[package]\nname='reports'\nversion='0.1.0'\nedition='2024'\n[dependencies]\ntracing='0.1'\n");
    repo.write(
        "Cargo.lock",
        include_str!("../fixtures/rust_tracing_fields/Cargo.lock"),
    );
    repo.write(
        "src/lib.rs",
        "mod producer; mod reader; mod custom; mod rebound; mod fake;\n",
    );
    repo.write("src/producer.rs", "pub(super) fn imports(x:u8)->u8 {x}\n");
    repo.write(
        "src/reader.rs",
        r#"use tracing::{debug, debug as log_info};
pub struct Counts {pub imports: Vec<u8>, pub total: Vec<u8>}
pub fn log(result: &Counts) {
    debug!(imports = result.total.len());
    debug!(total = result.imports.len());
    debug!(imports = result.imports.len(), "complete");
    log_info!(fields.imports = ?result.imports.len());
    tracing::debug!(total = %result.imports.len());
    debug!(imports = crate::producer::imports(1));
    let _ = crate::producer::imports(1);
}
fn nested(result: &Counts) {
    macro_rules! from_field { ($v:ident . $f:ident) => {{ let _=$v; crate::producer::$f(1) }}; }
    debug!(imports = from_field!(result.imports));
}
"#,
    );
    repo.write(
        "src/custom.rs",
        r#"use tracing::debug;
macro_rules! debug { ($f:ident = $v:expr) => { crate::producer::$f(1) }; }
fn custom() { let _ = debug!(imports = 0); }
"#,
    );
    repo.write(
        "src/fake.rs",
        "macro_rules! pick { ($f:ident = $v:expr) => { crate::producer::$f(1) }; } pub(crate) use pick as debug;\n",
    );
    repo.write(
        "src/rebound.rs",
        "use crate::fake as r#tracing;\nuse tracing::debug;\nfn log() { let _=debug!(imports = 0); }\n",
    );
    repo.init_git();
    repo.commit_all("initial");
    repo.write(
        "src/producer.rs",
        "pub(super) fn imports(x:u8,y:u8)->u8 {x+y}\n",
    );
    for staged in [false, true] {
        let args = if staged {
            repo.stage_all();
            repo.create_dir_all(".cargo");
            repo.write(
                ".cargo/config.toml",
                "[source.crates-io]\nreplace-with='other'\n",
            );
            &["--git", "--staged"][..]
        } else {
            &["--git"][..]
        };
        for result in [
            repo.run_json("context", args),
            repo.run_json("review", args)["impact"].take(),
        ] {
            let callers = result["changes"].as_array().unwrap()[0]["impacted_callers"]
                .as_array()
                .unwrap();
            let lines = |file: &str| {
                callers
                    .iter()
                    .filter(|c| c["path"] == file)
                    .map(|c| c["line"].as_u64().unwrap() + 1)
                    .collect::<Vec<_>>()
            };
            assert_eq!(lines("src/reader.rs"), [9, 10, 14], "{result}");
            assert_eq!(lines("src/custom.rs"), [3], "{result}");
            assert_eq!(lines("src/rebound.rs"), [3], "{result}");
        }
    }
}

fn distinct_function_workspace(update_caller: bool, print: bool, scenario: &str) -> TestRepo {
    let repo = TestRepo::new();
    repo.write("Cargo.toml", "[workspace]\nmembers = [\"crates/core-lib\", \"crates/fetch-lib\", \"crates/sched-lib\", \"crates/app\"]\nresolver = \"3\"\n[workspace.package]\nversion = \"0.1.0\"\nedition = \"2024\"\n");
    for (package, dependencies) in [
        ("core-lib", ""),
        ("fetch-lib", "core-lib = { path = '../core-lib' }"),
        ("sched-lib", "core-lib = { path = '../core-lib' }"),
        (
            "app",
            "core-lib = { path = '../core-lib' }\nfetch-lib = { path = '../fetch-lib' }\nsched-lib = { path = '../sched-lib' }",
        ),
    ] {
        repo.create_dir_all(format!("crates/{package}/src"));
        repo.write(format!("crates/{package}/Cargo.toml"), format!("[package]\nname = '{package}'\nversion.workspace = true\nedition.workspace = true\n[dependencies]\n{dependencies}\n"));
    }
    for (path, source) in [
        (
            "core-lib/src/lib.rs",
            "pub mod catalog; pub mod image_ref; pub mod paths;\n",
        ),
        (
            "core-lib/src/catalog.rs",
            "pub fn resolve(names: &[&str]) -> Vec<String> { names.iter().map(|name| name.to_string()).collect() }\n",
        ),
        (
            "core-lib/src/paths.rs",
            "pub struct AppPaths { pub root: String }\nimpl AppPaths { pub fn resolve() -> Self { Self { root: String::new() } } }\n",
        ),
        (
            "core-lib/src/image_ref.rs",
            "pub fn expand(html: &str, mut resolve: impl FnMut(&str) -> Option<String>) -> String { match resolve(html) { Some(url) => url, None => html.to_string() } }\npub fn expand_local(html: &str) -> String { let resolve = |text: &str| Some(text.to_uppercase()); resolve(html).unwrap_or_default() }\n",
        ),
        (
            "fetch-lib/src/lib.rs",
            "mod engine; pub use engine::absolute;\n",
        ),
        (
            "fetch-lib/src/engine.rs",
            "use core_lib::image_ref::expand;\npub fn absolute(raw: &str) -> Option<String> { let raw = expand(raw, |_| None); Some(raw).and_then(|raw| resolve(&raw, \"https://example.com\")) }\nfn resolve(raw: &str, base: &str) -> Option<String> { Some(format!(\"{base}/{raw}\")) }\n",
        ),
        (
            "sched-lib/src/lib.rs",
            "mod facts; mod resolve; pub use facts::local;\n",
        ),
        (
            "sched-lib/src/resolve.rs",
            "pub struct Local { pub name: String }\n",
        ),
        (
            "sched-lib/src/facts.rs",
            "use core_lib::paths::AppPaths;\nuse crate::resolve::Local;\npub fn local() -> Local { let root = AppPaths { root: String::new() }.root; crate::resolve::Local { name: root } }\n",
        ),
        (
            "app/src/services.rs",
            "pub fn sources() -> Vec<String> { core_lib::catalog::resolve(&[\"a\", \"b\"]) }\n",
        ),
    ] {
        repo.write(format!("crates/{path}"), source);
    }
    let output = if print {
        "println!(\"{} {:?} {:?}\", paths.root, fetch_lib::absolute(\"a\"), services::sources());"
    } else {
        "let _ = (paths.root, fetch_lib::absolute(\"a\"), services::sources());"
    };
    repo.write("crates/app/src/main.rs", format!("mod services;\nuse core_lib::paths::AppPaths;\nfn main() {{ let paths = AppPaths::resolve(); let _ = sched_lib::local(); {output} }}\n"));
    match scenario {
        "module alias" => repo.write("crates/app/src/main.rs", "use core_lib::catalog as AppPaths;\nfn main() { let _ = AppPaths::resolve(&[\"a\"]); }\n"),
        "local crate name" => repo.write("crates/app/src/main.rs", "mod core_lib { pub mod paths { pub use ::core_lib::catalog as AppPaths; } }\nuse core_lib::paths::AppPaths;\nfn main() { let _ = AppPaths::resolve(&[\"a\"]); }\n"),
        "type alias" => repo.write("crates/core-lib/src/paths.rs", "pub type AppPaths = String;\n"),
        "conditional type" => repo.write("crates/core-lib/src/paths.rs", "#[cfg(feature = \"enabled\")] pub struct AppPaths;\n"),
        "macro shadow" => repo.write("crates/app/src/main.rs", "use core_lib::paths::AppPaths;\nmacro_rules! println { ($($arg:tt)*) => {}; }\nfn main() { let _ = AppPaths::resolve(); println!(\"ready\"); }\n"),
        "compiler config" => {
            repo.create_dir_all(".cargo");
            repo.write(".cargo/config.toml", "[build]\nrustflags = [\"--extern\", \"core_lib=other.rlib\"]\n");
        }
        "renamed" => {
            repo.write("crates/app/Cargo.toml", "[package]\nname = 'app'\nversion.workspace = true\nedition.workspace = true\n[dependencies]\nshared = { package = 'core-lib', path = '../core-lib' }\nfetch-lib = { path = '../fetch-lib' }\nsched-lib = { path = '../sched-lib' }\n");
            repo.write("crates/app/src/main.rs", format!("mod services;\nuse shared::paths::AppPaths;\nfn main() {{ let paths = AppPaths::resolve(); let _ = sched_lib::local(); {output} }}\n"));
            repo.write("crates/app/src/services.rs", "pub fn sources() -> Vec<String> { shared::catalog::resolve(&[\"a\", \"b\"]) }\n");
        }
        "plain" => {}
        _ => panic!("unknown scenario: {scenario}"),
    }
    repo.init_git();
    repo.commit_all("initial");
    repo.write("crates/core-lib/src/catalog.rs", "pub fn resolve(names: &[&str], upper: bool) -> Vec<String> { names.iter().map(|name| if upper { name.to_uppercase() } else { name.to_string() }).collect() }\n");
    if update_caller {
        let crate_name = if scenario == "renamed" {
            "shared"
        } else {
            "core_lib"
        };
        repo.write("crates/app/src/services.rs", format!("pub fn sources() -> Vec<String> {{ {crate_name}::catalog::resolve(&[\"a\", \"b\"], false) }}\n"));
    }
    repo
}

#[test]
fn impact_rust_distinguishes_workspace_function_uses() {
    for print in [false, true] {
        for update in [false, true] {
            let repo = distinct_function_workspace(update, print, "plain");
            let context = repo.run_json("context", &["--git"]);
            let callers: Vec<_> = context["changes"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|change| change["impacted_callers"].as_array().into_iter().flatten())
                .map(|caller| caller["path"].as_str().unwrap())
                .collect();
            assert_eq!(
                callers,
                vec!["crates/app/src/services.rs"],
                "{print} / {update}: {context}"
            );
            let output = cargo_bin()
                .args(["impact", "--git", "--dir"])
                .arg(repo.root())
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(i32::from(!update)), "{context}");
            assert!(
                context["changes"].as_array().unwrap().iter().all(|change| {
                    change["low_confidence_callers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .all(|caller| caller["path"] != "crates/core-lib/src/image_ref.rs")
                }),
                "{context}"
            );
            if update && !print {
                let references = repo.run_json("refs", &["--name", "resolve"]);
                for path in [
                    "crates/app/src/main.rs",
                    "crates/core-lib/src/image_ref.rs",
                    "crates/sched-lib/src/facts.rs",
                ] {
                    assert!(
                        references["refs"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|reference| reference["path"] == path),
                        "{references}"
                    );
                }
            }
        }
    }
}

#[test]
fn impact_rust_external_associated_types_require_binding_proof() {
    for scenario in [
        "module alias",
        "local crate name",
        "type alias",
        "conditional type",
        "macro shadow",
        "compiler config",
    ] {
        let repo = distinct_function_workspace(true, true, scenario);
        let context = repo.run_json("context", &["--git"]);
        assert!(
            context["changes"].as_array().unwrap().iter().any(|change| {
                change["impacted_callers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|caller| caller["path"] == "crates/app/src/main.rs")
            }),
            "{scenario}: {context}"
        );
    }
    let repo = distinct_function_workspace(true, true, "renamed");
    let context = repo.run_json("context", &["--git"]);
    assert!(
        context["changes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|change| change["impacted_callers"]
                .as_array()
                .into_iter()
                .flatten()
                .all(|caller| caller["path"] != "crates/app/src/main.rs")),
        "{context}"
    );
}

#[test]
fn impact_rust_typed_let_pattern_with_local_items_is_not_a_call() {
    let repo = TestRepo::new();
    repo.create_dir_all("src/sentence");
    repo.create_dir_all("src/server");
    repo.write(
        "Cargo.toml",
        "[package]\nname = 'sample'\nversion = '0.1.0'\nedition = '2024'\n",
    );
    repo.write("src/lib.rs", "mod sentence;\nmod server;\n");
    repo.write("src/sentence.rs", "mod clause;\nmod client;\n");
    repo.write("src/server.rs", "mod admin;\n");
    repo.write(
        "src/sentence/clause.rs",
        "pub(super) fn proposal(raw: i32) -> i32 { raw }\n",
    );
    repo.write(
        "src/server/admin.rs",
        "use super::*;\n\
         pub fn read(enabled: bool) -> i32 {\n\
         use std::num::NonZeroU32;\n\
         match enabled {\n\
         true => {\n\
         struct Request { score: NonZeroU32 }\n\
         let proposal: Request = Request { score: NonZeroU32::MIN };\n\
         proposal.score.get() as i32\n\
         }\n\
         false => 0,\n\
         }\n\
         }\n",
    );
    repo.write(
        "src/sentence/client.rs",
        "use super::clause::proposal;\n\
         pub fn call() -> i32 {\n\
         struct Local;\n\
         let proposal: i32 = proposal(1);\n\
         proposal\n\
         }\n",
    );
    repo.init_git();
    repo.commit_all("initial");
    repo.write(
        "src/sentence/clause.rs",
        "pub(super) fn proposal(raw: i32, offset: i32) -> i32 { raw + offset }\n",
    );

    let context = repo.run_json_in(
        "src",
        std::iter::empty::<(&str, &str)>(),
        "context",
        &["--git"],
    );
    let change = context["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["path"] == "sentence/clause.rs")
        .unwrap();
    let callers = change["impacted_callers"].as_array().unwrap();
    assert!(
        !callers
            .iter()
            .any(|caller| caller["path"] == "server/admin.rs" && caller["line"] == 6),
        "{context}"
    );
    assert!(
        callers
            .iter()
            .any(|caller| caller["path"] == "sentence/client.rs" && caller["line"] == 3),
        "{context}"
    );
}

#[test]
fn impact_rust_distinguishes_registry_calls_from_private_functions() {
    for (stale, shadowed) in [(false, false), (true, false), (false, true)] {
        let outer = TestRepo::new();
        outer.init_git();
        let repo = TestRepo::new_in(outer.root());
        repo.create_dir_all("src");
        repo.write(
            "Cargo.toml",
            "[package]\nname = 'sample'\nversion = '0.1.0'\nedition = '2024'\n[dependencies]\nsha2 = '0.10'\n",
        );
        let crate_root = if shadowed {
            "mod cache;\nmod checksum;\nmod r#sha2 {}\n"
        } else {
            "mod cache;\nmod checksum;\n"
        };
        repo.write("src/lib.rs", crate_root);
        repo.write(
            "src/checksum.rs",
            "use sha2::{Digest, Sha256};\n\
            pub fn sum(bytes: &[u8]) -> [u8; 32] {\n    Sha256::digest(bytes).into()\n}\n",
        );
        let child_module = if stale {
            repo.create_dir_all("src/cache");
            repo.write(
                "src/cache/child.rs",
                "use crate::cache as Sha256;\npub fn stale() -> usize { Sha256::digest(b\"ab\") }\n",
            );
            "mod child;\n"
        } else {
            ""
        };
        let before = format!(
            "fn digest(bytes: &[u8]) -> usize {{ bytes.len() }}\n\
             pub fn key() -> usize {{ digest(b\"ab\") }}\n{child_module}"
        );
        repo.write("src/cache.rs", &before);
        repo.init_git();
        repo.commit_all("initial");
        repo.write(
            "src/cache.rs",
            before
                .replace("bytes: &[u8])", "bytes: &[u8], mode: bool)")
                .replace("bytes.len()", "bytes.len() + usize::from(mode)")
                .replace("digest(b\"ab\")", "digest(b\"ab\", true)"),
        );

        let context = repo.run_json("context", &["--git"]);
        let change = context["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|change| change["path"] == "src/cache.rs")
            .unwrap();
        let paths: Vec<_> = change["impacted_callers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|caller| caller["path"].as_str())
            .collect();
        assert_eq!(paths.contains(&"src/checksum.rs"), shadowed, "{context}");
        assert_eq!(paths.contains(&"src/cache/child.rs"), stale, "{context}");
    }
}

#[test]
fn impact_rust_associated_paths_ignore_unrelated_file_syntax() {
    for (declaration, extra, body, imported) in [
        (
            "pub struct Catalog;",
            "",
            "let sizes = vec![1usize, 2]; sizes.len() +",
            false,
        ),
        ("#[derive(Debug)]\npub struct Catalog;", "", "", false),
        (
            "pub struct Catalog;",
            "mod unrelated { pub struct Other; }",
            "",
            false,
        ),
        (
            "pub struct Catalog;",
            "#[cfg(test)] mod tests { use super::*; #[test] fn works() { assert!(true); } }",
            "",
            false,
        ),
        (
            "pub struct Catalog;",
            "pub fn first<T: Copy>(items: &[T]) -> Option<T> { items.first().copied() }",
            "",
            false,
        ),
        ("pub struct Catalog;", "", "", true),
        (
            "pub struct Catalog;",
            "#[cfg(test)] mod tests { use super::*; }",
            "",
            true,
        ),
    ] {
        for actual in [false, true] {
            let repo = TestRepo::new();
            repo.create_dir_all("src");
            repo.write(
                "Cargo.toml",
                "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            );
            repo.write(
                "src/lib.rs",
                "pub mod catalog;\npub mod report;\npub mod text;\n",
            );
            repo.write(
                "src/text.rs",
                "pub(crate) fn parse(input: &str) -> usize { input.len() }\n",
            );
            let total = format!("pub fn total() -> usize {{ {body} Catalog::parse(\"x\") }}\n");
            repo.write("src/catalog.rs", format!("{declaration}\nimpl Catalog {{ pub fn parse(input: &str) -> usize {{ input.len() * 2 }} }}\n{extra}\n{}", if imported { "" } else { &total }));
            repo.write(
                "src/report.rs",
                format!(
                    "{}{}",
                    if imported {
                        format!("use crate::catalog::Catalog;\n{total}")
                    } else {
                        String::new()
                    },
                    if actual {
                        "pub fn actual() -> usize { crate::text::parse(\"x\") }\n"
                    } else {
                        ""
                    }
                ),
            );
            repo.init_git();
            repo.commit_all("initial");
            repo.write(
                "src/text.rs",
                "pub(crate) fn parse(input: &str, base: usize) -> usize { input.len() + base }\n",
            );
            let context = repo.run_json("context", &["--git"]);
            let callers = context["changes"][0]["impacted_callers"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            assert_eq!(
                callers.len(),
                usize::from(actual),
                "{declaration} / {extra} / {imported}: {context}"
            );
            let output = cargo_bin()
                .args(["impact", "--dir", repo.root().to_str().unwrap(), "--git"])
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(i32::from(actual)), "{context}");
        }
    }
}

#[test]
fn impact_rust_associated_paths_keep_unknown_or_shadowed_type_bindings() {
    for consumer in [
        "pub struct Catalog; make_items!(); pub fn total() -> usize { Catalog::parse(\"x\") }",
        "pub struct Catalog; macro_rules! make_items { () => {} } pub fn total() -> usize { Catalog::parse(\"x\") }",
        "use crate::text as Catalog; pub fn total() -> usize { Catalog::parse(\"x\") }",
        "pub struct Catalog; pub fn total<Catalog>() -> usize { Catalog::parse(\"x\") }",
        "pub struct Catalog; pub fn total<r#Catalog>() -> usize { Catalog::parse(\"x\") }",
        "pub struct Catalog; pub trait Other<Catalog> { fn total() -> usize { Catalog::parse(\"x\") } }",
        "pub struct Katalog; pub fn total<Katalog>() -> usize { Katalog::parse(\"x\") }",
        "pub struct Catalog; pub fn total() -> usize { use crate::text as Catalog; Catalog::parse(\"x\") }",
        "pub struct Catalog; pub fn total() -> usize { type Catalog = crate::text::Catalog; Catalog::parse(\"x\") }",
        "pub struct Catalog; pub fn total() -> usize { mod r#Catalog { pub use crate::text::parse; } Catalog::parse(\"x\") }",
        "use custom::Debug; #[derive(Debug)] pub struct Catalog; pub fn total() -> usize { Catalog::parse(\"x\") }",
    ] {
        let repo = TestRepo::new();
        repo.create_dir_all("src");
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        repo.write("src/lib.rs", "mod text;\nmod consumer;\n");
        repo.write(
            "src/text.rs",
            "pub(crate) fn parse(input: &str) -> usize { input.len() }\n",
        );
        repo.write("src/consumer.rs", consumer);
        repo.init_git();
        repo.commit_all("initial");
        repo.write(
            "src/text.rs",
            "pub(crate) fn parse(input: &str, base: usize) -> usize { input.len() + base }\n",
        );
        let context = repo.run_json("context", &["--git"]);
        assert!(
            context["changes"][0]["impacted_callers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|caller| caller["path"] == "src/consumer.rs"),
            "{consumer}: {context}"
        );
    }
}

fn rust_scope_repo(consumer: &str) -> TestRepo {
    let repo = TestRepo::new();
    repo.write("api.rs", "pub fn comments() -> usize { 1 }\n");
    repo.write("consumer.rs", consumer);
    repo.init_git();
    repo.commit_all("initial");
    repo.write("api.rs", "pub fn comments() -> u32 { 1 }\n");
    repo
}

fn private_stamp_repo(child: &str, worker: &str) -> TestRepo {
    let repo = TestRepo::new();
    repo.create_dir_all("src/cleaner");
    repo.write(
        "Cargo.toml",
        "[package]\nname='clocks'\nversion='0.1.0'\nedition='2024'\n",
    );
    repo.write("src/lib.rs", "mod cleaner; mod worker;\n");
    repo.write(
        "src/cleaner.rs",
        "mod child;\nfn stamp(id: &u8) -> u8 { *id }\npub fn clean() { let _ = stamp(&1); }\n",
    );
    repo.write("src/cleaner/child.rs", child);
    repo.write("src/worker.rs", worker);
    repo.init_git();
    repo.commit_all("initial");
    repo
}

const STAMP_WITH_EXTRA_ARG: &str = "mod child;\nfn stamp(id: &u8, _enabled: bool) -> u8 { *id }\npub fn clean() { let _ = stamp(&1, true); }\n";

fn stamp_callers(context: &serde_json::Value, path: &str) -> Vec<u64> {
    context["changes"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|change| change["impacted_callers"].as_array().into_iter().flatten())
        .filter(|site| site["path"] == path)
        .map(|site| site["line"].as_u64().unwrap())
        .collect()
}

#[test]
fn impact_rust_scope_mutable_data_after_statement_macro_is_local() {
    let repo = private_stamp_repo(
        "pub fn child() {}\n",
        r#"use super::*;
use std::time::Instant;
macro_rules! tick { () => { std::hint::spin_loop() }; }
pub fn run(done: bool) {
    let mut stamp: Option<Instant> = None;
    tick!();
    loop {
        if done {
            stamp = Some(Instant::now());
        }
        stamp.get_or_insert_with(Instant::now);
        break;
    }
}
"#,
    );
    for after in [
        STAMP_WITH_EXTRA_ARG,
        "mod child;\nfn stamp(id: &u8) -> u16 { u16::from(*id) }\npub fn clean() { let _value = stamp(&1); }\n",
    ] {
        repo.write("src/cleaner.rs", after);
        let context = repo.run_json("context", &["--git"]);
        assert!(
            stamp_callers(&context, "src/worker.rs").is_empty(),
            "{context}"
        );
        let output = cargo_bin()
            .args(["impact", "--git", "--dir"])
            .arg(repo.root())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let refs = repo.run_json("refs", &["--name", "stamp"]);
    let lines: Vec<_> = refs["refs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|site| site["path"] == "src/worker.rs")
        .map(|site| site["ln"].as_u64().unwrap())
        .collect();
    assert_eq!(lines, [4, 8, 10]);
}

#[test]
fn impact_rust_scope_mutable_data_keeps_calls_and_macro_rebindings() {
    let repo = private_stamp_repo(
        "pub fn child() { super::stamp(&1); }\n",
        r#"use super::*;
macro_rules! tick { () => { std::hint::spin_loop() }; }
macro_rules! replace { ($name:ident) => { let $name = [|| 1]; }; }
fn uncertain(callback: fn(&u8) -> u8) {
    let mut stamp = callback;
    tick!();
    stamp(&1);
    let _alias = stamp;
    stamp.clone()(&1);
}
fn shadow() {
    let mut stamp: Option<u8> = None;
    replace!(stamp);
    stamp.len();
}
"#,
    );
    repo.write("src/cleaner.rs", STAMP_WITH_EXTRA_ARG);
    let context = repo.run_json("context", &["--git"]);
    assert_eq!(
        stamp_callers(&context, "src/cleaner/child.rs"),
        [0],
        "{context}"
    );
    assert_eq!(
        stamp_callers(&context, "src/worker.rs"),
        [6, 7, 8, 12, 13],
        "{context}"
    );
}

#[test]
fn impact_rust_scope_tracks_tuple_closures_and_ordered_let_bindings() {
    let consumer = r#"use crate::api::comments;
fn rows(pairs: &[(usize, Vec<u8>)]) {
    fn unrelated() {}
    pairs.iter().for_each(|(_, comments)| {
        let _ = comments.len();
    });
    assert_eq!(0, 0);
    let comments = Vec::<u8>::new();
    let _ = comments[0];
}
fn real() {
    let comments = comments();
    let _ = crate::api::comments;
    { let comments = Vec::<u8>::new(); let _ = comments.len(); }
}
fn outside() {
    { let comments = Vec::<u8>::new(); let _ = comments.len(); }
    let _ = comments;
}
macro_rules! forward { ($f:ident) => { crate::api::$f() }; }
fn macros() {
    let comments = Vec::<u8>::new();
    let _ = forward!(comments);
}
macro_rules! replace { ($f:ident) => { let $f = [crate::api::$f]; }; }
fn function_values() {
    let pairs = [(0, crate::api::comments)];
    pairs.into_iter().for_each(|(_, comments)| {
        let _: usize = comments();
        let _: fn() -> usize = comments;
    });
    let arrays = [(0, [crate::api::comments])];
    arrays.into_iter().for_each(|(_, comments)| {
        let _: usize = comments[0]();
    });
    let comments = [1u8];
    replace!(comments);
    let _: usize = comments[0]();
}
"#;
    let repo = rust_scope_repo(consumer);
    // 別のモジュールにあるマクロ定義で、全局的な標準マクロの証明は成立しない。
    repo.write("other.rs", "macro_rules! dbg { () => {}; }\n");
    for staged in [false, true] {
        if staged {
            repo.git(["add", "api.rs", "other.rs"]);
        }
        let mut args = vec!["--git"];
        if staged {
            args.push("--staged");
        }
        let context = repo.run_json("context", &args);
        let rows: Vec<_> = context["changes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|change| change["path"] == "api.rs")
            .flat_map(|change| change["impacted_callers"].as_array().into_iter().flatten())
            .filter(|caller| caller["path"] == "consumer.rs")
            .map(|caller| caller["line"].as_u64().unwrap() + 1)
            .collect();
        assert_eq!(
            rows,
            [12, 13, 18, 23, 29, 30, 34, 37, 38],
            "{staged}: {context}"
        );
    }
}

#[test]
fn impact_rust_scope_checks_the_integration_targets_assertion_macro() {
    for mode in ["plain", "shadow", "rehost"] {
        let shadow = mode != "plain";
        let repo = TestRepo::new();
        repo.create_dir_all("src");
        repo.create_dir_all("tests/cases");
        repo.write(
            "Cargo.toml",
            "[package]\nname='sample'\nversion='0.1.0'\nedition='2021'\n",
        );
        repo.write("src/lib.rs", "pub fn comments(n: u8) -> u8 { n }\n");
        let extra = if mode == "shadow" {
            "macro_rules! assert_eq { ($f:ident.len(), $n:expr) => {{ let _ = sample::$f(1); }}; }"
        } else {
            ""
        };
        repo.write(
            "tests/cases.rs",
            format!("mod cases {{ {extra}\nmod data; mod check; }}\n"),
        );
        repo.write(
            "tests/cases/data.rs",
            "pub(super) fn rows()->Vec<u8> { vec![1] }\n",
        );
        repo.write("tests/cases/check.rs", "use super::data::*;\npub fn check() {\n let comments = rows();\n assert_eq!(comments.len(), 1);\n let _ = comments[0];\n}\n");
        let other = if mode == "rehost" {
            r#"mod data { pub(super) fn rows()->Vec<u8>{std::vec![1]} }
macro_rules! assert_eq { ($f:ident.len(),$n:expr)=>{{let _=sample::$f(1);}}; }
macro_rules! vec { ($a:ident)=>{#[$a = "cases/check.rs"] mod relocated;}; }
vec![path];"#
        } else {
            "fn data() { let path=2; assert_eq!([2], [path]); let _=vec![path]; }"
        };
        repo.write(
            "tests/other.rs",
            format!("{other}\nconst _: &str = \"K\"; // K\n"),
        );
        repo.init_git();
        repo.commit_all("initial");
        repo.write(
            "src/lib.rs",
            "pub fn comments(n: u8, extra: u8) -> u8 { n + extra }\n",
        );
        for args in [vec!["--git"], vec!["--git", "--staged"]] {
            if args.len() > 1 {
                repo.stage_all();
            }
            let context = repo.run_json("context", &args);
            let calls = context["changes"][0]["impacted_callers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|c| c["path"] == "tests/cases/check.rs")
                .collect::<Vec<_>>();
            assert_eq!(calls.iter().any(|c| c["line"] == 3), shadow, "{context}");
            if !shadow {
                assert!(calls.is_empty(), "{context}");
            }
        }
    }
}

#[test]
fn impact_rust_scope_inner_let_with_child_test_glob_preserves_real_calls() {
    for test_import in ["use super::*;", "use super::first_gap;"] {
        for actual_call in ["", "crate::jobs::start", "start"] {
            let repo = TestRepo::new();
            repo.create_dir_all("src");
            repo.write(
                "Cargo.toml",
                "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            );
            repo.write("src/lib.rs", "mod jobs;\nmod runs;\n");
            repo.write("src/jobs.rs", "pub fn start(n: u32) -> u32 {\n n + 1\n}\n");
            let caller = if actual_call.is_empty() {
                String::new()
            } else {
                format!(
                    "{}pub fn actual() -> u32 {{ {actual_call}(1) }}\n",
                    if actual_call == "start" {
                        "use crate::jobs::*;\n"
                    } else {
                        ""
                    }
                )
            };
            repo.write(
                "src/runs.rs",
                format!(
                    r#"pub fn first_gap(values: &[u32]) -> Option<usize> {{
    let mut cursor = 0;
    while let Some(offset) = values[cursor..].iter().position(|v| *v == 0) {{
        let start = cursor + offset;
        if start > 2 {{
            return Some(start);
        }}
        cursor = start + 1;
    }}
    None
}}

#[cfg(test)]
mod tests {{
    {test_import}
    #[test]
    fn finds_gap() {{
        assert_eq!(first_gap(&[1, 1, 1, 0]), Some(3));
    }}
}}
{caller}"#
                ),
            );
            repo.init_git();
            repo.commit_all("initial");
            repo.write("src/jobs.rs", "pub fn start(n: u64) -> u64 {\n n + 1\n}\n");

            let context = repo.run_json("context", &["--git"]);
            let callers = context["changes"][0]["impacted_callers"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            assert!(
                callers.iter().all(|caller| {
                    caller["path"] != "src/runs.rs"
                        || !matches!(caller["line"].as_u64().unwrap(), 3 | 4 | 5 | 7)
                }),
                "{test_import}, {actual_call}: {context}"
            );
            assert_eq!(
                callers.iter().any(|caller| caller["path"] == "src/runs.rs"),
                !actual_call.is_empty(),
                "{test_import}, {actual_call}: {context}"
            );
            let output = cargo_bin()
                .args([
                    "review",
                    "--dir",
                    repo.root().to_str().unwrap(),
                    "--git",
                    "--hook",
                ])
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(i32::from(!actual_call.is_empty())),
                "{test_import}, {actual_call}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[test]
fn impact_rust_scope_review_keeps_calls_through_same_named_function_aliases() {
    for (consumer, call_line) in [
        (
            "pub fn total() -> usize {\n let comments;\n (comments,) = (crate::api::comments,);\n comments()\n}\n",
            3,
        ),
        (
            "pub fn total() -> usize {\n let r#comments;\n r#comments = crate::api::comments;\n comments()\n}\n",
            3,
        ),
        (
            "pub fn total() -> usize {\n let comments;\n let capture = || { comments = crate::api::comments; };\n comments()\n}\n",
            3,
        ),
        (
            "pub fn total() -> usize {\n let comments;\n comments = crate::api::comments;\n comments()\n}\n",
            3,
        ),
        (
            "pub fn total() -> usize {\n let mut comments = || 1usize;\n comments = crate::api::comments;\n comments()\n}\n",
            3,
        ),
        (
            "pub fn total(mut comments: fn() -> usize) -> usize {\n comments = crate::api::comments;\n comments()\n}\n",
            2,
        ),
        (
            "use crate::api::comments;\npub fn total() -> usize {\n let comments;\n comments = crate::api::r#comments;\n comments()\n}\n",
            4,
        ),
        (
            "pub fn total() -> usize {\n let comments;\n comments = identity!(crate::api::comments);\n comments()\n}\n",
            3,
        ),
        (
            "pub fn total() -> usize {\n let comments = crate::api::comments;\n comments()\n}\n",
            2,
        ),
        (
            "use crate::api::comments;\npub fn total() -> usize {\n let comments = comments;\n comments()\n}\n",
            3,
        ),
        (
            "pub fn total() -> usize {\n let comments = 1;\n let comments = crate::api::comments;\n comments()\n}\n",
            3,
        ),
        (
            "pub fn total(comments: usize) -> usize {\n let comments = crate::api::comments;\n comments()\n}\n",
            2,
        ),
        (
            "pub fn total() -> usize {\n let comments = 1;\n #[cfg(feature=\"x\")] let comments = crate::api::comments;\n comments()\n}\n",
            3,
        ),
        (
            "pub fn total() -> usize {\n let comments = identity!(crate::api::comments);\n comments()\n}\n",
            2,
        ),
        (
            "pub fn total() -> usize {\n let comments = || crate::api::comments();\n comments()\n}\n",
            2,
        ),
        (
            "pub fn total() -> usize {\n let r#comments = crate::api::comments;\n comments()\n}\n",
            2,
        ),
    ] {
        let repo = rust_scope_repo(consumer);
        let output = cargo_bin()
            .args(["impact", "--dir", repo.root().to_str().unwrap(), "--git"])
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(1),
            "{consumer}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let context = repo.run_json("context", &["--git"]);
        assert!(
            context["changes"][0]["impacted_callers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|caller| caller["path"] == "consumer.rs" && caller["line"] == call_line),
            "{consumer}: {context}"
        );
    }
}

#[test]
fn impact_rust_scope_review2_keeps_body_only_changes_when_same_named_items_are_added() {
    let before = "pub fn comments() -> usize {\n 1\n}\npub struct B;\n\n\n\n\n\n\n\n\n\n\n\n\n";
    let mut failures = Vec::new();
    for added in [
        "impl B { pub fn comments(&self) -> usize { 3 } }\n",
        "pub mod legacy { pub const comments: usize = 1; }\n",
    ] {
        let repo = TestRepo::new();
        repo.write("api.rs", before);
        repo.write(
            "consumer.rs",
            "pub fn f() -> usize { crate::api::comments() }\n",
        );
        repo.init_git();
        repo.commit_all("initial");
        repo.write("api.rs", format!("{}{added}", before.replace(" 1", " 2")));
        let output = cargo_bin()
            .args(["impact", "--dir", repo.root().to_str().unwrap(), "--git"])
            .output()
            .unwrap();
        let context = repo.run_json("context", &["--git"]);
        let blocking = context["changes"].as_array().unwrap().iter().any(|change| {
            change["impacted_callers"]
                .as_array()
                .is_some_and(|callers| !callers.is_empty())
        });
        if !output.status.success() || blocking {
            failures.push(format!(
                "{added}: exit={:?} {context}",
                output.status.code()
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn impact_rust_scope_review_keeps_old_constant_patterns_when_kind_becomes_function() {
    for (consumer, expected_line) in [
        (
            "use crate::api::comments;\npub fn f(v: u8) -> u8 {\n let comments = v else { return 0; };\n comments\n}\n",
            3,
        ),
        (
            "pub fn f(v: u8) -> u8 {\n use crate::api::comments; let comments = v else { return 0; }; comments\n}\n",
            1,
        ),
    ] {
        let repo = TestRepo::new();
        repo.write(
            "api.rs",
            "#[allow(non_upper_case_globals)]\npub const comments: u8 = 1;\n",
        );
        repo.write("consumer.rs", consumer);
        repo.init_git();
        repo.commit_all("initial");
        repo.write("api.rs", "pub fn comments() -> u8 { 1 }\n");
        let context = repo.run_json("context", &["--git"]);
        let output = cargo_bin()
            .args(["impact", "--dir", repo.root().to_str().unwrap(), "--git"])
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(1),
            "{context}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            context["changes"][0]["impacted_callers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|caller| caller["path"] == "consumer.rs" && caller["line"] == expected_line),
            "{context}"
        );
    }
}

#[test]
fn impact_rust_scope_keeps_other_source_and_mixed_kind_changes() {
    for (before, after, other_source) in [
        (
            "pub fn comments() -> usize { 1 }\n",
            "pub fn comments() -> u32 { 1 }\n",
            true,
        ),
        (
            "pub fn comments() -> usize { 1 }\npub mod values {\n pub const comments: usize = 1;\n}\n",
            "pub fn comments() -> u32 { 1 }\npub mod values {\n pub const comments: u32 = 1;\n}\n",
            false,
        ),
        (
            "pub fn comments() -> usize { 1 }\n",
            "pub const comments: usize = 1;\n",
            false,
        ),
        (
            "pub struct comments;\n",
            "pub struct comments { pub value: u8 }\n",
            false,
        ),
    ] {
        let repo = TestRepo::new();
        repo.write("api.rs", before);
        if other_source {
            repo.write("values.rs", "pub const comments: usize = 1;\n");
        }
        repo.write("consumer.rs", "use crate::api::*;\nuse crate::values::*;\nfn f() {\n let comments = 1;\n comments;\n}\n");
        repo.init_git();
        repo.commit_all("initial");
        repo.write("api.rs", after);
        if other_source {
            repo.write("values.rs", "pub const comments: u32 = 1;\n");
        }
        let output = cargo_bin()
            .args(["impact", "--dir", repo.root().to_str().unwrap(), "--git"])
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(1),
            "{before} → {after}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let context = repo.run_json("context", &["--git"]);
        let changes = context["changes"].as_array().unwrap();
        let source = if other_source { "values.rs" } else { "api.rs" };
        let change = changes
            .iter()
            .find(|change| change["path"] == source)
            .unwrap();
        assert!(
            change["affected_symbols"]
                .as_array()
                .unwrap()
                .iter()
                .any(|symbol| symbol["name"] == "comments" && symbol["kind"] != "function"),
            "{context}"
        );
        assert!(
            change["impacted_callers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|caller| caller["path"] == "consumer.rs" && caller["line"] == 4),
            "{context}"
        );
        if other_source {
            let functions = changes
                .iter()
                .find(|change| change["path"] == "api.rs")
                .unwrap();
            assert!(
                functions["impacted_callers"]
                    .as_array()
                    .is_none_or(Vec::is_empty),
                "{context}"
            );
        }
        let mut expected = None;
        for workers in ["1", "3", "1"] {
            let output = cargo_bin()
                .args(["context", "--dir", repo.root().to_str().unwrap(), "--git"])
                .env("ASTRO_SIGHT_IMPACT_WORKERS", workers)
                .output()
                .unwrap();
            assert!(output.status.success());
            if let Some(expected) = &expected {
                assert_eq!(&output.stdout, expected, "workers={workers}");
            } else {
                let actual: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(actual, context);
                expected = Some(output.stdout);
            }
        }
    }
}

#[test]
fn impact_rust_scope_preserves_public_refs_and_dead_code_counts() {
    let repo = rust_scope_repo(
        "use crate::api::comments;\nfn f() {\n let comments = vec![1];\n comments.len();\n let capture = || comments;\n}\n",
    );
    let refs = repo.run_json("refs", &["--name", "comments"]);
    assert_eq!(refs["refs"].as_array().unwrap().len(), 5, "{refs}");
    let dead = repo.run_json("dead-code", &[]);
    assert!(
        !dead["dead_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| symbol["name"] == "comments"),
        "{dead}"
    );
    let context = repo.run_json("context", &["--git"]);
    assert_eq!(context["changes"].as_array().unwrap().len(), 1);
    assert!(
        context["changes"][0]["impacted_callers"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "{context}"
    );
}

#[test]
fn impact_rust_scope_excludes_local_patterns_parameters_and_captures() {
    for import in ["", "use crate::api::comments;\n", "use crate::api::*;\n"] {
        for source in [
            "fn f() { let comments = vec![1usize]; comments.len(); }",
            "fn f(comments: Vec<u8>) { comments.len(); }",
            "fn f((comments, _): (u8, u8)) { comments; }",
            "fn f() { let (comments, _) = pair; comments; }",
            "fn f() { let Data { comments, .. } = value; comments; }",
            "fn f() { let Data { x: comments } = value; comments; }",
            "fn f() { let Some(comments) = value else { return; }; comments; }",
            "fn f() { let comments = 1; { comments; } let capture = || comments; }",
            "fn f() { let comments = 1; let capture = async move { comments }; }",
            "fn f() { let comments = 1; for value in values { consume(comments); } }",
            "fn f(comments: Vec<u8>) { for value in comments { consume(value); } }",
            "fn f(comments: Vec<u8>) { for value in comments.chunks(2) { consume(value); } }",
            "fn f(comments: Vec<u8>) { for value in values { for next in comments { consume(next); } } }",
            // クロージャの引数と for のパターンの束縛の、データとして使う位置 (Issue #700)。
            "fn f(items: &[Item]) -> usize { items.iter().filter(|comments| comments.kind == 1).count() }",
            "fn f(items: &[Item]) -> u8 { let mut n = 0; for comments in items { n += comments.kind; } n }",
            "fn f(slots: &mut [u8], names: &[u8]) { for (name, comments) in names.iter().zip(slots.iter_mut()) { *comments = *name; } }",
            "mod tests { use super::*; fn f() { let comments = 1; comments; } }",
        ] {
            let repo = rust_scope_repo(&format!("{import}{source}\n"));
            let output = cargo_bin()
                .args(["impact", "--dir", repo.root().to_str().unwrap(), "--git"])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{import}{source}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let context = repo.run_json("context", &["--git"]);
            let change = &context["changes"][0];
            assert_eq!(context["changes"].as_array().unwrap().len(), 1);
            for bucket in [
                "impacted_callers",
                "low_confidence_callers",
                "informational_callers",
            ] {
                assert!(
                    !change[bucket]
                        .as_array()
                        .is_some_and(|callers| callers.iter().any(|caller| caller["path"]
                            == "consumer.rs"
                            && !(bucket == "informational_callers"
                                && !import.is_empty()
                                && caller["line"] == 0))),
                    "{source}: {context}"
                );
            }
        }
    }
}

#[test]
fn impact_rust_scope_keeps_actual_calls_and_unproven_positions() {
    for (source, expected_line) in [
        (
            "fn f() {\n comments();\n let comments = vec![1];\n comments.len();\n}",
            2,
        ),
        (
            "fn f() {\n let comments = comments();\n comments.len();\n}",
            2,
        ),
        ("fn f() {\n let comments = || comments();\n}", 2),
        (
            "fn f() {\n let Some(comments) = value else { comments(); return; };\n}",
            2,
        ),
        ("fn f() {\n { let comments = 1; }\n comments();\n}", 3),
        (
            "fn f() {\n let comments = 1;\n fn inner() { comments(); }\n}",
            3,
        ),
        (
            "fn f() {\n let comments = 1;\n let x = const { comments() };\n}",
            3,
        ),
        (
            "fn f() {\n let comments = 1;\n { use crate::api::comments; comments(); }\n}",
            3,
        ),
        (
            "fn f() {\n let comments = 1;\n { use crate::api::*; comments(); }\n}",
            3,
        ),
        (
            "fn f() {\n #[cfg(feature=\"x\")] let comments = 1;\n comments();\n}",
            3,
        ),
        (
            "fn f(#[cfg(feature=\"x\")] comments: Vec<u8>) {\n comments();\n}",
            2,
        ),
        (
            "fn f() {\n let comments = 1;\n create_binding!();\n comments();\n}",
            4,
        ),
        (
            "fn f() {\n let comments = 1;\n crate::api::comments();\n}",
            3,
        ),
        (
            "fn f() {\n let comments = 1;\n if let Some(x) = value { comments(); }\n}",
            3,
        ),
        (
            "fn f() {\n let comments = 1;\n while let Some(x) = value { comments(); }\n}",
            3,
        ),
        (
            "fn f() {\n let comments = 1;\n match value { _ => comments() };\n}",
            3,
        ),
        // for のパターンの束縛は反復の対象に届かない (Issue #686)。
        ("fn f() {\n for comments in comments() {}\n}", 2),
        (
            "fn f() {\n let comments = 1;\n comments();\n let broken = ;\n}",
            3,
        ),
    ] {
        let repo = rust_scope_repo(&format!("use crate::api::comments;\n{source}\n"));
        let output = cargo_bin()
            .args(["impact", "--dir", repo.root().to_str().unwrap(), "--git"])
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(1),
            "{source}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let context = repo.run_json("context", &["--git"]);
        assert!(
            context["changes"][0]["impacted_callers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|caller| caller["path"] == "consumer.rs" && caller["line"] == expected_line),
            "{source}: {context}"
        );
    }
}

#[test]
fn impact_rust_scope_original_local_declaration_is_not_a_caller() {
    let repo = TestRepo::new();
    repo.write("api.rs", "pub fn comments() -> usize { 1 }\n");
    repo.write(
        "consumer.rs",
        "pub fn group() -> usize {\n    let comments = vec![1usize];\n    comments.len()\n}\n",
    );
    repo.init_git();
    repo.commit_all("initial");
    repo.write("api.rs", "pub fn comments() -> u32 { 1 }\n");
    let output = cargo_bin()
        .args(["impact", "--dir", repo.root().to_str().unwrap(), "--git"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let context = repo.run_json("context", &["--git"]);
    assert_eq!(context["changes"].as_array().unwrap().len(), 1);
    assert!(
        context["changes"][0]["impacted_callers"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "{context}"
    );
    let review = repo.run_json("review", &["--git"]);
    assert!(
        review["impact"]["changes"][0]["impacted_callers"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "{review}"
    );
    assert!(
        !review["api_changes"]["modified"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{review}"
    );
}

#[test]
fn impact_rust_scope_outer_string_in_for_with_child_test_glob_preserves_real_calls() {
    for actual in [false, true] {
        let repo = TestRepo::new();
        repo.create_dir_all("src");
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        repo.write("src/lib.rs", "mod jobs;\nmod render;\n");
        repo.write("src/jobs.rs", "pub fn run(n: u32) -> u32 { n + 1 }\n");
        repo.write(
            "src/render.rs",
            format!(
                r#"pub fn collect(values: &[char]) -> String {{
    let mut run = String::new();
    for (index, value) in values.iter().enumerate() {{
        if index > 0 && !run.is_empty() {{
            let previous = std::mem::take(&mut run);
        }}
        run.push(*value);
    }}
    run
}}
#[cfg(test)]
mod tests {{ use super::*; }}
{}"#,
                if actual {
                    "pub fn actual() -> u32 { crate::jobs::run(1) }\n"
                } else {
                    ""
                }
            ),
        );
        repo.init_git();
        repo.commit_all("initial");
        repo.write("src/jobs.rs", "pub fn run(n: u64) -> u64 { n + 1 }\n");
        let context = repo.run_json("context", &["--git"]);
        let change = &context["changes"][0];
        for bucket in [
            "impacted_callers",
            "low_confidence_callers",
            "informational_callers",
        ] {
            assert!(
                change[bucket].as_array().is_none_or(|callers| {
                    callers.iter().all(|caller| {
                        caller["path"] != "src/render.rs" || caller["line"].as_u64().unwrap() > 9
                    })
                }),
                "actual={actual}, {bucket}: {context}"
            );
        }
        let callers = change["impacted_callers"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        assert_eq!(callers.len(), usize::from(actual), "{context}");
        let refs = repo.run_json("refs", &["--name", "run"]);
        assert_eq!(
            refs["refs"].as_array().unwrap().len(),
            6 + usize::from(actual)
        );
        let output = cargo_bin()
            .args(["impact", "--dir", repo.root().to_str().unwrap(), "--git"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(i32::from(actual)), "{context}");
    }
}

#[test]
fn impact_rust_scope_macro_arguments_exclude_only_proven_local_values() {
    for source in [
        "pub fn f() { let comments = 1; println!(\"{}\", comments); }",
        "pub fn f(comments: u8) { eprintln!(\"{}\", comments); }",
        "pub fn f() { let r#comments = 1; print!(\"{}\", r#comments); }",
        "pub fn f() { let comments = 1; let text = format!(\"{}\", comments); }",
        "pub fn f() { let comments = 1; dbg!(comments); }",
        "pub fn f() { let comments = 1; println!(\"{}\", /* before */ comments /* after */,); }",
    ] {
        let repo = rust_scope_repo(source);
        let context = repo.run_json("context", &["--git"]);
        assert!(
            context["changes"][0]["impacted_callers"]
                .as_array()
                .is_none_or(Vec::is_empty),
            "{source}: {context}"
        );
        let output = cargo_bin()
            .args(["impact", "--dir", repo.root().to_str().unwrap(), "--git"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{source}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let refs = repo.run_json("refs", &["--name", "comments"]);
        assert_eq!(
            refs["refs"].as_array().unwrap().len(),
            3,
            "{source}: {refs}"
        );
        let dead = repo.run_json("dead-code", &[]);
        assert!(
            !dead["dead_symbols"]
                .as_array()
                .unwrap()
                .iter()
                .any(|symbol| symbol["name"] == "comments"),
            "{dead}"
        );

        repo.write(
            "consumer.rs",
            format!(
                "{source}\npub fn actual() {{ println!(\"{{}}\", crate::api::comments()); }}\n"
            ),
        );
        let context = repo.run_json("context", &["--git"]);
        assert!(
            context["changes"][0]["impacted_callers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|caller| caller["path"] == "consumer.rs" && caller["line"] == 1),
            "{context}"
        );
    }
}

#[test]
fn impact_rust_scope_macro_arguments_keep_unproven_syntax_and_macro_origins() {
    for (source, extra) in [
        ("pub fn f() { println!(\"{}\", comments()); }", ""),
        (
            "pub fn f() { println!(\"{}\", comments); let comments = 1; }",
            "",
        ),
        (
            "pub fn f() { let comments = 1; println!(\"{}\", comments); let broken = ; }",
            "",
        ),
        ("pub fn f() { let comments = 1; custom!(comments); }", ""),
        (
            "pub fn f() { let comments = 1; outer!(println!(\"{}\", comments)); }",
            "",
        ),
        (
            "pub fn f() { let comments = 1; println!(\"{}\", comments); }",
            "gen!();",
        ),
        (
            "pub fn f() { let comments = 1; println!(\"{}\", comments); }",
            "macro_rules! shadow { () => { macro_rules! println { ($f:expr, $i:ident) => { crate::api::$i() } } } } shadow!();",
        ),
        (
            "pub fn f() { let comments = 1; println!(\"{}\", object.comments); }",
            "",
        ),
        (
            "pub fn f() { let comments = 1; println!(\"{}\", crate::api::comments()); }",
            "",
        ),
        (
            "pub fn f() { let comments = 1; println!(\"{}\", (comments)); }",
            "",
        ),
        (
            "pub fn f() { let comments = 1; println!(\"{}\", comments()); }",
            "",
        ),
        (
            "pub fn f() { let comments = crate::api::comments; println!(\"{:?}\", comments); }",
            "",
        ),
        (
            "pub fn f() { let comments = 1; unknown!(); println!(\"{}\", comments); }",
            "",
        ),
        (
            "macro_rules! println { ($x:expr, $i:ident) => { crate::api::$i() }; } pub fn f() { let comments = 1; println!(\"{}\", comments); }",
            "",
        ),
        (
            "use external::other as println; pub fn f() { let comments = 1; println!(\"{}\", comments); }",
            "",
        ),
        (
            "use external::*; pub fn f() { let comments = 1; println!(\"{}\", comments); }",
            "",
        ),
        (
            "pub fn f() { let comments = 1; println!(\"{}\", comments); }",
            "#[macro_export] macro_rules! println { ($x:expr, $i:ident) => { crate::api::$i() }; }",
        ),
        (
            "pub fn f() { let comments = 1; println!(\"{}\", comments); }",
            "use external::other as println;",
        ),
        (
            "pub fn f() { let comments = 1; println!(\"{}\", comments); }",
            "macro_rules! r#println { ($x:expr, $i:ident) => { crate::api::$i() }; }",
        ),
        (
            "pub fn f() { let comments = 1; println!(\"{}\", comments); }",
            "use external::Custom as Debug; #[derive(Debug)] struct Value;",
        ),
    ] {
        let repo = rust_scope_repo(source);
        if !extra.is_empty() {
            repo.write("macros.rs", extra);
        }
        let context = repo.run_json("context", &["--git"]);
        assert!(
            context["changes"][0]["impacted_callers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|caller| caller["path"] == "consumer.rs"),
            "{source} / {extra}: {context}"
        );
    }
}

#[test]
fn rust_private_function_callers_respect_the_defining_module_and_local_items() {
    let repo = TestRepo::new();
    repo.create_dir_all("src/family");
    repo.write(
        "Cargo.toml",
        "[package]\nname='sample'\nversion='0.1.0'\nedition='2021'\n",
    );
    repo.write("src/lib.rs", "mod family; mod outside;\n");
    repo.write("src/family.rs", "mod source; mod caller; mod alternate; mod formatting; mod catalog; pub(crate) use catalog::*;\n");
    repo.write(
        "src/family/source.rs",
        "pub(super) fn gather(value:u8)->u8 { value }\n",
    );
    repo.write(
        "src/family/alternate.rs",
        "pub(super) fn gather(value:u8)->u8 { value }\n",
    );
    repo.write(
        "src/family/catalog.rs",
        "use std::iter::*;\n#[derive(Clone, Debug)] struct Data;\npub(crate) const N: u8 = 1;\n",
    );
    repo.write(
        "src/family/formatting.rs",
        r#"use super::*;
struct Data;
impl Data { fn gather(self) -> u8 { N } }
fn format_data(data: Data) -> String {
    format!("{}",data.gather())
}
"#,
    );
    repo.write("src/outside.rs", "macro_rules! inspect { ($e:expr) => { $e }; }\npub fn read() { let _ = inspect!([1].into_iter().collect::<Vec<_>>().gather()); }\ntrait Local { fn gather(self); } impl Local for Vec<i32> {fn gather(self){}}\n#[macro_export] macro_rules! call_real { () => { crate::family::source::gather(1) }; }\n");
    repo.write(
        "src/family/caller.rs",
        r#"use super::source as Actual;
use super::alternate;
#[derive(Debug)]
struct Local;
impl Local { fn gather(_:u8)->u8{0} fn nested()->u8{Self::gather(1)} }
fn check() {
    let _ = Local::gather(1);
    let _ = alternate::gather(1);
    fn gather(_: u8)->u8 {0}
    let _ = gather(1);
    let _ = Actual::gather(1);
    let _ = crate::call_real!();
}
"#,
    );
    repo.init_git();
    repo.commit_all("initial");
    repo.write("src/family/source.rs", "pub(super) fn make()->u8 {0}\npub(super) fn gather(value:u8, offset:u8)->u8 { value+offset }\n");
    for staged in [false, true] {
        let mut args = vec!["--git"];
        if staged {
            repo.stage_all();
            args.push("--staged");
        }
        let context = repo.run_json("context", &args);
        let calls = context["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["path"] == "src/family/source.rs")
            .unwrap()["impacted_callers"]
            .as_array()
            .unwrap();
        let lines: Vec<_> = calls
            .iter()
            .filter(|c| {
                c["symbols"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|n| n == "gather")
            })
            .map(|c| (c["path"].as_str().unwrap(), c["line"].as_u64().unwrap() + 1))
            .collect();
        assert_eq!(
            lines,
            [("src/family/caller.rs", 11), ("src/outside.rs", 4)],
            "{context}"
        );
    }
}

#[test]
fn rust_private_function_checks_the_origin_of_json_macro_tokens() {
    let manifest = "[package]\nname='sample'\nversion='0.1.0'\nedition='2021'\n[dependencies]\nserde_json='1'\n";
    for (cargo, expected) in [
        (manifest.to_owned(), false),
        (
            format!(
                "{manifest}\n[patch.crates-io]\nwrapper={{package='serde_json',path='vendor/json'}}\n"
            ),
            true,
        ),
    ] {
        let repo = TestRepo::new();
        repo.create_dir_all("src/family");
        repo.create_dir_all("vendor/json/src");
        repo.write(
            "vendor/json/Cargo.toml",
            "[package]\nname='serde_json'\nversion='1.0.154'\nedition='2021'\n",
        );
        repo.write(
            "vendor/json/src/lib.rs",
            "#[macro_export] macro_rules! json {($($t:tt)*)=>{0};}\n",
        );
        repo.write("Cargo.toml", cargo);
        let registry = "registry+https://github.com/rust-lang/crates.io-index";
        let checksum = "a".repeat(64);
        repo.write("Cargo.lock",format!("version=4\n[[package]]\nname='sample'\nversion='0.1.0'\ndependencies=['serde_json']\n[[package]]\nname='serde_json'\nversion='1.0.154'\nsource='{registry}'\nchecksum='{checksum}'\n"));
        repo.write("src/lib.rs", "mod family; mod reader;\n");
        repo.write("src/family.rs", "mod source;\n");
        repo.write(
            "src/family/source.rs",
            "pub(super) fn collect(value:u8)->u8 {value}\n",
        );
        repo.write(
            "src/reader.rs",
            r#"pub fn read(items: Vec<u8>) -> Option<serde_json::Value> {
    Some(serde_json::json!({"items": items.into_iter().collect::<Vec<_>>()}))
}
"#,
        );
        repo.init_git();
        repo.commit_all("initial");
        repo.write(
            "src/family/source.rs",
            "pub(super) fn collect(value:u8,n:u8)->u8 {value+n}\n",
        );
        for staged in [false, true] {
            let mut args = vec!["--git"];
            if staged {
                repo.stage_all();
                args.push("--staged");
            }
            let context = repo.run_json("context", &args);
            let change = context["changes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|change| change["path"] == "src/family/source.rs")
                .unwrap();
            let hit = change["impacted_callers"]
                .as_array()
                .is_some_and(|callers| {
                    callers
                        .iter()
                        .any(|caller| caller["path"] == "src/reader.rs" && caller["line"] == 1)
                });
            assert_eq!(hit, expected, "{context}");
        }
    }
}

/// 非公開の関数を置いた module の部分木の外では、同じ名前の引数を影響にしない。Cargo.toml に
/// path の依存 (別の package) があっても、ソースの置き場から部分木の外と証明する。依存の package の
/// ターゲットの `path` と build script も、そのディレクトリの中なら証明を止めない。for の反復の
/// 対象は、for のパターンの外で引数に解決する。依存の package がソースの木の中にあるか、root の
/// ターゲットの `path` があるか、依存のターゲットがそのディレクトリの外を指せば今までどおり証明せず、
/// 部分木の中の実際の呼び出しは出す (Issue #686)。
#[test]
fn impact_rust_private_function_ignores_parameters_outside_its_subtree_with_path_dependencies() {
    const PARSER: &str = "mod helpers;\n\nfn affected(x: u8) -> bool {\n    x > 0\n}\n\npub fn run() -> bool {\n    affected(1)\n}\n";
    const TESTS: &str = "\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn sums() {\n        assert_eq!(total(&[1, 2]), 3);\n    }\n}\n";
    const FOR_BODY: &str = "    let mut n = 0;\n    for value in affected {\n        n += *value as usize;\n    }\n    n\n";
    const GUARD_BODY: &str = "    match affected.len() {\n        n if n > affected.len() => 0,\n        _ => 1,\n    }\n";
    const HELPER: &str = "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
    const LIBRARY: &str = "pub fn help() {}\n";
    let impact = |manifest: &str, files: &[(&str, &str)], body: &str| {
        let repo = TestRepo::new();
        repo.create_dir_all("src/parser");
        let engine = format!("pub fn total(affected: &[u8]) -> usize {{\n{body}}}\n{TESTS}");
        let manifest = format!(
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{manifest}"
        );
        for (path, content) in [
            ("Cargo.toml", manifest.as_str()),
            ("src/lib.rs", "pub mod engine;\nmod parser;\n"),
            ("src/parser.rs", PARSER),
            ("src/parser/helpers.rs", ""),
            ("src/engine.rs", engine.as_str()),
        ]
        .into_iter()
        .chain(files.iter().copied())
        {
            repo.create_dir_all(std::path::Path::new(path).parent().unwrap());
            repo.write(path, content);
        }
        repo.init_git();
        repo.commit_all("initial");
        repo.write(
            "src/parser.rs",
            PARSER
                .replace(
                    "fn affected(x: u8) -> bool {\n    x > 0",
                    "fn affected(x: u8, strict: bool) -> bool {\n    x > 0 || strict",
                )
                .replace("affected(1)", "affected(1, false)"),
        );
        let output = cargo_bin()
            .args(["impact", "--dir", repo.root().to_str().unwrap(), "--git"])
            .output()
            .unwrap();
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let dependency = "\n[dependencies]\nhelper = { path = \"helper\" }\n";
    let helper = [
        ("helper/Cargo.toml", HELPER),
        ("helper/src/lib.rs", LIBRARY),
    ];
    // vendor した tree-sitter の文法の crate の形 (build script と lib がそのディレクトリの中)。
    let grammar_manifest = format!(
        "{HELPER}build = \"bindings/rust/build.rs\"\n\n[lib]\npath = \"bindings/rust/lib.rs\"\n"
    );
    let grammar = [
        ("helper/Cargo.toml", grammar_manifest.as_str()),
        ("helper/bindings/rust/lib.rs", LIBRARY),
        ("helper/bindings/rust/build.rs", "fn main() {}\n"),
    ];
    // Issue の再現 (for の反復の対象) と、字句では証明しない match の guard の位置。
    for body in [FOR_BODY, GUARD_BODY] {
        for (manifest, files) in [
            ("", &[][..]),
            (dependency, &helper[..]),
            (dependency, &grammar[..]),
        ] {
            let (code, stderr) = impact(manifest, files, body);
            assert_eq!(code, Some(0), "{manifest}{files:?}{body}: {stderr}");
        }
    }
    // 対照: 依存の package が src の中にあるか、root のターゲットの `path` があるか、依存の lib が
    // そのディレクトリの外 (root の src) を指せば、guard の位置は残す。
    let in_sources = [
        ("src/helper/Cargo.toml", HELPER),
        ("src/helper/src/lib.rs", LIBRARY),
    ];
    let test_target = [("tests/flow.rs", "#[test]\nfn flow() {}\n")];
    let escaping_manifest = format!("{HELPER}\n[lib]\npath = \"../src/lib.rs\"\n");
    let escaping = [("helper/Cargo.toml", escaping_manifest.as_str())];
    for (manifest, files) in [
        (
            "\n[dependencies]\nhelper = { path = \"src/helper\" }\n",
            &in_sources[..],
        ),
        (
            "\n[[test]]\nname = \"flow\"\npath = \"tests/flow.rs\"\n",
            &test_target[..],
        ),
        (dependency, &escaping[..]),
    ] {
        let (code, stderr) = impact(manifest, files, GUARD_BODY);
        assert_eq!(code, Some(1), "{manifest}: {stderr}");
        assert!(stderr.contains("src/engine.rs:3"), "{manifest}: {stderr}");
    }
    // 対照: 部分木の中 (子の module) の実際の呼び出しは、path の依存があっても出す。
    let child = [
        ("helper/Cargo.toml", HELPER),
        ("helper/src/lib.rs", LIBRARY),
        (
            "src/parser/helpers.rs",
            "use super::*;\n\npub fn check() -> bool {\n    affected(2)\n}\n",
        ),
    ];
    let (code, stderr) = impact(dependency, &child, FOR_BODY);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("src/parser/helpers.rs:4"), "{stderr}");
    assert!(!stderr.contains("src/engine.rs"), "{stderr}");
}

/// 非公開の関数の名前が見える子の module (`use super::*;`) でも、同じ名前の局所の束縛を指す次の位置は影響に
/// しない (Issue #700)。クロージャの引数のフィールドの参照、for のパターンの束縛の位置と、本体でのフィールドの
/// 参照・フィールドと参照外しへの代入、文の位置の標準のマクロの後のクロージャの中の捕捉。対照の実際の呼び出しと、
/// for の束縛・クロージャの引数の呼び出しと、入れ物から取り出した関数の呼び出し (関数を渡され得る)、本体を
/// 書き換え得る属性の付いた関数の中の束縛は今までどおり出す。マクロの後の捕捉は標準のマクロの写しで確かめ
/// 直すので、写しを作れない (ファイルの直下の項目に本体を書き換え得る属性がある) ときも出す。
#[test]
fn impact_rust_private_function_ignores_local_bindings_in_child_modules() {
    const LIB: &str = "mod child;\n\npub struct Item {\n    pub kind: u8,\n    pub name: u8,\n}\n\nfn affected(x: u8) -> bool {\n    x > 0\n}\n\npub fn run() -> bool {\n    affected(1)\n}\n\nfn len(v: &[u8]) -> usize {\n    v.len()\n}\n";
    const CHILD: &str = "use super::*;\n\npub fn count(items: &[Item]) -> usize {\n    items.iter().filter(|affected| affected.kind == 1).count()\n}\n\npub fn total(items: &[Item]) -> u8 {\n    let mut n = 0;\n    for affected in items {\n        n += affected.kind;\n    }\n    n\n}\n\npub fn fill(slots: &mut [u8], names: &[u8]) {\n    for (name, affected) in names.iter().zip(slots.iter_mut()) {\n        *affected = *name;\n    }\n}\n\npub fn sizes(raw: Vec<u8>, old: Option<u8>) -> usize {\n    let affected = raw;\n    debug_assert_eq!(affected.len(), 2);\n    old.map(|old| old as usize + len(&affected)).unwrap_or_default()\n}\n";
    for (extra, expected) in [
        ("", &[][..]),
        // 子の module からの実際の呼び出し。
        (
            "\npub fn check() -> bool {\n    affected(2)\n}\n",
            &[28][..],
        ),
        // for の束縛とクロージャの引数の呼び出し。束縛の位置そのものは出さない。
        (
            "\npub fn each(checks: &[fn(u8) -> bool]) {\n    for affected in checks {\n        affected(3);\n    }\n}\n",
            &[29][..],
        ),
        (
            "\npub fn apply(checks: &[fn(u8) -> bool]) -> usize {\n    checks.iter().filter(|affected| affected(4)).count()\n}\n",
            &[28][..],
        ),
        // 束縛のフィールドへの代入はデータとして使う。入れ物から取り出した関数の呼び出しは出す。
        (
            "\npub fn mark(items: &mut [Item]) {\n    for affected in items.iter_mut() {\n        affected.name = 0;\n    }\n}\n",
            &[][..],
        ),
        (
            "\npub fn first(checks: &[[fn(u8) -> bool; 1]]) -> usize {\n    checks.iter().filter(|affected| affected[0](5)).count()\n}\n",
            &[28][..],
        ),
        // 本体を書き換え得る属性の付いた関数の中は、束縛を確かめられないので出す。ファイルの直下の項目の
        // 属性はファイルの標準のマクロの同定も崩す (展開が `use` を足し得る) ので、標準のマクロの写しを
        // 作れず、ほかの関数のマクロの後の捕捉 (`sizes` の 23・24 行) も確かめ直せずに出す。
        (
            "\n#[tracing::instrument]\npub fn traced(raw: Vec<u8>, old: Option<u8>) -> usize {\n    let affected = raw;\n    debug_assert_eq!(affected.len(), 2);\n    old.map(|old| old as usize + len(&affected)).unwrap_or_default()\n}\n",
            &[23, 24, 29, 30, 31][..],
        ),
        // impl の中の項目の属性は、その項目の中だけを確かめられなくする。写しはほかの関数のマクロの後の
        // 捕捉を確かめ直すので、出すのは属性の付いたメソッドの中だけ。
        (
            "\npub struct Tracer;\n\nimpl Tracer {\n    #[tracing::instrument]\n    pub fn traced(raw: Vec<u8>, old: Option<u8>) -> usize {\n        let affected = raw;\n        debug_assert_eq!(affected.len(), 2);\n        old.map(|old| old as usize + len(&affected)).unwrap_or_default()\n    }\n}\n",
            &[32, 33, 34][..],
        ),
    ] {
        let repo = TestRepo::new();
        repo.create_dir_all("src");
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        repo.write("src/lib.rs", LIB);
        repo.write("src/child.rs", format!("{CHILD}{extra}"));
        repo.init_git();
        repo.commit_all("initial");
        repo.write(
            "src/lib.rs",
            LIB.replace(
                "fn affected(x: u8) -> bool {\n    x > 0",
                "fn affected(x: u8, strict: bool) -> bool {\n    x > 0 || strict",
            )
            .replace("affected(1)", "affected(1, false)"),
        );
        let output = cargo_bin()
            .args(["impact", "--dir", repo.root().to_str().unwrap(), "--git"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        let lines: Vec<usize> = stderr
            .lines()
            .filter_map(|line| line.split("src/child.rs:").nth(1))
            .filter_map(|rest| rest.split_whitespace().next()?.parse().ok())
            .collect();
        assert_eq!(lines, expected, "{extra}: {stderr}");
        assert_eq!(
            output.status.code(),
            Some(i32::from(!expected.is_empty())),
            "{extra}: {stderr}"
        );
    }
}

/// 初期化子で同じ名前のフィールドを読む let の束縛 (`let limit = self.limit[i];`) は値の束縛で、変えた
/// 関数 `limit` を指さない。別の package (Cargo の到達性を証明できない workspace) でも同じ package の別の
/// module でも、束縛の位置と使用を影響に出さない (Issue #707)。
#[test]
fn impact_rust_let_bindings_reading_same_named_fields_are_local_values() {
    const SCAN: &str = "pub(crate) fn limit(a: u32) -> u32 {\n    a\n}\n";
    const WINDOW: &str = "pub struct Window {
    limit: Vec<usize>,
    data: Vec<u8>,
}

impl Window {
    pub fn head(&self, i: usize) -> &[u8] {
        let limit = self.limit[i];
        &self.data[..limit]
    }
}
";
    const MACRO: &str = "
macro_rules! square {
    ($x:expr) => {
        $x * $x
    };
}

pub fn area(x: usize) -> usize {
    square!(x)
}
";
    const TESTS: &str = "
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_is_cut() {
        let w = Window { limit: vec![1], data: vec![7, 8] };
        assert_eq!(w.head(0), &[7]);
    }
}
";
    const CALLER: &str = "
pub fn cut(x: u32) -> u32 {
    crate::scan::limit(x)
}
";
    // 代入の右辺のフィールドの名前も外側の名前を指さない。
    const TAIL: &str = "
impl Window {
    pub fn tail(&self, n: usize) -> &[u8] {
        let mut limit = 0;
        for i in 0..n {
            limit = self.limit[i];
        }
        &self.data[..limit]
    }
}
";
    // 同じ名前のフィールドに入れた関数を、フィールドから読んだ束縛を通して呼ぶ。呼び出し (33 行) は
    // 変えた関数に着くので出す。
    const HOLDER: &str = "
use crate::scan::limit;

pub struct Holder<F> {
    limit: F,
}

pub fn run() -> u32 {
    let h = Holder { limit };
    let limit = h.limit;
    limit(7)
}
";
    // フィールドから読んだ値を代入した束縛の呼び出し (36 行) も出す。
    const ASSIGNED: &str = "
use crate::scan::limit;

pub struct Holder<F> {
    limit: F,
}

pub fn run() -> u32 {
    let h = Holder { limit };
    let mut call: fn(u32) -> u32 = |x| x;
    call(1);
    let mut limit = call;
    limit = h.limit;
    limit(7)
}
";
    let changed = |body: &str| {
        SCAN.replace("a: u32)", "a: u32, b: u32)")
            .replace("    a\n", body)
    };
    // (説明, 2 つの package か, 束縛の書き方, 足すもの, 変えた本体, 出る行)
    type FieldCase = (
        &'static str,
        bool,
        &'static str,
        &'static str,
        &'static str,
        &'static [usize],
    );
    let cases: [FieldCase; 10] = [
        ("issue", true, "", "", "    a / b\n", &[]),
        (
            "assert",
            true,
            "",
            "",
            "    assert!(b > 0);\n    a / b\n",
            &[],
        ),
        ("annotated", true, ": usize", "", "    a / b\n", &[]),
        ("one package", false, "", "", "    a / b\n", &[]),
        (
            "one package, assert",
            false,
            "",
            "",
            "    assert!(b > 0);\n    a / b\n",
            &[],
        ),
        (
            "one package, caller",
            false,
            "",
            CALLER,
            "    a / b\n",
            &[25],
        ),
        ("assignment", true, "", TAIL, "    a / b\n", &[]),
        (
            "one package, assignment",
            false,
            "",
            TAIL,
            "    a / b\n",
            &[],
        ),
        (
            "one package, field call",
            false,
            "",
            HOLDER,
            "    a / b\n",
            &[31, 33],
        ),
        (
            "one package, assigned call",
            false,
            "",
            ASSIGNED,
            "    a / b\n",
            &[31, 36],
        ),
    ];
    for (label, workspace, annotation, extra, body, expected) in cases {
        let window = WINDOW.replace("let limit =", &format!("let limit{annotation} ="));
        let repo = TestRepo::new();
        let (scan_path, window_path) = if workspace {
            repo.create_dir_all("alpha/src");
            repo.create_dir_all("beta/src");
            repo.write(
                "Cargo.toml",
                "[workspace]\nresolver = \"3\"\nmembers = [\"alpha\", \"beta\"]\n",
            );
            for name in ["alpha", "beta"] {
                repo.write(
                    format!("{name}/Cargo.toml"),
                    format!(
                        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"
                    ),
                );
            }
            repo.write("beta/src/lib.rs", format!("{window}{MACRO}{TESTS}{extra}"));
            ("alpha/src/lib.rs", "beta/src/lib.rs")
        } else {
            repo.create_dir_all("src");
            repo.write(
                "Cargo.toml",
                "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            );
            repo.write("src/lib.rs", "mod scan;\npub mod window;\n");
            repo.write("src/window.rs", format!("{window}{TESTS}{extra}"));
            ("src/scan.rs", "src/window.rs")
        };
        repo.write(scan_path, SCAN);
        repo.init_git();
        repo.commit_all("initial");
        repo.write(scan_path, changed(body));
        let output = cargo_bin()
            .args(["impact", "--dir", repo.root().to_str().unwrap(), "--git"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        let lines: Vec<usize> = stderr
            .lines()
            .filter_map(|line| line.split(&format!("{window_path}:")).nth(1))
            .filter_map(|rest| rest.split_whitespace().next()?.parse().ok())
            .collect();
        assert_eq!(lines, expected, "{label}: {stderr}");
        assert_eq!(
            output.status.code(),
            Some(i32::from(!expected.is_empty())),
            "{label}: {stderr}"
        );
    }
}
