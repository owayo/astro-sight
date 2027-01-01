//! private helper と別の所有元の同名参照 (Issue #133)。

use super::support::*;

#[cfg(unix)]
#[test]
fn rust_private_async_function_with_linked_cargo_target() {
    let repo = TestRepo::new();
    let output = tempfile::tempdir().unwrap();
    repo.create_dir_all("src/tools/draw");
    repo.create_dir_all("src/frames");
    repo.write(
        "Cargo.toml",
        "[package]\nname = 'colors'\nversion = '0.1.0'\nedition = '2024'\n",
    );
    repo.write(".gitignore", "/target\n");
    repo.write("src/main.rs", "mod frames;\nmod tools;\nfn main() {}\n");
    repo.write("src/tools.rs", "mod draw;\n");
    repo.write(
        "src/tools/draw.rs",
        "mod ink;\npub fn draw() { ink::Pen::blend(1, 2, 3); }\n",
    );
    repo.write(
        "src/tools/draw/ink.rs",
        "pub(super) struct Pen;\nimpl Pen { pub fn blend(_: u8, _: u8, _: u8) {} }\n",
    );
    let original = "async fn blend(_: u8, _: u8, _: u8, _: u8, _: u8) {}\n\
                    pub async fn render() { blend(1, 2, 3, 4, 5u8).await; }\n";
    let changed = "mod scale;\nasync fn blend(_: u8, _: u8, _: u8, _: u8, _: u16) {}\n\
                   pub async fn render() { blend(1, 2, 3, 4, scale::red()).await; }\n";
    repo.write("src/frames.rs", original);
    repo.init_git();
    repo.commit_all("initial");
    repo.write("src/frames.rs", changed);
    repo.write("src/frames/scale.rs", "pub fn red() -> u16 { 5 }\n");
    repo.stage_all();
    let impact = || {
        cargo_bin()
            .env("__CARGO_TEST_ROOT", repo.root().canonicalize().unwrap())
            .args(["impact", "--git", "--dir"])
            .arg(repo.root())
            .output()
            .unwrap()
    };
    assert!(impact().status.success());
    std::os::unix::fs::symlink(output.path(), repo.path("target")).unwrap();
    let linked = impact();
    assert!(linked.status.success(), "{linked:?}");

    // 子からの古い呼び出しだけが差分外に残る。
    repo.write("src/frames.rs", format!("mod caller;\n{original}"));
    repo.write(
        "src/frames/caller.rs",
        "pub async fn draw() { super::blend(1, 2, 3, 4, 5u8).await; }\n",
    );
    repo.commit_all("add a caller");
    repo.write("src/frames.rs", format!("mod caller;\n{changed}"));
    let stale = impact();
    assert_eq!(stale.status.code(), Some(1), "{stale:?}");
    let stderr = String::from_utf8(stale.stderr).unwrap();
    assert!(
        stderr.contains("src/frames/caller.rs:1 [blend]"),
        "{stderr}"
    );
    assert!(!stderr.contains("src/tools/draw.rs"), "{stderr}");
}

#[test]
fn rust_private_child_added_preserves_sibling_associated_calls() {
    let repo = TestRepo::new();
    repo.create_dir_all("src/paints");
    repo.create_dir_all("src/tiles");
    repo.write(
        "Cargo.toml",
        "[package]\nname = 'colors'\nversion = '0.1.0'\nedition = '2021'\n",
    );
    repo.write("src/lib.rs", "mod paints;\nmod tiles;\n");
    let original = "fn blend() -> u8 { 1 }\npub fn draw() -> u8 { blend() }\n";
    let changed =
        "mod tone;\nfn blend(n: u8) -> u8 { n }\npub fn draw() -> u8 { blend(tone::red()) }\n";
    repo.write("src/tiles.rs", original);
    repo.write(
        "src/paints.rs",
        "mod ink;\npub fn draw() -> u8 { ink::Pen::blend() }\n",
    );
    repo.write(
        "src/paints/ink.rs",
        "pub struct Pen;\nimpl Pen { pub fn blend() -> u8 { 2 } }\n",
    );
    repo.init_git();
    repo.commit_all("initial");
    repo.write("src/tiles.rs", changed);
    repo.write("src/tiles/tone.rs", "pub fn red() -> u8 { 1 }\n");
    let impact = |args: &[&str]| {
        cargo_bin()
            .env("__CARGO_TEST_ROOT", repo.root().canonicalize().unwrap())
            .args(["impact", "--git", "--dir"])
            .arg(repo.root())
            .args(args)
            .output()
            .unwrap()
    };
    let output = impact(&[]);
    assert!(output.status.success(), "{output:?}");
    repo.stage_all();
    let staged = impact(&["--staged"]);
    assert!(staged.status.success(), "{staged:?}");
    // 呼び出しが差分外に残るよう、子のファイルだけ先に追跡しておく。
    repo.write("src/tiles.rs", original);
    repo.write(
        "src/tiles/tone.rs",
        "pub fn red() -> u8 { super::blend() }\n",
    );
    repo.commit_all("track the caller before declaring the module");
    repo.write("src/tiles.rs", changed);
    let stale = impact(&[]);
    assert_eq!(stale.status.code(), Some(1), "{stale:?}");
    let stderr = String::from_utf8(stale.stderr).unwrap();
    assert!(stderr.contains("src/tiles/tone.rs:1 [blend]"), "{stderr}");
    assert!(!stderr.contains("src/paints.rs"), "{stderr}");
}

#[test]
fn rust_private_function_in_nested_checkout_distinguishes_an_imported_module() {
    let outer = TestRepo::new();
    outer.init_git();
    let repo = TestRepo::new_in(outer.root());
    let manifest = "[package]\nname='sample'\nversion='0.1.0'\nedition='2024'\n";
    repo.write("Cargo.toml", manifest);
    repo.create_dir_all("src");
    repo.write(
        "src/lib.rs",
        "#[allow(dead_code)]\nmod alpha;\nmod beta;\nmod runner;\n",
    );
    let original = "fn serve(a: i32) { let _ = a; }\n";
    let changed = "fn serve(a: i32, b: i32) { let _ = a + b; }\n";
    repo.write("src/alpha.rs", original);
    repo.write("src/beta.rs", format!("pub(crate) {original}"));
    repo.write(
        "src/runner.rs",
        "use crate::beta;\npub(crate) fn run() { beta::serve(2); }\n",
    );
    repo.init_git();
    repo.commit_all("initial");
    let check = |caller: Option<&str>| {
        let output = cargo_bin()
            .current_dir(repo.root())
            .env("__CARGO_TEST_ROOT", outer.root().canonicalize().unwrap())
            .args(["impact", "--dir", ".", "--git"])
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            output.status.code(),
            Some(i32::from(caller.is_some())),
            "{stderr}"
        );
        if let Some(caller) = caller {
            assert!(stderr.contains(caller), "{stderr}");
        }
    };

    repo.write("src/alpha.rs", changed);
    check(None);

    // 親の Cargo プロジェクトからもソースが取り込まれる可能性を残す。
    outer.write("Cargo.toml", manifest);
    check(Some("src/runner.rs:2 [serve]"));
    outer.remove_file("Cargo.toml");

    repo.write("src/alpha.rs", original);
    repo.write("src/beta.rs", format!("pub(crate) {changed}"));
    check(Some("src/runner.rs:2 [serve]"));

    repo.write("src/beta.rs", format!("pub(crate) {original}"));
    repo.write("src/alpha.rs", format!("pub(crate) {original}"));
    repo.write(
        "src/runner.rs",
        "use crate::beta;\npub(crate) fn run() { use crate::alpha as beta; beta::serve(2); }\n",
    );
    repo.commit_all("shadow the imported module in the block");
    repo.write("src/alpha.rs", format!("pub(crate) {changed}"));
    check(Some("src/runner.rs:2 [serve]"));

    repo.write("src/alpha.rs", original);
    repo.write(
        "src/runner.rs",
        "include!(\"alpha.rs\");\npub(crate) fn run() { self::serve(2); }\n",
    );
    repo.commit_all("include alpha in runner");
    repo.write("src/alpha.rs", changed);
    check(Some("src/runner.rs:2 [serve]"));
}

