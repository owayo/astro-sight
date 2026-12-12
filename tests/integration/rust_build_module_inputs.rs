use super::support::{TestRepo, cargo_bin};
use std::path::Path;

fn hook(repo: &TestRepo, staged: bool) -> (i32, serde_json::Value) {
    let mut command = cargo_bin();
    command
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root());
    if staged {
        command.arg("--staged");
    }
    let output = command.output().unwrap();
    let json = if output.stderr.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&output.stderr).unwrap()
    };
    (output.status.code().unwrap(), json)
}

const BUILD: &str = r#"use std::{env, path::Path};
#[path = "codegen/emit.rs"]
mod emit;
#[path = "codegen/rows.rs"]
mod rows;
fn main() {
    let output = Path::new(&env::var("OUT_DIR").unwrap()).join("rows.rs");
    emit::emit(&output);
}
"#;
const WRITER: &str = r#"use crate::rows::load;
use std::fs;
pub fn emit(out: &std::path::Path) {
    let rows = load();
    let text = format!("pub const ROWS: [u8; {}] = {:?};\n", rows.len(), rows);
    fs::write(out, text).unwrap();
}
"#;
const ROWS: &str = "pub fn load() -> Vec<u8> { vec![1, 2, 3] }\n";
const INCLUDE: &str = "include!(concat!(env!(\"OUT_DIR\"), \"/rows.rs\"));\n";

fn write_package(repo: &TestRepo, directory: &str) {
    let dir = Path::new(directory);
    repo.create_dir_all(dir.join("src"));
    repo.create_dir_all(dir.join("codegen"));
    repo.write(dir.join("Cargo.toml"), format!("[package]\nname = \"table_{directory}\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = \"prebuild.rs\"\n"));
    repo.write(dir.join("prebuild.rs"), BUILD);
    repo.write(dir.join("codegen/emit.rs"), WRITER);
    repo.write(dir.join("codegen/rows.rs"), ROWS);
}

#[test]
fn build_script_module_paths_do_not_spread_a_trait_import_to_the_library() {
    let repo = TestRepo::new();
    repo.init_git();
    write_package(&repo, "");
    repo.write("src/lib.rs", format!("{INCLUDE}pub mod feed; mod brush; mod printer;\npub fn caption(x: u8) -> u8 {{ printer::label(x) }}\n"));
    repo.write("src/feed.rs", "pub fn evens(xs: &[u8]) -> impl Iterator<Item = u8> + '_ { xs.iter().copied().filter(|n| n % 2 == 0) }\n");
    repo.write("src/brush.rs", "pub trait Brush { fn paint(&self) -> u8; }\nimpl Brush for u8 { fn paint(&self) -> u8 { *self } }\n");
    repo.write("src/printer.rs", "pub fn label(x: u8) -> u8 {\n    x\n}\n");
    repo.commit_all("baseline");
    repo.write(
        "src/printer.rs",
        "use crate::brush::Brush;\n\npub fn label(x: u8) -> u8 {\n    x.paint()\n}\n",
    );
    repo.stage_all();
    for staged in [false, true] {
        let (code, json) = hook(&repo, staged);
        assert_eq!(code, 0, "staged={staged}: {json}");
        assert!(
            json["api"]["mod"].as_array().is_none_or(Vec::is_empty),
            "staged={staged}: {json}"
        );
    }
}