#[test]
fn impact_rust_block_imports_preserve_the_owner_of_a_bare_call() {
    for (visibility, import, reported) in [
        ("", "std::cmp::min", false),
        ("", "std::cmp::{max, min as smaller}", false),
        ("pub(crate) ", "crate::alpha::tally", true),
        ("pub(crate) ", "crate::alpha::tally as r#tally", true),
        ("pub(crate) ", "crate::alpha::*", true),
    ] {
        let repo = TestRepo::new();
        repo.create_dir_all("src");
        repo.write(
            "Cargo.toml",
            "[package]\nname='sample'\nversion='0.1.0'\nedition='2024'\n",
        );
        repo.write("src/lib.rs", "pub mod alpha;\npub mod beta;\n");
        repo.write(
            "src/alpha.rs",
            format!("{visibility}fn tally(a: u32, b: u32) -> bool {{ a > b }}\n"),
        );
        repo.write("src/beta.rs", format!(
            "fn tally(a: u32, b: u32) -> bool {{ a < b }}\npub fn other() -> bool {{\n    use {import};\n    tally(2, 4)\n}}\n#[cfg(test)] mod tests {{ use super::*; #[test] fn works() {{ assert!(other()); }} }}\n"
        ));
        repo.init_git();
        repo.commit_all("initial");
        repo.write("src/alpha.rs", format!(
            "{visibility}fn tally(a: u32, b: u32, c: u32) -> bool {{ a > b + c }}\n#[cfg(test)] mod tests {{ #[test] fn positive() {{ assert!(super::tally(3, 1, 1)); }} }}\n"
        ));
        let output = cargo_bin()
            .current_dir(repo.root())
            .args(["impact", "--dir", ".", "--git"])
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            stderr.contains("→ src/beta.rs:4 [tally]"),
            reported,
            "{import}: {stderr}"
        );
        assert_eq!(
            output.status.code(),
            Some(i32::from(reported)),
            "{import}: {stderr}"
        );
    }
}

#[test]
fn rust_enum_type_changes_keep_only_references_to_the_selected_owner() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.write(
        "Cargo.toml",
        "[package]\nname='types'\nversion='0.1.0'\nedition='2024'\n",
    );
    repo.write(
        "src/lib.rs",
        "mod types; mod tags; mod uses; mod fields; mod copies;\n",
    );
    repo.write("src/main.rs", "fn main() {}\n");
    repo.write("src/types.rs", "pub(super) enum Member { First, Second }\n");
    repo.write("src/tags.rs", "pub(super) enum Site { Member, Other }\n");
    repo.write(
        "src/uses.rs",
        r#"use super::tags::Site;
fn tag(v: Site) -> bool {
    match v { Site::Member => true, _ => false }
}
fn qualified(v: Site) -> bool {
    match v { crate::tags::Site::Member => true, _ => false }
}
fn nested_import() {
    use super::tags::Site as Label;
    let _ = Label::Member;
}
fn genuine() -> super::types::Member {
    super::types::Member::First
}
"#,
    );
    repo.write(
        "src/fields.rs",
        r#"use super::*;
struct Member<'a> { data: &'a str }
fn field(s: &str) -> Option<Member<'_>> {
    Some(Member { data: s })
}
mod actual {
    use crate::types::Member;
    pub(super) fn make() -> Member { Member::First }
}
"#,
    );
    repo.write(
        "src/copies.rs",
        r#"#[derive(Clone)]
enum Member { Other }
fn local() -> Option<Member> { Some(Member::Other) }
fn actual() {
    use crate::types::Member;
    let _ = Member::First;
}
"#,
    );
    repo.init_git();
    repo.commit_all("initial");
    repo.write("src/types.rs", "pub(super) enum Member { Third, Second }\n");
    for staged in [false, true] {
        let flags = if staged {
            repo.stage_all();
            repo.write(
                "src/tags.rs",
                "pub(super) use crate::types::Member as Site;\n",
            );
            &["--git", "--staged"][..]
        } else {
            &["--git"][..]
        };
        let result = repo.run_json("context", flags);
        let rows = result["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["path"] == "src/types.rs")
            .unwrap()["impacted_callers"]
            .as_array()
            .unwrap();
        let lines = |file: &str| {
            rows.iter()
                .filter(|r| r["path"] == file)
                .map(|r| r["line"].as_u64().unwrap() + 1)
                .collect::<Vec<_>>()
        };
        assert_eq!(lines("src/uses.rs"), [12, 13], "staged={staged}: {result}");
        assert_eq!(lines("src/fields.rs"), [8], "staged={staged}: {result}");
        assert_eq!(lines("src/copies.rs"), [6], "staged={staged}: {result}");
    }
}

#[test]
fn rust_enum_variant_in_a_shared_lib_and_bin_source_keeps_both_origins() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.write(
        "Cargo.toml",
        "[package]\nname='shared'\nversion='0.1.0'\nedition='2024'\n",
    );
    repo.write("src/lib.rs", "pub mod types; mod tags; mod uses;\n");
    repo.write(
        "src/main.rs",
        "mod tags { pub(super) use shared::types::Member as Site; }\nmod uses; fn main() {}\n",
    );
    repo.write("src/types.rs", "pub enum Member { Member, Other }\n");
    repo.write("src/tags.rs", "pub(super) enum Site { Member, Other }\n");
    repo.write(
        "src/uses.rs",
        "fn is_member(value: crate::tags::Site) -> bool {\n    match value { crate::tags::Site::Member => true, _ => false }\n}\n",
    );
    repo.init_git();
    repo.commit_all("initial");
    repo.write("src/types.rs", "pub enum Member { Third, Other }\n");
    for staged in [false, true] {
        let flags = if staged {
            repo.stage_all();
            &["--git", "--staged"][..]
        } else {
            &["--git"][..]
        };
        let result = repo.run_json("context", flags);
        assert!(
            result["changes"].as_array().unwrap()[0]["impacted_callers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["path"] == "src/uses.rs" && row["line"] == 1),
            "staged={staged}: {result}"
        );
    }
}

#[test]
fn rust_enum_changed_type_keeps_uses_when_derive_rewrites_a_local_declaration() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.create_dir_all("rewrite/src");
    repo.write(
        "Cargo.toml",
        "[package]\nname='host'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nrewrite={path='rewrite'}\n",
    );
    repo.write(
        "rewrite/Cargo.toml",
        "[package]\nname='rewrite'\nversion='0.1.0'\nedition='2024'\n[lib]\nproc-macro=true\n",
    );
    repo.write(
        "rewrite/src/lib.rs",
        r#"extern crate proc_macro;
use proc_macro::TokenStream;
#[proc_macro_attribute]
pub fn alias(_: TokenStream, _: TokenStream) -> TokenStream {
    "type Member = crate::types::Member;".parse().unwrap()
}
"#,
    );
    repo.write("src/lib.rs", "mod types; mod uses;\n");
    repo.write("src/types.rs", "pub(super) enum Member { First, Second }\n");
    repo.write(
        "src/uses.rs",
        "use rewrite::alias as r#derive;\n#[derive(Clone)]\nenum Member { Other }\nfn actual() { let _ = Member::First; }\n",
    );
    repo.init_git();
    repo.commit_all("initial");
    repo.write("src/types.rs", "pub(super) enum Member { Third, Second }\n");
    for staged in [false, true] {
        let flags = if staged {
            repo.stage_all();
            &["--git", "--staged"][..]
        } else {
            &["--git"][..]
        };
        let result = repo.run_json("context", flags);
        assert!(
            result["changes"].as_array().unwrap()[0]["low_confidence_callers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["path"] == "src/uses.rs" && row["line"] == 3),
            "staged={staged}: {result}"
        );
    }
}

#[test]
fn rust_inherent_function_distinguishes_local_values_and_other_constructors() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.write(
        "Cargo.toml",
        "[package]\nname='palette'\nversion='0.1.0'\nedition='2024'\n",
    );
    let lib = "mod owner; mod viewer;\npub(crate) use owner::Palette;\npub fn paint() { let _ = Palette::new(); }\n";
    let owner =
        "pub(crate) struct Palette;\nimpl Palette {\n    pub(crate) fn new() -> Self { Self }\n}\n";
    repo.write("src/lib.rs", lib);
    repo.write("src/owner.rs", owner);
    repo.write(
        "src/viewer.rs",
        r#"use crate::Palette;
fn colors() -> Vec<u8> {
    let _: Option<Palette> = None;
    let mut new = Vec::new();
    new.push(3);
    new
}
fn direct() -> Palette { Palette::new() }
fn pointer() { let _: fn() -> Palette = Palette::new; }
fn alias() { use crate::Palette as Vec; let _ = Vec::new(); }
fn bound() { let new = Palette::new; let _: fn() -> Palette = new; }
fn raw_alias() { use crate::Palette as r#Vec; let _ = Vec::new(); }
fn raw_type() { type r#Vec = Palette; let _ = Vec::new(); }
fn parameter(new: &[u8]) -> usize {
    use std::io::BufRead;
    <[u8]>::len(new)
}
fn alias_constructor() { use std::vec::Vec as Buffer; let _: Vec<u8> = Buffer::new(); }
fn qualified_constructor() { let _: Vec<u8> = ::std::vec::Vec::<u8>::new(); }
"#,
    );
    repo.init_git();
    repo.commit_all("initial");
    repo.write(
        "src/lib.rs",
        lib.replace("Palette::new()", "Palette::new(1)"),
    );
    repo.write("src/owner.rs", owner.replace("fn new()", "fn new(_: u8)"));
    for staged in [false, true] {
        let flags = if staged {
            repo.stage_all();
            repo.write("src/owner.rs", owner);
            &["--git", "--staged"][..]
        } else {
            &["--git"][..]
        };
        let context = repo.run_json("context", flags);
        let rows: Vec<_> = context["changes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|f| f["path"] == "src/owner.rs")
            .flat_map(|f| f["impacted_callers"].as_array().into_iter().flatten())
            .filter(|c| c["path"] == "src/viewer.rs")
            .map(|c| c["line"].as_u64().unwrap() + 1)
            .collect();
        assert_eq!(rows, [8, 9, 10, 11, 12, 13], "staged={staged}: {context}");
    }
}

#[test]
fn rust_binary_sibling_keeps_only_constructors_of_the_changed_type() {
    for shared in [false, true] {
        let repo = TestRepo::new();
        repo.create_dir_all("src");
        repo.write(
            "Cargo.toml",
            "[package]\nname='meter'\nversion='0.1.0'\nedition='2021'\n",
        );
        if shared {
            repo.write("src/lib.rs", "mod meter;\nmod spool;\n");
        }
        let main = "mod meter;\nmod spool;\nfn main() { let _ = meter::Gauge::new(); }\n";
        let meter =
            "pub(super) struct Gauge;\nimpl Gauge {\n    pub(super) fn new() -> Self { Self }\n}\n";
        repo.write("src/main.rs", main);
        repo.write("src/meter.rs", meter);
        repo.write(
            "src/spool.rs",
            concat!(
                "use super::meter::Gauge;\n",
                "fn samples(_: &Gauge) -> Vec<usize> { Vec::new() }\n",
                "fn stale() -> Gauge { Gauge::new() }\n",
                "fn shadow() -> Gauge { use super::meter::Gauge as Vec; Vec::new() }\n",
            ),
        );
        repo.init_git();
        repo.commit_all("initial");
        repo.write("src/main.rs", main.replace("new()", "new(4)"));
        repo.write(
            "src/meter.rs",
            meter.replace("fn new()", "fn new(_: usize)"),
        );
        for staged in [false, true] {
            let flags = if staged {
                repo.stage_all();
                repo.write("src/meter.rs", meter);
                &["--git", "--staged"][..]
            } else {
                &["--git"][..]
            };
            let context = repo.run_json("context", flags);
            let change = context["changes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|file| file["path"] == "src/meter.rs")
                .unwrap();
            let lines: Vec<_> = change["impacted_callers"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|caller| caller["path"] == "src/spool.rs")
                .map(|caller| caller["line"].as_u64().unwrap() + 1)
                .collect();
            let expected: &[u64] = if shared { &[2, 3, 4] } else { &[3, 4] };
            assert_eq!(
                lines, expected,
                "shared={shared}, staged={staged}: {context}"
            );
        }
    }
}

#[test]
fn rust_variant_does_not_shadow_prelude_through_parent_glob() {
    for (reexport, direct_call, expected_line) in [
        ("", false, None),
        ("", true, Some(6)),
        ("pub use color::Tint as Vec;", false, Some(4)),
    ] {
        let repo = TestRepo::new();
        repo.create_dir_all("src");
        repo.write(
            "Cargo.toml",
            "[package]\nname='palette'\nversion='0.1.0'\nedition='2021'\n",
        );
        repo.write(
            "src/lib.rs",
            format!("pub mod color;\npub mod printing;\n{reexport}\n"),
        );
        let color = "pub struct Tint;\nimpl Tint {\n    pub fn new() -> Self { Self }\n}\npub fn light() -> Tint { Tint::new() }\n";
        repo.write("src/color.rs", color);
        let mut printing = String::from(
            "use super::*;\npub enum Ink { Tint, Clear }\npub fn labels() {\n    let _ = Vec::new();\n    if let Ink::Tint = Ink::Clear { let _ = color::light(); }\n",
        );
        if reexport.is_empty() {
            printing = printing.replace("let _ = Vec", "let _: Vec<u8> = Vec");
        }
        if direct_call {
            printing.push_str("    let _ = color::Tint::new();\n");
        }
        printing.push_str("}\n");
        repo.write("src/printing.rs", printing);
        repo.init_git();
        repo.commit_all("initial");
        repo.write("src/color.rs", color.replace("pub fn new", "fn new"));

        let impact = cargo_bin()
            .current_dir(repo.root())
            .args(["impact", "--dir", ".", "--git"])
            .output()
            .unwrap();
        let stderr = String::from_utf8(impact.stderr).unwrap();
        assert_eq!(
            impact.status.code(),
            Some(i32::from(expected_line.is_some())),
            "{stderr}"
        );
        for line in [4, 6] {
            assert_eq!(
                stderr.contains(&format!("src/printing.rs:{line} [new]")),
                expected_line == Some(line),
                "{stderr}"
            );
        }

        let review = cargo_bin()
            .current_dir(repo.root())
            .args(["review", "--dir", ".", "--git", "--hook"])
            .output()
            .unwrap();
        let hook: serde_json::Value = serde_json::from_slice(&review.stderr).unwrap();
        assert_eq!(review.status.code(), Some(1), "{hook}");
        assert_eq!(hook["api"]["rm"][0]["n"], "Tint.new", "{hook}");
        if let Some(line) = expected_line {
            assert_eq!(
                hook["impacts"][0]["refs"],
                serde_json::json!([{"p": "src/printing.rs", "ln": line - 1, "s": ["new"]}]),
                "{hook}"
            );
        } else {
            assert!(hook.get("impacts").is_none(), "{hook}");
        }
    }
}

#[test]
fn rust_cfg_attr_recursion_limit_preserves_collection_owners() {
    let limit = r#"#![cfg_attr(unix, recursion_limit = "128")]"#;
    let nested = r#"#![cfg_attr(any(unix, windows), /* depth */ recursion_limit = "256",)]"#;
    let mixed = r#"#![cfg_attr(unix, recursion_limit = "128", no_implicit_prelude)]"#;
    let computed = r#"#![cfg_attr(unix, recursion_limit = depth!())]"#;
    for (attr, stale, expected_line) in [
        ("", false, None),
        (limit, false, None),
        (nested, false, None),
        (limit, true, Some(4)),
        (mixed, false, Some(3)),
        (computed, false, Some(3)),
    ] {
        let repo = TestRepo::new();
        repo.create_dir_all("src");
        repo.write(
            "Cargo.toml",
            "[package]\nname='tiles'\nversion='0.1.0'\nedition='2024'\n",
        );
        let main = format!(
            "{attr}\nmod tiles;\nmod art;\nfn main() {{ let _ = art::paint(tiles::Tile::new(3)); }}\n"
        );
        let tiles =
            "pub struct Tile(pub u8);\nimpl Tile {\n    pub fn new(x: u8) -> Self { Self(x) }\n}\n";
        let mut art = String::from(
            "use crate::tiles::Tile;\npub fn paint(t: Tile) -> Vec<u8> {\n    let mut row = Vec::new();\n",
        );
        if stale {
            art.push_str("    row.push(Tile::new(3).0);\n");
        }
        art.push_str("    row.push(t.0);\n    row\n}\n");
        repo.write("src/main.rs", &main);
        repo.write("src/tiles.rs", tiles);
        repo.write("src/art.rs", art);
        repo.init_git();
        repo.commit_all("initial");
        repo.write("src/main.rs", main.replace("new(3)", "new(3, 1)"));
        repo.write("src/tiles.rs", tiles.replace("x: u8", "x: u8, _: u8"));

        let run = |args: &[&str]| {
            let output = cargo_bin()
                .current_dir(repo.root())
                .args(args)
                .args(["--dir", ".", "--git"])
                .output()
                .unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(
                output.status.code(),
                Some(i32::from(expected_line.is_some())),
                "{attr} {args:?} stale={stale}: {stderr}"
            );
            stderr
        };
        let impact = run(&["impact"]);
        let hook = run(&["review", "--hook"]);
        if let Some(line) = expected_line {
            assert!(
                impact.contains(&format!("src/art.rs:{line} [new]")),
                "{impact}"
            );
            let hook: serde_json::Value = serde_json::from_str(&hook).unwrap();
            assert_eq!(
                hook["impacts"][0]["refs"],
                serde_json::json!([{"p": "src/art.rs", "ln": line - 1, "s": ["new"]}]),
                "{hook}"
            );
        }
    }
}

#[test]
fn rust_associated_function_changes_distinguish_dot_calls_from_paths() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"dot_calls\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    repo.write("src/lib.rs", "mod reader; mod changed;\n");
    let before = "pub struct Item;\nimpl Item {\n    pub(super) fn add(value: u8) {}\n}\n";
    repo.write("src/changed.rs", before);
    repo.write(
        "src/reader.rs",
        concat!(
            "use crate::changed::Item;\n",
            "macro_rules! reroute { ($p:ident . $f:ident ($n:expr)) => { Item::$f($n) }; }\n",
            "fn inspect(ptr: *const u8, n: u8) {\n",
            "    let _ = unsafe { ptr.add(0) };\n",
            "    Item::add(n);\n",
            "    reroute!(ptr.add(n));\n",
            "    let f: fn(u8) = Item::add;\n",
            "    let _ = unsafe { ptr.add(0) }; Item::add(n);\n",
            "}\n",
        ),
    );
    repo.init_git();
    repo.commit_all("initial");
    repo.write("src/changed.rs", before.replace("value: u8", "value: u16"));
    for staged in [false, true] {
        let args = if staged {
            repo.stage_all();
            repo.write("src/changed.rs", before);
            &["--git", "--staged"][..]
        } else {
            &["--git"][..]
        };
        let context = repo.run_json("context", args);
        let change = &context["changes"][0];
        let lines: std::collections::BTreeSet<u64> = [
            "impacted_callers",
            "low_confidence_callers",
            "informational_callers",
        ]
        .iter()
        .flat_map(|bucket| {
            change[bucket]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|caller| {
                    caller["path"] == "src/reader.rs"
                        && caller["symbols"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|name| name == "add")
                })
                .map(|caller| caller["line"].as_u64().unwrap() + 1)
        })
        .collect();
        assert_eq!(lines, [5, 6, 7, 8].into_iter().collect(), "{context}");
    }
}

#[test]
fn rust_associated_function_keeps_calls_inside_attribute_macro_input() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.create_dir_all("weave/src");
    repo.write(
        "Cargo.toml",
        "[package]\nname='host'\nversion='0.1.0'\nedition='2021'\n[dependencies]\nweave={path='weave'}\n",
    );
    repo.write(
        "weave/Cargo.toml",
        "[package]\nname='weave'\nversion='0.1.0'\nedition='2021'\n[lib]\nproc-macro=true\n",
    );
    repo.write(
        "weave/src/lib.rs",
        r#"use proc_macro::TokenStream;
#[proc_macro_attribute]
pub fn mapped(_: TokenStream, item: TokenStream) -> TokenStream {
    item.to_string().replace("target.", "crate::producer::Item::")
        .replace("target .", "crate::producer::Item::").parse().unwrap()
}
"#,
    );
    repo.write("src/lib.rs", "mod producer; mod reader;\n");
    let producer = "pub struct Item;\npub struct Settings;\npub struct MenuHost;\nimpl Item {\n    pub fn add(_: Settings) {}\n    pub fn r#raw_call(_: Settings) {}\n}\n";
    repo.write("src/producer.rs", producer);
    repo.write(
        "src/reader.rs",
        r#"use crate::producer::Settings;
struct Other;
impl Other { fn add(self, _: Settings) {} fn raw_call(self, _: Settings) {} }
#[weave::mapped]
fn mapped() { let target = Other; target.add(Settings); }
#[inline]
fn builtin() { let target = Other; target.add(Settings); }
#[weave::mapped]
#[allow(unused)]
impl Other { fn nested() { let target = Other; target.add(Settings); } }
#[cfg_attr(all(), weave::mapped)]
mod enclosed {
    use super::*;
    pub fn run() { let target = Other; target.add(Settings); }
}
fn plain() { let target = Other; target.add(Settings); }
#[cfg_attr(any(), weave::mapped)]
fn disabled() { let target = Other; target.add(Settings); }
macro_rules! eval { ($e:expr) => {{ $e }}; }
#[weave::mapped]
fn token_call() { let target = Other; eval!(target.add(Settings)); }
fn plain_token_call() { let target = Other; eval!(target.add(Settings)); }
#[weave::mapped]
fn raw() { let target = Other; target.r#raw_call(Settings); }
#[cfg_attr(all(), inline, allow(unused))]
fn inert() { let target = Other; target.add(Settings); }
#[weave::mapped]
#[macro_export]
macro_rules! mapped_rule { () => {{ let target = Other; target.add(Settings); }}; }
fn expand() { mapped_rule!(); }
"#,
    );
    repo.init_git();
    repo.commit_all("initial");
    repo.write(
        "src/producer.rs",
        producer.replace("_: Settings", "_: MenuHost"),
    );
    for staged in [false, true] {
        let flags = if staged {
            repo.stage_all();
            repo.write("src/producer.rs", producer);
            &["--git", "--staged"][..]
        } else {
            &["--git"][..]
        };
        let result = repo.run_json("context", flags);
        let rows: Vec<_> = result["changes"][0]["impacted_callers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["path"] == "src/reader.rs")
            .map(|row| row["line"].as_u64().unwrap() + 1)
            .collect();
        assert_eq!(rows, [5, 10, 14, 21, 24, 29], "staged={staged}: {result}");
    }
}

#[test]
fn rust_associated_function_changes_with_a_trait_method_of_the_same_name() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.write(
        "Cargo.toml",
        "[package]\nname='dispatch'\nversion='0.1.0'\nedition='2021'\n",
    );
    repo.write("src/lib.rs", "mod producer; mod reader; mod config;\n");
    let config = "pub type Arg = crate::producer::Settings;\n";
    repo.write("src/config.rs", config);
    let before = "pub struct Item; pub struct Settings; pub struct MenuHost;
impl Item { pub fn add(_: Settings) -> u8 { 9 } }
pub trait Ops { fn add(self, value: crate::config::Arg) -> u8; }
impl Ops for Item { fn add(self, _: crate::config::Arg) -> u8 { 7 } }
"
    .trim_end()
    .replace('\n', "\r\n");
    repo.write("src/producer.rs", &before);
    repo.write(
        "src/reader.rs",
        "use crate::producer::*;\nfn method() -> u8 { Item.add(Settings) }\nfn associated() -> u8 { Item::add(Settings) }\n",
    );
    repo.init_git();
    repo.commit_all("initial");
    let inherent = before.replace("pub fn add(_: Settings)", "pub fn add(_: MenuHost)");
    let both = inherent.replace("crate::config::Arg", "MenuHost");
    let changed_config = config.replace("Settings", "MenuHost");
    for (source, arg, expected) in [
        (&inherent, config, &[3][..]),
        (&both, config, &[2, 3][..]),
        (&inherent, changed_config.as_str(), &[2, 3][..]),
    ] {
        repo.write("src/producer.rs", source);
        repo.write("src/config.rs", arg);
        for staged in [false, true] {
            let args = if staged {
                repo.stage_all();
                repo.write("src/producer.rs", &before);
                repo.write("src/config.rs", config);
                &["--git", "--staged"][..]
            } else {
                &["--git"][..]
            };
            let context = repo.run_json("context", args);
            let producer = context["changes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|file| file["path"] == "src/producer.rs")
                .unwrap();
            let lines: Vec<_> = producer["impacted_callers"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["path"] == "src/reader.rs")
                .map(|row| row["line"].as_u64().unwrap() + 1)
                .collect();
            assert_eq!(lines, expected, "staged={staged}: {context}");
        }
    }
}

#[test]
fn impact_rust_independent_root_values_ignore_initializer_mentions() {
    for constant in [true, false] {
        let repo = TestRepo::new();
        repo.create_dir_all("src/changed");
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"bindings\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        repo.write(
            "src/lib.rs",
            "mod changed; mod local; mod real;\nmacro_rules! marker { () => {} }\nmarker!();\n",
        );
        // 定数の側は型を変える。初期値だけの変更は、関数の本体で値を読むだけの参照を情報提供に
        // 回す (Issue #257) ので、本当の呼び出し元が impacted_callers に残る対照にならない。
        let (before, after, local, real) = if constant {
            (
                "mod child;\nconst KNOWN_FLAGS: u8 = 1;\n",
                "mod child;\nconst KNOWN_FLAGS: u16 = 3;\n",
                "const KNOWN_FLAGS: u8 = 1;\npub fn local() -> u8 { let result = KNOWN_FLAGS; if matches!(result, 0) { 0 } else { result } }\n#[cfg(test)] mod tests {}\n",
                "pub fn real() {}\n",
            )
        } else {
            (
                "pub(crate) fn normalize(x: u8) -> u8 { x }\n",
                "pub(crate) fn normalize(x: u16, _: bool) -> u16 { x }\n",
                "fn normalize(x: u8) -> u8 { x }\npub fn local() -> u8 { let result = normalize(1); if matches!(result, 0) { 0 } else { result } }\n#[cfg(test)] mod tests {}\n",
                "pub fn real() -> u8 { crate::changed::normalize(1) }\n",
            )
        };
        repo.write("src/changed.rs", before);
        if constant {
            repo.write(
                "src/changed/child.rs",
                "pub fn real() -> u8 { super::KNOWN_FLAGS }\n",
            );
        }
        repo.write("src/local.rs", local);
        repo.write("src/real.rs", real);
        repo.init_git();
        repo.commit_all("initial");
        repo.write("src/changed.rs", after);
        let context = repo.run_json("context", &["--git"]);
        let has_caller = |bucket: &str, path: &str| {
            context["changes"].as_array().unwrap().iter().any(|change| {
                change[bucket]
                    .as_array()
                    .is_some_and(|callers| callers.iter().any(|caller| caller["path"] == path))
            })
        };
        assert!(!has_caller("impacted_callers", "src/local.rs"), "{context}");
        let true_caller = if constant {
            "src/changed/child.rs"
        } else {
            "src/real.rs"
        };
        assert!(has_caller("impacted_callers", true_caller), "{context}");
    }
}

#[test]
fn impact_rust_enum_variants_have_their_own_declaration_owner() {
    for case in [
        "plain",
        "alias",
        "tuple",
        "generic",
        "type alias",
        "conditional",
        "path",
        "variant cfg",
        "attribute",
    ] {
        let repo = TestRepo::new();
        repo.create_dir_all("src");
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"variants\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        let module = match case {
            "conditional" => "#[cfg(feature = \"enabled\")] mod kind;",
            "path" => "#[path = \"other.rs\"] mod kind;",
            _ => "mod kind;",
        };
        repo.write("src/lib.rs", format!("mod changed; {module} mod caller; mod real;\nmacro_rules! marker {{ () => {{}} }}\nmarker!();\n"));
        let attribute = if case == "attribute" {
            "#[transform]"
        } else {
            "#[derive(Clone, Debug)]"
        };
        let variant = if case == "tuple" {
            "Reference(u8)"
        } else if case == "variant cfg" {
            "#[cfg(feature = \"enabled\")] Reference"
        } else {
            "Reference"
        };
        repo.write(
            "src/kind.rs",
            format!("{attribute}\npub enum Kind {{ {variant}, Other }}\n"),
        );
        repo.write("src/other.rs", "pub enum Kind { Reference, Other }\n");
        let caller = match case {
            "alias" => "use crate::kind::Kind as K;\npub fn other() -> K { K::Reference }\n",
            "generic" => "pub fn other<Kind>() { let value = Kind::Reference; }\n",
            "type alias" => {
                "type Kind = crate::kind::Kind;\npub fn other() -> Kind { Kind::Reference }\n"
            }
            "tuple" => "use crate::kind::{Kind};\npub fn other() -> Kind { Kind::Reference(1) }\n",
            _ => {
                "use crate::kind::{Kind};\npub fn other() -> Kind { let result = Kind::Reference; result }\n"
            }
        };
        repo.write("src/caller.rs", caller);
        repo.write(
            "src/real.rs",
            "pub fn real() -> crate::changed::Reference { crate::changed::Reference(1) }\n",
        );
        repo.write(
            "src/changed.rs",
            "pub(crate) struct Reference(pub(crate) u8);\n",
        );
        repo.init_git();
        repo.commit_all("initial");
        let refs_before = repo.run_json("refs", &["--name", "Reference"]);
        repo.write(
            "src/changed.rs",
            "pub(crate) struct Reference(pub(crate) u16);\n",
        );
        let context = repo.run_json("context", &["--git"]);
        let has = |bucket: &str, path: &str| {
            context["changes"].as_array().unwrap().iter().any(|change| {
                change[bucket]
                    .as_array()
                    .is_some_and(|callers| callers.iter().any(|caller| caller["path"] == path))
            })
        };
        assert!(has("impacted_callers", "src/real.rs"), "{case}: {context}");
        assert_eq!(
            has("impacted_callers", "src/caller.rs"),
            !matches!(case, "plain" | "alias" | "tuple"),
            "{case}: {context}"
        );
        let refs_after = repo.run_json("refs", &["--name", "Reference"]);
        let uses = |result: &serde_json::Value| {
            result["refs"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|entry| entry["kind"] == "ref")
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(uses(&refs_before), uses(&refs_after), "{case}");
    }
}

#[test]
fn impact_rust_format_arguments_require_standard_macro_binding() {
    for case in [
        "plain",
        "root shadow",
        "parent shadow",
        "parent import",
        "parent glob",
        "local shadow",
        "import",
        "block",
        "nested macro",
        "qualified",
        "config",
        "self import",
        "unrelated path",
        "assert variable",
        "assert shadow",
        "include source",
    ] {
        let repo = TestRepo::new();
        repo.create_dir_all("src");
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"format_bindings\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        repo.write(
            "src/main.rs",
            "mod changed; mod real;\nfn main() { let _ = real::real(); }\n",
        );
        let macro_definition = "macro_rules! format { ($($args:tt)*) => { String::new() }; }\n";
        repo.write(
            "src/lib.rs",
            format!(
                "{}mod changed; mod local; mod real;\n",
                if case == "parent shadow" {
                    macro_definition
                } else {
                    ""
                }
            ),
        );
        if matches!(
            case,
            "unrelated path" | "assert variable" | "assert shadow" | "include source"
        ) {
            repo.write(
                "src/lib.rs",
                "mod changed; mod local; mod real; mod extra;\n",
            );
            match case {
                "unrelated path" => {
                    repo.write("src/lib.rs", "mod changed; mod local; mod real; #[path = \"item.rs\"] mod extra;\n");
                    repo.create_dir_all("src/relocated");
                    repo.write("src/extra.rs", "#[path = \"item.rs\"] mod item;\n");
                    repo.write("src/item.rs", "pub fn item() {}\n");
                }
                "include source" => repo.write("src/extra.rs", "include!(\"external.rs\");\n"),
                "assert shadow" => repo.write("src/extra.rs", "macro_rules! assert { ($($args:tt)*) => {} }\nfn demo() { let include = |x: bool| x; assert!(include(true)); }\n"),
                _ => repo.write("src/extra.rs", "fn demo() { let include = |x: bool| x; assert!(include(true)); assert!(!include(false)); }\n"),
            }
        }
        if matches!(case, "parent import" | "parent glob") {
            let imported = if case == "parent import" {
                "use crate::macros::format;"
            } else {
                "use crate::macros::*;"
            };
            repo.write(
                "src/lib.rs",
                format!("{imported} mod macros; mod changed; mod local; mod real;\n"),
            );
            repo.write("src/macros.rs", "#[macro_export] macro_rules! replacement_format { ($($args:tt)*) => { String::new() }; }\npub use crate::replacement_format as format;\n");
        }
        let prefix = match case {
            "root shadow" => macro_definition,
            "import" => "use crate::macros::format;\n",
            "self import" => "use std::io::{self, Write};\n",
            _ => "",
        };
        let local = if case == "local shadow" {
            macro_definition
        } else {
            ""
        };
        let argument = match case {
            "block" => "{ let normalize = crate::changed::normalize; normalize(1) }",
            "nested macro" => "custom!(normalize(1))",
            "qualified" => "crate::changed::normalize(1)",
            _ => "normalize(1)",
        };
        let source = format!(
            "{prefix}fn normalize(value: u8) -> u8 {{ value }}\npub fn local() -> Option<String> {{\n{local} Some(format!(\"{{}}{{}} {{}}\", if true {{ \"a\" }} else {{ \"b\" }}, 1, {argument}))\n}}\n#[cfg(test)] mod tests {{}}\n"
        );
        repo.write("src/local.rs", &source);
        repo.write(
            "src/changed.rs",
            "pub(crate) fn normalize(value: u8) -> u8 { value }\n",
        );
        repo.write(
            "src/real.rs",
            "pub fn real() -> u8 { crate::changed::normalize(1) }\n",
        );
        if case == "config" {
            repo.create_dir_all(".cargo");
            repo.write(
                ".cargo/config.toml",
                "[build]\nrustflags = [\"--extern\", \"std=other.rlib\"]\n",
            );
        }
        repo.init_git();
        repo.commit_all("initial");
        repo.write(
            "src/changed.rs",
            "pub(crate) fn normalize(value: u16, _: bool) -> u16 { value }\n",
        );
        let context = repo.run_json("context", &["--git"]);
        let line = source
            .lines()
            .position(|line| line.contains("Some(format!"))
            .unwrap();
        let changes = context["changes"].as_array().unwrap();
        let calls = changes[0]["impacted_callers"].as_array().unwrap();
        assert!(
            calls.iter().any(|caller| caller["path"] == "src/real.rs"),
            "{case}: {context}"
        );
        assert_eq!(
            calls
                .iter()
                .any(|caller| caller["path"] == "src/local.rs" && caller["line"] == line),
            !matches!(
                case,
                "plain"
                    | "self import"
                    | "unrelated path"
                    | "assert variable"
                    | "parent import"
                    | "parent glob"
            ),
            "{case}: {context}"
        );
        if case == "plain" {
            repo.write(
                "src/real.rs",
                "pub fn real() -> u8 { crate::changed::normalize(1, true) as u8 }\n",
            );
            for command in ["impact", "review"] {
                let output = cargo_bin()
                    .args([command, "--git", "--hook", "--dir"])
                    .arg(repo.root())
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{command}: {output:?}");
            }
            repo.stage_all();
            let staged = repo.run_json("context", &["--git", "--staged"]);
            assert!(
                staged["changes"].as_array().unwrap().iter().any(|change| {
                    change["impacted_callers"].as_array().is_some_and(|calls| {
                        calls.iter().any(|caller| caller["path"] == "src/local.rs")
                    })
                }),
                "{staged}"
            );
        }
    }
}