#[test]
fn build_inputs_reaching_generated_rust_keep_opaque_return_changes_blocking() {
    const REDIRECT: &str =
        r#"include!(concat!(env!("CARGO_MANIFEST_DIR"), "/codegen/template.rs"));"#;
    let bytes = format!(
        "let bytes = vec!{:?}; std::fs::write(out, bytes).unwrap();",
        REDIRECT.as_bytes()
    );
    let cases = [
        // build script の module をそのまま lib にコピーする。
        (
            "copy",
            "codegen/rows.rs",
            r#"std::fs::copy("codegen/rows.rs", out).unwrap();"#,
        ),
        // 補助 module の隣の別ソースをコンパイル時に読む。
        (
            "template",
            "codegen/template.rs",
            r#"std::fs::write(out, include_str!("template.rs")).unwrap();"#,
        ),
        // 出力する Rust 自体が、別のファイルの取り込みだけを書く。
        (
            "redirect",
            "codegen/template.rs",
            r#"std::fs::write(out, include_str!("redirect.inc")).unwrap();"#,
        ),
        // 生成する Rust をバイト列で組み立てた場合も、参照するパスを決めない。
        ("bytes", "codegen/template.rs", bytes.as_str()),
        // include! で別のファイルに委譲すると、そこにあるパスは build script の木からは分からない。
        (
            "delegate",
            "codegen/template.rs",
            r#"include!("copy.inc");"#,
        ),
    ];
    let repo = TestRepo::new();
    repo.init_git();
    for (directory, input, generator) in cases {
        let dir = Path::new(directory);
        write_package(&repo, directory);
        repo.write(dir.join(input), ROWS);
        repo.write(dir.join("codegen/redirect.inc"), REDIRECT);
        repo.write(
            dir.join("codegen/copy.inc"),
            r#"std::fs::copy("codegen/template.rs", out).unwrap()"#,
        );
        repo.write(
            dir.join("codegen/emit.rs"),
            format!("pub fn emit(out: &std::path::Path) {{ {generator} }}\n"),
        );
        repo.write(
            dir.join("src/lib.rs"),
            format!("{INCLUDE}pub fn values() -> impl std::fmt::Debug {{ load() }}\n"),
        );
    }
    // 数表の生成器自身の変更は、配列長を通して IntoIter の具象型に届く。
    write_package(&repo, "length");
    repo.write(
        "length/src/lib.rs",
        format!("{INCLUDE}pub fn values() -> impl Iterator<Item = u8> {{ ROWS.into_iter() }}\n"),
    );
    // 生成した use の参照先と、同名のローカル関数がある標準の read の入力も lib の型に届く。
    for (directory, imports, generator, expression) in [
        (
            "alias",
            "",
            r#"std::fs::write(out, "pub(crate) use crate::engine::load as generated_load;").unwrap();"#,
            "generated_load()",
        ),
        (
            "reads",
            "use std::fs::read;",
            r#"let bytes = read(["src/engi", "ne.rs"].join("")).unwrap();
            let text = format!("pub const ROWS: [u8; {}] = {:?};", bytes.len(), bytes);
            std::fs::write(out, text).unwrap();"#,
            "ROWS.into_iter()",
        ),
    ] {
        write_package(&repo, directory);
        let dir = Path::new(directory);
        repo.write(
            dir.join("codegen/rows.rs"),
            "pub fn load() -> u32 { 1 }\npub fn read() -> Vec<u8> { vec![0] }\n",
        );
        repo.write(dir.join("codegen/emit.rs"), format!("pub use crate::rows::load;\n{imports}\npub fn emit(out: &std::path::Path) {{ {generator} }}\n"));
        repo.write(
            dir.join("src/lib.rs"),
            format!(
                "mod engine;\n{INCLUDE}pub fn values() -> impl std::fmt::Debug {{ {expression} }}\n"
            ),
        );
        repo.write(
            dir.join("src/engine.rs"),
            "pub(crate) fn load() -> u8 { 1 }\n",
        );
    }
    repo.commit_all("baseline");
    for directory in ["alias", "reads"] {
        repo.write(
            Path::new(directory).join("src/engine.rs"),
            "pub(crate) fn load() -> u16 { 1 }\n",
        );
    }
    repo.write(
        "length/codegen/rows.rs",
        "pub fn load() -> Vec<u8> { vec![1, 2, 3, 4] }\n",
    );
    for (directory, input, _) in cases {
        repo.write(
            Path::new(directory).join(input),
            "pub fn load() -> std::rc::Rc<[u8]> { std::rc::Rc::from([1, 2, 3]) }\n",
        );
    }
    repo.stage_all();
    for staged in [false, true] {
        let (code, json) = hook(&repo, staged);
        assert_eq!(code, 1, "staged={staged}: {json}");
        for directory in cases
            .iter()
            .map(|case| case.0)
            .chain(["length", "alias", "reads"])
        {
            let library = format!("{directory}/src/lib.rs");
            assert!(
                json["api"]["mod"].as_array().is_some_and(|items| items
                    .iter()
                    .any(|item| item["n"] == "values" && item["f"] == library)),
                "{directory}, staged={staged}: {json}"
            );
        }
    }
}