/// 文・末尾式の位置の `format!` そのものは束縛を作らない。標準と証明した呼び出しだけを
/// 再束縛の障壁から外し、ほかの文のマクロは障壁に残す (Issue #260)。
#[test]
fn impact_rust_format_arguments_in_statement_positions_use_local_bindings() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"format_statements\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    repo.write("src/lib.rs", "mod changed; mod local; mod real;\n");
    repo.write(
        "src/changed.rs",
        "pub(crate) fn normalize(value: u8) -> u8 { value }\n",
    );
    repo.write(
        "src/real.rs",
        "pub fn real() -> u8 { crate::changed::normalize(1) }\n",
    );
    let local = "fn normalize(value: u8) -> u8 {\n    value\n}\n\npub fn tail() -> String {\n    format!(\"{}\", normalize(1))\n}\n\npub fn statement() {\n    format!(\"{}\", normalize(2));\n}\n\npub fn after_macro() -> String {\n    make_binding!();\n    format!(\"{}\", normalize(3))\n}\n";
    repo.write("src/local.rs", local);
    repo.init_git();
    repo.commit_all("initial");
    repo.write(
        "src/changed.rs",
        "pub(crate) fn normalize(value: u16, _: bool) -> u16 { value }\n",
    );
    let context = repo.run_json("context", &["--git"]);
    let calls = context["changes"][0]["impacted_callers"]
        .as_array()
        .unwrap();
    let reported = |path: &str, needle: &str| {
        let line = local
            .lines()
            .position(|line| line.contains(needle))
            .unwrap();
        calls
            .iter()
            .any(|caller| caller["path"] == path && caller["line"] == line)
    };
    assert!(
        calls.iter().any(|caller| caller["path"] == "src/real.rs"),
        "{context}"
    );
    assert!(!reported("src/local.rs", "normalize(1)"), "{context}");
    assert!(!reported("src/local.rs", "normalize(2)"), "{context}");
    assert!(reported("src/local.rs", "normalize(3)"), "{context}");
}

fn private_helpers_repo() -> TestRepo {
    let repo = TestRepo::new();
    repo.create_dir_all("src/style");
    repo.create_dir_all("src/config");
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    repo.write(
        "src/lib.rs",
        "mod config; mod literal; mod style;\nmacro_rules! marker { () => { const MARKER: u8 = 0; } }\nmarker!();\n",
    );
    repo.write(
        "src/config/mod.rs",
        "mod paths;\nuse paths::{compile_includes, compile_excludes};\n",
    );
    repo.write(
        "src/config/paths.rs",
        "pub fn compile_includes() {}\npub fn compile_excludes() {}\n",
    );
    repo.write(
        "src/style/mod.rs",
        "use super::literal;\nmod string_literals; mod percent_array; mod symbol_array; mod word_array;\n",
    );
    repo.write(
        "src/style/string_literals.rs",
        "fn inspect_body(x: u8) -> u8 { x }\nfn to_string_literal(x: u8) -> u8 { x }\nfn escape_string(x: u8) -> u8 { x }\n",
    );
    repo.write(
        "src/literal.rs",
        "pub(crate) fn inspect_body(x: u8) -> u8 { x }\npub(crate) fn to_string_literal(x: u8) -> u8 { x }\npub(crate) fn escape_string(x: u8) -> u8 { x }\nfn first() -> String { format!(\"{}\", inspect_body(1)) }\nfn second() -> String { format!(\"{}\", inspect_body(1)) }\nfn third() -> String { format!(\"{}\", to_string_literal(1)) }\n",
    );
    repo.write(
        "src/style/percent_array.rs",
        "use super::literal::{escape_string};\nfn call() -> u8 { let out = escape_string(1); out }\n",
    );
    repo.write(
        "src/style/symbol_array.rs",
        "use super::literal::to_string_literal;\nfn call() -> u8 { to_string_literal(1) }\n",
    );
    repo.write(
        "src/style/word_array.rs",
        "use super::literal::to_string_literal;\nfn first() -> u8 { to_string_literal(1) }\nfn second() -> u8 { to_string_literal(1) }\n",
    );
    repo
}

fn change_private_helpers(repo: &TestRepo, suffix: &str) {
    repo.write(
        "src/style/string_literals.rs",
        format!(
            "fn inspect_body(x: u64) -> u64 {{ x }}\nfn to_string_literal(x: u64) -> u64 {{ x }}\nfn escape_string(x: u64) -> u64 {{ x }}\n{suffix}"
        ),
    );
}

fn helper_change(context: &serde_json::Value) -> &serde_json::Value {
    context["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["path"] == "src/style/string_literals.rs")
        .unwrap()
}

fn asserted_receiver_repo() -> TestRepo {
    let repo = private_helpers_repo();
    // Keep the assertion's ancestry ordinary. The unrelated module macro still
    // prevents the general owner resolver from hiding a broken leaf proof.
    repo.write("src/lib.rs", "mod config; mod literal; mod style;\n");
    repo.write(
        "src/style/mod.rs",
        "use super::literal;\nmod string_literals; mod percent_array; mod symbol_array; mod word_array;\nmacro_rules! marker { () => { #[allow(dead_code)] const MARKER: u8 = 0; } }\nmarker!();\n",
    );
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[[bin]]\nname = \"sample\"\npath = \"src/main.rs\"\n",
    );
    repo.write("src/main.rs", "fn main() {}\n");
    repo.create_dir_all("tests");
    repo.create_dir_all("crates/compat/src");
    repo.write(
        "tests/build_support.rs",
        "#[path = \"../crates/compat/src/build_support.rs\"]\nmod build_support;\n",
    );
    repo.write("crates/compat/src/build_support.rs", "pub fn build() {}\n");
    repo.write(
        "src/config/paths.rs",
        "pub fn compile_includes() {}\npub fn compile_excludes() {}\n#[derive(Clone, Debug, Default)]\nstruct Patterns;\nimpl Patterns { fn matches(&self, _: &str) -> bool { true } }\n#[cfg(test)]\nmod tests {\n    use super::Patterns;\n    #[test]\n    fn checks() {\n        let include = Patterns;\n        assert!(include.matches(\"file\"));\n        assert!(!include.matches(\"temporary\"));\n        assert!(include.matches(\"nowhere/deep/lib/a.rb\"));\n        assert!(include.matches(\"./nowhere/deep/lib/a.rb\"));\n    }\n}\n",
    );
    repo
}

#[test]
fn impact_rust_private_helpers_ignore_proven_assert_receivers() {
    let repo = asserted_receiver_repo();
    repo.init_git();
    repo.commit_all("initial");
    let refs_before = repo.run_json("refs", &["--name", "to_string_literal"]);
    let dead_before = repo.run_json("dead-code", &[]);
    change_private_helpers(&repo, "");

    let context = repo.run_json("context", &["--git"]);
    let change = helper_change(&context);
    assert_eq!(change["affected_symbols"].as_array().unwrap().len(), 3);
    for bucket in [
        "impacted_callers",
        "low_confidence_callers",
        "informational_callers",
    ] {
        assert!(
            change[bucket]
                .as_array()
                .is_none_or(|callers| callers.is_empty()),
            "{bucket}: {context}"
        );
    }
    let refs_after = repo.run_json("refs", &["--name", "to_string_literal"]);
    let references = |result: &serde_json::Value| {
        result["refs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|reference| reference["kind"] == "ref")
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(references(&refs_before), references(&refs_after));
    assert_eq!(references(&refs_after).len(), 6);
    assert_eq!(dead_before, repo.run_json("dead-code", &[]));
    let output = cargo_bin()
        .args(["impact", "--dir", repo.root().to_str().unwrap(), "--git"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    repo.stage_all();
    let staged = repo.run_json("context", &["--git", "--staged"]);
    assert!(
        helper_change(&staged)["impacted_callers"]
            .as_array()
            .is_some_and(|callers| !callers.is_empty()),
        "staged: {staged}"
    );
}

#[test]
fn impact_rust_private_helpers_keep_unproven_assert_environments() {
    for (path, source) in [
        (
            "src/config/paths.rs",
            "macro_rules! assert { ($head:ident.$tail:ident($($args:tt)*)) => { $head!(\"extra.rs\"); }; }\nfn f() { assert!(include.matches(\"file\")); }\n",
        ),
        (
            "src/config/mod.rs",
            "macro_rules! assert { ($head:ident.$tail:ident($($args:tt)*)) => { $head!(\"extra.rs\"); }; }\nmod paths;\n",
        ),
        (
            "src/lib.rs",
            "macro_rules! assert { ($head:ident.$tail:ident($($args:tt)*)) => { $head!(\"extra.rs\"); }; }\nmod config; mod literal; mod style;\n",
        ),
        (
            "src/config/mod.rs",
            "use crate::other::load as assert;\nmod paths;\n",
        ),
        (
            "src/config/paths.rs",
            "use crate::other::*;\nfn f() { assert!(include.matches(\"file\")); }\n",
        ),
        (
            "src/lib.rs",
            "#[macro_use]\nmod other;\nmod config; mod literal; mod style;\n",
        ),
        (
            "src/config/paths.rs",
            "#[make_assert]\nstruct Generated;\nfn f() { assert!(include.matches(\"file\")); }\n",
        ),
        (
            "src/elsewhere.rs",
            "#[path = \"config/paths.rs\"]\nmod reused;\n",
        ),
        (
            "src/elsewhere.rs",
            "macro_rules! attach { ($attribute:ident) => { #[$attribute = \"config/paths.rs\"] mod reused; }; }\n",
        ),
        (
            "Cargo.toml",
            "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[[bin]]\nname = \"alternate\"\npath = \"src/config/alternate.rs\"\n",
        ),
        ("src/config/paths.rs", "fn f() { load!(include.any); }\n"),
        (
            "src/config/paths.rs",
            "fn f() { assert!(include.matches(other!())); }\n",
        ),
        (
            "src/config/paths.rs",
            "fn f() { assert!(include!(\"extra.rs\")); }\n",
        ),
        (
            "src/elsewhere.rs",
            "#[macro_export]\nmacro_rules! println { () => { macro_rules! assert { ($head:ident.$method:ident()) => { $head!(\"extra.rs\"); }; } }; }\n",
        ),
    ] {
        let repo = asserted_receiver_repo();
        repo.write(path, source);
        repo.init_git();
        repo.commit_all("initial");
        change_private_helpers(&repo, "");
        let context = repo.run_json("context", &["--git"]);
        assert!(
            helper_change(&context)["impacted_callers"]
                .as_array()
                .is_some_and(|callers| callers
                    .iter()
                    .any(|caller| caller["path"] == "src/literal.rs")),
            "{path}: {source}\n{context}"
        );
    }
}

#[test]
fn impact_rust_private_helpers_assert_proof_keeps_descendant_callers() {
    let repo = asserted_receiver_repo();
    repo.create_dir_all("src/style/string_literals");
    repo.write(
        "src/style/string_literals/child.rs",
        "pub fn call() { super::inspect_body(1); }\n",
    );
    repo.write(
        "src/style/string_literals.rs",
        "fn inspect_body(x: u8) -> u8 { x }\nfn to_string_literal(x: u8) -> u8 { x }\nfn escape_string(x: u8) -> u8 { x }\nmod child;\n",
    );
    repo.init_git();
    repo.commit_all("initial");
    change_private_helpers(&repo, "mod child;\n");
    let context = repo.run_json("context", &["--git"]);
    assert!(
        helper_change(&context)["impacted_callers"]
            .as_array()
            .is_some_and(|callers| callers.iter().any(|caller| {
                caller["path"] == "src/style/string_literals/child.rs"
                    && caller["symbols"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|name| name == "inspect_body")
            })),
        "{context}"
    );
}

#[test]
fn impact_rust_private_helpers_ignore_include_substrings_in_imports() {
    let repo = private_helpers_repo();
    repo.init_git();
    repo.commit_all("initial");
    let refs_before = repo.run_json("refs", &["--name", "to_string_literal"]);
    change_private_helpers(&repo, "");

    let context = repo.run_json("context", &["--git"]);
    let change = helper_change(&context);
    assert_eq!(change["affected_symbols"].as_array().unwrap().len(), 3);
    for bucket in [
        "impacted_callers",
        "low_confidence_callers",
        "informational_callers",
    ] {
        assert!(
            change[bucket]
                .as_array()
                .is_none_or(|callers| callers.is_empty()),
            "{bucket}: {context}"
        );
    }
    let refs_after = repo.run_json("refs", &["--name", "to_string_literal"]);
    let references = |result: &serde_json::Value| {
        result["refs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|reference| reference["kind"] == "ref")
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(references(&refs_before), references(&refs_after));
    assert_eq!(references(&refs_after).len(), 6);

    let output = cargo_bin()
        .args(["impact", "--dir", repo.root().to_str().unwrap(), "--git"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    repo.stage_all();
    let staged = repo.run_json("context", &["--git", "--staged"]);
    assert!(
        helper_change(&staged)["impacted_callers"]
            .as_array()
            .is_some_and(|callers| !callers.is_empty()),
        "staged の未証明な参照は保持する: {staged}"
    );
}

#[test]
fn impact_rust_private_helpers_keep_real_descendant_and_include_callers() {
    for (extra_source, suffix, caller_path) in [
        (
            "pub fn call() { super::inspect_body(1); }\n",
            "mod child;\n",
            "src/style/string_literals/child.rs",
        ),
        (
            "use std::include as load;\nload!(\"style/string_literals.rs\");\npub fn call() { inspect_body(1); }\n",
            "",
            "src/included.rs",
        ),
    ] {
        let repo = private_helpers_repo();
        repo.create_dir_all("src/style/string_literals");
        repo.write(caller_path, extra_source);
        if !suffix.is_empty() {
            repo.write(
                "src/style/string_literals.rs",
                format!(
                    "fn inspect_body(x: u8) -> u8 {{ x }}\nfn to_string_literal(x: u8) -> u8 {{ x }}\nfn escape_string(x: u8) -> u8 {{ x }}\n{suffix}"
                ),
            );
        } else {
            repo.write(
                "src/lib.rs",
                "mod config; mod literal; mod style; mod included;\nmacro_rules! marker { () => { const MARKER: u8 = 0; } }\nmarker!();\n",
            );
        }
        repo.init_git();
        repo.commit_all("initial");
        change_private_helpers(&repo, suffix);
        let context = repo.run_json("context", &["--git"]);
        let change = helper_change(&context);
        assert!(
            ["impacted_callers", "low_confidence_callers"]
                .iter()
                .any(|bucket| change[bucket]
                    .as_array()
                    .is_some_and(|callers| callers.iter().any(|caller| {
                        caller["path"] == caller_path
                            && caller["symbols"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .any(|name| name == "inspect_body")
                    }))),
            "{caller_path}: {context}"
        );
        if !suffix.is_empty() {
            assert!(
                change["impacted_callers"]
                    .as_array()
                    .is_some_and(|callers| callers
                        .iter()
                        .any(|caller| caller["path"] == caller_path))
            );
            let output = cargo_bin()
                .args(["impact", "--dir", repo.root().to_str().unwrap(), "--git"])
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
        }
    }
}
