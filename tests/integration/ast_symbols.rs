//! ast / symbols / calls / imports / sequence / lint サブコマンドの統合テスト。

#[allow(unused_imports)]
use super::support::*;
#[allow(unused_imports)]
use std::process::{Command, Stdio};

#[test]
fn ast_on_own_source() {
    // Default compact output: schema present, range as array, no id/named/hash
    let output = cargo_bin()
        .args(["ast", "--path", "src/main.rs", "--line", "0", "--col", "0"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["lang"], "rust");
    assert!(!json["ast"].as_array().unwrap().is_empty());
    assert!(json["schema"]["range"].as_str().is_some());
    // compact: path instead of location, lang instead of language
    assert!(json["path"].as_str().is_some());
    // compact: range is [sL,sC,eL,eC] array, no id/named
    let first = &json["ast"][0];
    assert!(first["range"].as_array().is_some());
    assert!(first.get("id").is_none());
    assert!(first.get("named").is_none());
}

#[test]
fn ast_reports_unescaped_line_breaks_only_in_ordinary_js_strings() {
    let tmp = tempfile::tempdir().unwrap();
    for ext in ["js", "jsx", "ts", "tsx"] {
        let mut marked = String::new();
        for quote in ['\'', '"'] {
            for newline in ["\n", "\r", "\r\n"] {
                for (before, marker) in [
                    ("", "|"),
                    ("\\", ""),
                    ("\\\\", "|"),
                    ("\\\\\\", ""),
                    ("\\?", "|"),
                ] {
                    marked.push_str(&format!("void {quote}é{before}{marker}{newline}{quote};\n"));
                }
                marked.push_str(&format!("void {quote}é\\{newline}字|{newline}{quote};\n"));
            }
        }
        marked.push_str("void \"a\\nb\\r\\u000a\u{2028}\u{2029}\";\n");
        marked.push_str("void `a\n${'é|\n'}`;\n");
        marked.push_str("/* \"a\n\" */ void /[\"']/;\n");
        // この改行には文法自体が後続の識別子の位置で ERROR を返す。
        marked.push_str("void 'abc\n|after';\n");
        if matches!(ext, "jsx" | "tsx") {
            marked.push_str("void <x a=\"é\n\" b='é\r\n字' c={\"é|\n\"} />;\n");
        }
        if matches!(ext, "ts" | "tsx") {
            marked.push_str("type Bad = 'é|\r';\n");
        }

        let mut source = String::new();
        let mut expected = Vec::new();
        for (index, part) in marked.split('|').enumerate() {
            if index > 0 {
                let line = source.bytes().filter(|&b| b == b'\n').count();
                let column = source.rsplit('\n').next().unwrap().len();
                expected.push((line, column));
            }
            source.push_str(part);
        }
        let path = tmp.path().join(format!("sample.{ext}"));
        std::fs::write(&path, source).unwrap();
        for command in ["ast", "symbols"] {
            let mut cmd = cargo_bin();
            cmd.args([command, "--path"]).arg(&path).arg("--no-cache");
            if command == "ast" {
                cmd.args(["--line", "0", "--col", "6"]);
            }
            let output = cmd.output().unwrap();
            assert!(output.status.success(), "{ext} {command}");
            let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            let actual: Vec<_> = json["diagnostics"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|d| {
                    assert_eq!(d["severity"], "error", "{d}");
                    (
                        d["line"].as_u64().unwrap() as usize,
                        d["column"].as_u64().unwrap() as usize,
                    )
                })
                .collect();
            assert_eq!(actual, expected, "{ext} {command}");
        }
    }
}

#[test]
fn ast_full_output() {
    // --full: legacy format with id, named, nested range, hash
    let output = cargo_bin()
        .args([
            "ast",
            "--path",
            "src/main.rs",
            "--line",
            "0",
            "--col",
            "0",
            "--full",
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["language"], "rust");
    assert!(json["hash"].as_str().is_some());
    let first = &json["ast"][0];
    assert!(first["id"].as_u64().is_some());
    assert!(first["range"]["start"]["line"].is_number());
}

/// `--full` の `id` が実行をまたいで同じ値になり、pre-order の通し番号であることを固定する。
///
/// 旧実装は tree-sitter の `node.id()` (内部ポインタ値) をそのまま出していたため、
/// 同じ入力でも実行のたびに違う値になっていた。キャッシュされる JSON と
/// キャッシュ対象外の TOON とで同じ入力に別の値が出る形でも露見する。
/// 「実行ごとに変わらない」だけを見ると、たまたま同じアドレスが再利用された回に
/// 通ってしまうため、**0 から始まる連番であること**まで固定する
/// (ポインタ由来ではこの条件は満たせない)。
#[test]
fn ast_full_ids_are_deterministic_preorder_indices() {
    let run = || {
        let output = cargo_bin()
            .args([
                "ast",
                "--path",
                "src/main.rs",
                "--line",
                "0",
                "--col",
                "0",
                "--full",
                "--no-cache",
            ])
            .output()
            .expect("failed to run");
        assert!(output.status.success());
        serde_json::from_slice::<serde_json::Value>(&output.stdout).expect("invalid JSON")
    };

    fn collect_ids(value: &serde_json::Value, acc: &mut Vec<u64>) {
        match value {
            serde_json::Value::Object(map) => {
                if let Some(id) = map.get("id").and_then(|v| v.as_u64()) {
                    acc.push(id);
                }
                for v in map.values() {
                    collect_ids(v, acc);
                }
            }
            serde_json::Value::Array(items) => {
                for v in items {
                    collect_ids(v, acc);
                }
            }
            _ => {}
        }
    }

    let first = run();
    let second = run();
    assert_eq!(
        first, second,
        "同じ入力に対する --full 出力が実行ごとに違う"
    );

    let mut ids = Vec::new();
    collect_ids(&first, &mut ids);
    assert!(!ids.is_empty(), "--full なのに id が 1 つも出ていない");
    let expected: Vec<u64> = (0..ids.len() as u64).collect();
    assert_eq!(
        ids, expected,
        "id は抽出単位ごとの pre-order 通し番号であるべき"
    );
}

#[test]
fn ast_full_file() {
    let output = cargo_bin()
        .args(["ast", "--path", "src/lib.rs"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["lang"], "rust");
    assert!(!json["ast"].as_array().unwrap().is_empty());
}

#[test]
fn ast_full_location_preserves_optional_columns() {
    let repo = TestRepo::new();
    repo.write("sample.rs", "fn one() {}\nfn two() {}\nfn outside() {}\n");
    let run = |options: &[&str]| {
        let output = cargo_bin()
            .current_dir(repo.root())
            .args([
                "ast",
                "--path",
                "sample.rs",
                "--line",
                "0",
                "--full",
                "--no-cache",
                "--context",
                "0",
            ])
            .args(options)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };

    let point = run(&[]);
    assert_eq!(
        point["location"],
        serde_json::json!({"path":"sample.rs", "line":0, "column":0})
    );
    let range = run(&["--col", "3", "--end-line", "1", "--end-col", "11"]);
    assert_eq!(
        range["location"],
        serde_json::json!({"path":"sample.rs", "line":0, "column":3, "end_line":1, "end_column":11})
    );

    let lines = run(&["--end-line", "1"]);
    assert_eq!(lines["ast"].as_array().unwrap().len(), 2);
    assert_eq!(lines["ast"][1]["range"]["start"]["line"], 1);
    assert_eq!(lines["snippet"].as_str().unwrap().lines().count(), 2);
    assert_eq!(
        lines["location"],
        serde_json::json!({"path":"sample.rs", "line":0, "column":0, "end_line":1})
    );
    let start_col = run(&["--col", "3", "--end-line", "1"]);
    assert_eq!(start_col["ast"], range["ast"]);
    assert_eq!(
        start_col["location"],
        serde_json::json!({"path":"sample.rs", "line":0, "column":3, "end_line":1})
    );
    let end_col = run(&["--end-line", "1", "--end-col", "11"]);
    assert_eq!(end_col["ast"], lines["ast"]);
    assert_eq!(
        end_col["location"],
        serde_json::json!({"path":"sample.rs", "line":0, "column":0, "end_line":1, "end_column":11})
    );
}

#[test]
fn ast_batch_matches_single_file_selection() {
    let repo = TestRepo::new();
    repo.write("a.py", "def alpha(): return 1\ndef beta(): return 2\n");
    repo.write("b.py", "def gamma(): return 3\ndef zeta(): return 4\n");
    repo.write("paths.txt", "a.py\nmissing.py\nb.py\n");

    let run = |mode: &str, input: &str, options: &[&str]| {
        let output = cargo_bin()
            .current_dir(repo.root())
            .args(["ast", "--no-cache", mode, input])
            .args(options)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>()
    };

    let check = |options: &[&str]| {
        let first = run("--path", "a.py", options);
        let second = run("--path", "b.py", options);
        for (mode, input) in [
            ("--paths", "a.py,missing.py,b.py"),
            ("--paths-file", "paths.txt"),
        ] {
            let batch = run(mode, input, options);
            assert_eq!(batch.len(), 3);
            assert_eq!(batch[0], first[0], "{mode} {options:?}");
            assert_eq!(batch[1]["error"]["code"], "FILE_NOT_FOUND");
            assert_eq!(batch[2], second[0], "{mode} {options:?}");
        }
        first[0]["ast"].as_array().unwrap().clone()
    };

    let point = check(&["--line", "0", "--col", "4"]);
    assert_eq!(point.len(), 1);
    assert_eq!(point[0]["text"], "alpha");

    let range = check(&[
        "--line",
        "1",
        "--col",
        "4",
        "--end-line",
        "1",
        "--end-col",
        "10",
        "--full",
        "--context",
        "0",
    ]);
    assert_eq!(range.len(), 2);
    assert_eq!(range[0]["text"], "beta");
    assert_eq!(range[1]["kind"], "parameters");

    let entire = check(&[]);
    assert_eq!(entire.len(), 2);
    assert!(entire.iter().all(|n| n["kind"] == "function_definition"));
}

#[test]
fn ast_cache_keeps_path_separate_for_same_content() {
    let tmp = tempfile::TempDir::new().unwrap();
    let first = tmp.path().join("first.rs");
    let second = tmp.path().join("second.rs");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("cache_isolation_{}_{}", std::process::id(), nonce);
    let source = format!("fn {name}() {{}}\n");
    std::fs::write(&first, &source).unwrap();
    std::fs::write(&second, source).unwrap();

    let first_path = first.to_str().unwrap();
    let second_path = second.to_str().unwrap();
    let first_output = cargo_bin()
        .args(["ast", "--path", first_path])
        .output()
        .expect("failed to run ast for first file");
    assert!(first_output.status.success());

    let second_output = cargo_bin()
        .args(["ast", "--path", second_path])
        .output()
        .expect("failed to run ast for second file");
    assert!(second_output.status.success());

    let json: serde_json::Value =
        serde_json::from_slice(&second_output.stdout).expect("invalid JSON");
    assert_eq!(json["path"], second_path);
    assert_eq!(json["lang"], "rust");
}

#[test]
fn symbols_cache_keeps_path_and_language_separate_for_same_content() {
    let tmp = tempfile::TempDir::new().unwrap();
    let java_path = tmp.path().join("CacheIsolation.java");
    let csharp_path = tmp.path().join("CacheIsolation.cs");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("CacheIsolation{}{}", std::process::id(), nonce);
    let source = format!("class {name} {{}}\n");
    std::fs::write(&java_path, &source).unwrap();
    std::fs::write(&csharp_path, source).unwrap();

    let java_path = java_path.to_str().unwrap();
    let csharp_path = csharp_path.to_str().unwrap();
    let java_output = cargo_bin()
        .args(["symbols", "--path", java_path])
        .output()
        .expect("failed to run symbols for java file");
    assert!(java_output.status.success());

    let csharp_output = cargo_bin()
        .args(["symbols", "--path", csharp_path])
        .output()
        .expect("failed to run symbols for csharp file");
    assert!(csharp_output.status.success());

    let json: serde_json::Value =
        serde_json::from_slice(&csharp_output.stdout).expect("invalid JSON");
    assert_eq!(json["path"], csharp_path);
    assert_eq!(json["lang"], "csharp");
}

const SHEBANG_COMMANDS: &[(&str, &str)] = &[
    ("direct", "#!/bin/bash"),
    ("env", "#!/usr/bin/env sh"),
    ("nested", "#!/tmp/python-env/bin/bash"),
    ("split", "#!/usr/bin/env -S sh -e"),
    ("extension.sh", "#!/usr/bin/env python3"),
];

#[test]
fn symbols_follow_shebang_interpreters() {
    let repo = TestRepo::new();
    for &(path, line) in SHEBANG_COMMANDS {
        repo.write(path, format!("{line}\nfunction greet() {{ echo hi; }}\n"));
        let output = cargo_bin()
            .args(["symbols", "--no-cache", "--path"])
            .arg(repo.path(path))
            .output()
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(output.status.success(), "{line}: {json}");
        assert_eq!(json["lang"], "bash", "{line}: {json}");
        assert_eq!(json["symbols"][0]["name"], "greet", "{line}: {json}");
    }
}

#[test]
fn refs_follow_shebang_interpreters() {
    let repo = TestRepo::new();
    for &(path, line) in SHEBANG_COMMANDS {
        repo.write(
            path,
            format!("{line}\nfunction greet() {{ echo hi; }}\ngreet\n"),
        );
    }
    let json = repo.run_json("refs", &["--name", "greet"]);
    let refs = json["refs"].as_array().unwrap();
    for &(path, line) in SHEBANG_COMMANDS {
        for (row, kind) in [(1, "def"), (2, "ref")] {
            assert!(
                refs.iter()
                    .any(|r| r["path"] == path && r["ln"] == row && r["kind"] == kind),
                "{line}: {json}"
            );
        }
    }
}

#[test]
fn symbols_on_own_source() {
    let output = cargo_bin()
        .args(["symbols", "--path", "src/main.rs"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["lang"], "rust");
    assert!(json["path"].as_str().is_some());

    let symbols = json["symbols"].as_array().unwrap();
    assert!(!symbols.is_empty());

    // Should find the main function
    let main_fn = symbols.iter().find(|s| s["name"] == "main");
    assert!(main_fn.is_some(), "Should find main function");
    assert_eq!(main_fn.unwrap()["kind"], "fn");

    // Compact output: has ln, no range/hash
    assert!(
        main_fn.unwrap().get("ln").is_some(),
        "Compact output should have ln field"
    );
    assert!(
        main_fn.unwrap().get("range").is_none(),
        "Compact output should not have range field"
    );
    assert!(
        json.get("hash").is_none(),
        "Compact output should not have hash field"
    );
}

#[test]
fn symbols_full_output() {
    let output = cargo_bin()
        .args(["symbols", "--path", "src/main.rs", "--full"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["language"], "rust");

    // Full output: has hash and range
    assert!(
        json.get("hash").is_some(),
        "Full output should have hash field"
    );

    let symbols = json["symbols"].as_array().unwrap();
    let main_fn = symbols.iter().find(|s| s["name"] == "main").unwrap();
    assert!(
        main_fn.get("range").is_some(),
        "Full output should have range field"
    );
    assert!(
        main_fn.get("line").is_none(),
        "Full output should not have line field"
    );
}

#[test]
fn symbols_doc_flag() {
    let output = cargo_bin()
        .args(["symbols", "--path", "src/service.rs", "--doc"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");

    // Should be compact format with doc included
    assert!(
        json.get("hash").is_none(),
        "Compact+doc should not have hash"
    );

    let symbols = json["symbols"].as_array().unwrap();
    // At least one symbol should have a doc field
    let has_doc = symbols.iter().any(|s| s.get("doc").is_some());
    assert!(
        has_doc,
        "With --doc flag, documented symbols should include doc"
    );
}

/// Rust の `impl Trait for Type` 配下の同名メソッドが container 付きで区別できることを検証
/// (Issue: 2026-05-02-symbols-impl-block-duplicate.md)。
#[test]
fn symbols_rust_impl_methods_carry_container() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("types.rs"),
        "pub struct A;\npub struct B;\n\
impl Default for A {\n    fn default() -> Self { A }\n}\n\
impl Default for B {\n    fn default() -> Self { B }\n}\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args([
            "symbols",
            "--path",
            root.join("types.rs").to_str().unwrap(),
            "--no-cache",
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let symbols = json["symbols"].as_array().unwrap();
    let defaults: Vec<&serde_json::Value> = symbols
        .iter()
        .filter(|s| s["name"].as_str() == Some("default"))
        .collect();
    assert_eq!(defaults.len(), 2, "default が 2 件出るべき: {symbols:?}");
    let containers: std::collections::HashSet<&str> =
        defaults.iter().filter_map(|s| s["cn"].as_str()).collect();
    assert!(
        containers.contains("A") && containers.contains("B"),
        "default の container として A と B が両方付与されるべき: {defaults:?}"
    );
}

#[test]
fn ast_file_not_found() {
    let output = cargo_bin()
        .args(["ast", "--path", "nonexistent.rs"])
        .output()
        .expect("failed to run");
    assert!(!output.status.success());

    // Error should be JSON on stdout
    let json: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("error should be JSON");
    assert_eq!(json["error"]["code"], "FILE_NOT_FOUND");
    assert!(
        json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("nonexistent.rs")
    );
}

#[test]
fn calls_on_own_source() {
    let output = cargo_bin()
        .args(["calls", "--path", "src/main.rs"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert!(
        json.get("version").is_none(),
        "calls should not have version"
    );
    assert_eq!(json["lang"], "rust");

    let calls = json["calls"].as_array().unwrap();
    assert!(!calls.is_empty(), "Should find call groups in main.rs");

    // Compact: calls are grouped by caller
    let main_group = calls.iter().find(|c| c["caller"] == "main");
    assert!(main_group.is_some(), "main should have a call group");
    assert!(
        !main_group.unwrap()["callees"]
            .as_array()
            .unwrap()
            .is_empty(),
        "main should call other functions"
    );
}

#[test]
fn calls_with_function_filter() {
    let output = cargo_bin()
        .args(["calls", "--path", "src/main.rs", "--function", "cmd_ast"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let calls = json["calls"].as_array().unwrap();

    // Compact: all caller groups should be cmd_ast
    for call in calls {
        assert_eq!(call["caller"], "cmd_ast");
    }
}

#[test]
fn ast_rejects_empty_paths_list() {
    let output = cargo_bin()
        .args(["ast", "--paths", ","])
        .output()
        .expect("failed to run");
    assert!(!output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["error"]["code"], "INVALID_REQUEST");
    assert!(
        json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--paths")
    );
}

#[test]
fn calls_rejects_empty_paths_file() {
    use std::io::Write;

    let tmp = std::env::temp_dir().join(format!(
        "astro_sight_empty_paths_{}.txt",
        std::process::id()
    ));
    let mut f = std::fs::File::create(&tmp).unwrap();
    writeln!(f, "   ").unwrap();
    drop(f);

    let output = cargo_bin()
        .args(["calls", "--paths-file", tmp.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(!output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["error"]["code"], "INVALID_REQUEST");
    assert!(
        json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--paths-file")
    );

    let _ = std::fs::remove_file(&tmp);
}

// ---- Imports tests ----

#[test]
fn imports_on_own_source() {
    let output = cargo_bin()
        .args(["imports", "--path", "src/main.rs"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["lang"], "rust");

    let imports = json["imports"].as_array().unwrap();
    assert!(!imports.is_empty(), "Should find imports in main.rs");

    // Rust の import はすべて use 種別になる。
    for imp in imports {
        assert_eq!(imp["kind"], "use");
    }
}

#[test]
fn imports_typescript_dynamic_imports_static_sources_only() {
    let tmp = tempfile::TempDir::new().unwrap();
    let source_path = tmp.path().join("dynamic.ts");
    std::fs::write(
        &source_path,
        r#"import { value } from "./static";
const boot = import("./boot", "./ignored-dynamic");
export function outer() {
    async function inner() {
        return import(`./dep`);
    }
    return inner;
}
const skipped = import(`./${name}`);
const fake = fooimport("./fake");
// import("./commented");
"#,
    )
    .unwrap();

    let output = cargo_bin()
        .args(["imports", "--path", source_path.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let imports = json["imports"].as_array().unwrap();
    let sources: Vec<&str> = imports
        .iter()
        .map(|item| item["src"].as_str().unwrap())
        .collect();
    assert_eq!(sources, vec!["./static", "./boot", "./dep"]);
    assert!(imports.iter().all(|item| item["kind"] == "import"));
    assert_eq!(imports[1]["ln"], 1);
    assert_eq!(imports[2]["ln"], 4);
}

#[test]
fn imports_batch() {
    let output = cargo_bin()
        .args(["imports", "--paths", "src/main.rs,src/lib.rs"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.trim().lines().collect();
    assert_eq!(lines.len(), 2, "Batch should produce 2 NDJSON lines");
}

// ---- Lint tests ----

#[test]
fn lint_with_pattern_rule() {
    use std::io::Write;

    let rules = r#"- id: no-unwrap
  language: rust
  severity: warning
  message: "Avoid unwrap()"
  pattern: "unwrap"
"#;

    let tmp = std::env::temp_dir().join("astro_sight_lint_rules.yaml");
    let mut f = std::fs::File::create(&tmp).unwrap();
    f.write_all(rules.as_bytes()).unwrap();
    drop(f);

    let output = cargo_bin()
        .args([
            "lint",
            "--path",
            "src/main.rs",
            "--rules",
            tmp.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["lang"], "rust");
    let matches = json["matches"].as_array().unwrap();
    assert!(!matches.is_empty(), "Should find unwrap pattern");
    assert_eq!(matches[0]["rule_id"], "no-unwrap");

    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn lint_with_query_rule() {
    use std::io::Write;

    let rules = r#"- id: find-functions
  language: rust
  severity: info
  message: "Found a function"
  query: "(function_item name: (identifier) @fn_name)"
"#;

    let tmp = std::env::temp_dir().join("astro_sight_lint_query_rules.yaml");
    let mut f = std::fs::File::create(&tmp).unwrap();
    f.write_all(rules.as_bytes()).unwrap();
    drop(f);

    let output = cargo_bin()
        .args([
            "lint",
            "--path",
            "src/main.rs",
            "--rules",
            tmp.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["lang"], "rust");
    let matches = json["matches"].as_array().unwrap();
    assert!(!matches.is_empty(), "Should find function definitions");

    let _ = std::fs::remove_file(&tmp);
}

// ---- Phase 4: Sequence diagram tests ----

#[test]
fn sequence_on_own_source() {
    let output = cargo_bin()
        .args(["sequence", "--path", "src/main.rs"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["lang"], "rust");
    assert!(!json["participants"].as_array().unwrap().is_empty());
    assert!(
        json["diagram"]
            .as_str()
            .unwrap()
            .contains("sequenceDiagram")
    );
}

#[test]
fn sequence_with_function_filter() {
    let output = cargo_bin()
        .args(["sequence", "--path", "src/main.rs", "--function", "run"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert!(
        json["diagram"]
            .as_str()
            .unwrap()
            .contains("sequenceDiagram")
    );
}

// ---- Lint boundary tests ----

#[test]
fn lint_with_invalid_query_reports_warning() {
    use std::io::Write;

    let rules = r#"- id: bad-query
  language: rust
  severity: warning
  message: "This query is invalid"
  query: "(this_is_not_valid @x"
"#;

    let tmp = std::env::temp_dir().join("astro_sight_lint_bad_query.yaml");
    let mut f = std::fs::File::create(&tmp).unwrap();
    f.write_all(rules.as_bytes()).unwrap();
    drop(f);

    let output = cargo_bin()
        .args([
            "lint",
            "--path",
            "src/main.rs",
            "--rules",
            tmp.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    // Should succeed but include a warning about the invalid query
    let warnings = json["warnings"].as_array().unwrap();
    assert!(
        !warnings.is_empty(),
        "Should have a warning for invalid query"
    );
    assert!(warnings[0].as_str().unwrap().contains("bad-query"));

    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn lint_with_no_query_or_pattern_reports_warning() {
    use std::io::Write;

    let rules = r#"- id: empty-rule
  language: rust
  severity: info
  message: "This rule has no query or pattern"
"#;

    let tmp = std::env::temp_dir().join("astro_sight_lint_empty_rule.yaml");
    let mut f = std::fs::File::create(&tmp).unwrap();
    f.write_all(rules.as_bytes()).unwrap();
    drop(f);

    let output = cargo_bin()
        .args([
            "lint",
            "--path",
            "src/main.rs",
            "--rules",
            tmp.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let warnings = json["warnings"].as_array().unwrap();
    assert!(
        !warnings.is_empty(),
        "Should warn about rule with no query or pattern"
    );
    assert!(warnings[0].as_str().unwrap().contains("empty-rule"));

    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn symbols_dir() {
    let output = cargo_bin()
        .args(["symbols", "--dir", "src/engine/"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.trim().lines().collect();
    // src/engine/ has multiple .rs files
    assert!(
        lines.len() >= 2,
        "Should have multiple NDJSON lines for engine dir, got {}",
        lines.len()
    );

    for line in &lines {
        let json: serde_json::Value =
            serde_json::from_str(line).expect("each line should be valid JSON");
        assert!(json["symbols"].is_array() || json["error"].is_object());
    }
}

#[test]
fn symbols_dir_with_glob() {
    let output = cargo_bin()
        .args(["symbols", "--dir", "src/", "--glob", "*.rs"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.trim().lines().collect();
    assert!(!lines.is_empty(), "Should have at least one NDJSON line");
}

#[test]
fn symbols_dir_reports_generated_skips_without_breaking_streaming_formats() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("generated.rb"),
        "# @generated by a tool\ndef hidden_symbol; end\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("real.rb"), "def visible_symbol; end\n").unwrap();

    let output = cargo_bin()
        .args(["symbols", "--dir"])
        .arg(dir.path())
        .output()
        .expect("run symbols dir");
    assert!(output.status.success());
    let records: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 2, "one file plus one control record");
    assert_eq!(records[0]["path"], "real.rb");
    assert_eq!(records[1]["skipped"]["generated"], 1);
    assert_eq!(records[1]["skipped"]["paths"][0], "generated.rb");

    let toon = cargo_bin()
        .args(["--format", "toon", "symbols", "--dir"])
        .arg(dir.path())
        .output()
        .expect("run TOON symbols dir");
    assert!(toon.status.success());
    let toon = String::from_utf8(toon.stdout).unwrap();
    assert!(
        toon.starts_with("[2]:"),
        "TOON header must count the control record: {toon}"
    );
    assert!(
        toon.contains("skipped:"),
        "TOON must report skipped files: {toon}"
    );
}

#[test]
fn symbols_dir_include_generated_config_and_explicit_glob_override_filtering() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("generated.rb"),
        "# @generated by a tool\ndef hidden_symbol; end\n",
    )
    .unwrap();

    let included = cargo_bin()
        .args(["symbols", "--include-generated", "--dir"])
        .arg(dir.path())
        .output()
        .expect("run include-generated symbols");
    assert!(included.status.success());
    let records: Vec<serde_json::Value> = String::from_utf8(included.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["path"], "generated.rb");
    assert!(records[0].get("skipped").is_none());

    let explicit = cargo_bin()
        .args(["symbols", "--dir"])
        .arg(dir.path())
        .args(["--glob", "**/generated.rb"])
        .output()
        .expect("run explicit-glob symbols");
    assert!(explicit.status.success());
    let record: serde_json::Value = serde_json::from_slice(&explicit.stdout).unwrap();
    assert_eq!(record["path"], "generated.rb");

    let config = dir.path().join("config.toml");
    std::fs::write(&config, "skip_generated = false\n").unwrap();
    let configured = cargo_bin_with_explicit_config()
        .arg("--config")
        .arg(&config)
        .args(["symbols", "--dir"])
        .arg(dir.path())
        .output()
        .expect("run configured symbols");
    assert!(
        configured.status.success(),
        "configured symbols failed: stdout={} stderr={}",
        String::from_utf8_lossy(&configured.stdout),
        String::from_utf8_lossy(&configured.stderr)
    );
    let record: serde_json::Value = serde_json::from_slice(&configured.stdout).unwrap();
    assert_eq!(record["path"], "generated.rb");
}

#[test]
fn symbols_dir_all_generated_still_emits_skip_control_record() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("generated.rb"),
        "# DO NOT EDIT THIS FILE\ndef hidden_symbol; end\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["symbols", "--dir"])
        .arg(dir.path())
        .output()
        .expect("run all-generated symbols");
    assert!(output.status.success());
    let record: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(record["skipped"]["generated"], 1);
    assert_eq!(record["skipped"]["paths"][0], "generated.rb");
}

// ---- symbols 境界値テスト ----

#[test]
fn symbols_on_empty_file() {
    use std::io::Write;

    // 空のソースファイルでもエラーにならないこと
    let tmp = std::env::temp_dir().join("astro_sight_empty.rs");
    let mut f = std::fs::File::create(&tmp).unwrap();
    f.write_all(b"").unwrap();
    drop(f);

    let output = cargo_bin()
        .args(["symbols", "--path", tmp.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["lang"], "rust");
    let symbols = json["symbols"].as_array().unwrap();
    assert!(symbols.is_empty(), "空ファイルではシンボルは空であるべき");

    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn symbols_on_syntax_error_file() {
    use std::io::Write;

    // 構文エラーのあるファイルでも結果を返すこと（部分的なパースは可能）
    let tmp = std::env::temp_dir().join("astro_sight_syntax_error.rs");
    let mut f = std::fs::File::create(&tmp).unwrap();
    f.write_all(b"fn incomplete(").unwrap();
    drop(f);

    let output = cargo_bin()
        .args(["symbols", "--path", tmp.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["lang"], "rust");
    // シンボルの有無は問わないが、JSON 出力が壊れないこと
    assert!(json["symbols"].as_array().is_some());

    let _ = std::fs::remove_file(&tmp);
}

// ---- unsupported language テスト ----

#[test]
fn ast_unsupported_language() {
    use std::io::Write;

    let tmp = std::env::temp_dir().join("astro_sight_test.xyz");
    let mut f = std::fs::File::create(&tmp).unwrap();
    f.write_all(b"some content").unwrap();
    drop(f);

    let output = cargo_bin()
        .args(["ast", "--path", tmp.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(!output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["error"]["code"], "UNSUPPORTED_LANGUAGE");

    let _ = std::fs::remove_file(&tmp);
}

// ---- lint 境界値テスト: 空のルールファイル ----

#[test]
fn lint_empty_rules_file() {
    use std::io::Write;

    let tmp = std::env::temp_dir().join("astro_sight_lint_empty.yaml");
    let mut f = std::fs::File::create(&tmp).unwrap();
    f.write_all(b"").unwrap();
    drop(f);

    let output = cargo_bin()
        .args([
            "lint",
            "--path",
            "src/main.rs",
            "--rules",
            tmp.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");
    // 空のルールファイルはエラーか、マッチなしの結果を返す
    // (YAML パース結果による)
    let _ = output; // 結果の形式は実装依存だがクラッシュしないことが重要

    let _ = std::fs::remove_file(&tmp);
}

// ---- lint --rules-dir テスト ----

#[test]
fn lint_rules_dir() {
    use std::io::Write;

    let tmp_dir = std::env::temp_dir().join("astro_sight_lint_rules_dir");
    let _ = std::fs::create_dir_all(&tmp_dir);

    // ルールファイルを作成
    let rule_file = tmp_dir.join("test_rule.yaml");
    let mut f = std::fs::File::create(&rule_file).unwrap();
    f.write_all(
        b"- id: test-pattern\n  language: rust\n  pattern: main\n  severity: warning\n  message: found main\n",
    )
    .unwrap();
    drop(f);

    let output = cargo_bin()
        .args([
            "lint",
            "--path",
            "src/main.rs",
            "--rules-dir",
            tmp_dir.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    // main.rs に "main" パターンが見つかるはず
    assert!(
        !json["matches"].as_array().unwrap().is_empty(),
        "main パターンが main.rs で見つかるべき"
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn lint_rules_dir_empty() {
    let tmp_dir = std::env::temp_dir().join("astro_sight_lint_rules_dir_empty");
    let _ = std::fs::create_dir_all(&tmp_dir);

    let output = cargo_bin()
        .args([
            "lint",
            "--path",
            "src/main.rs",
            "--rules-dir",
            tmp_dir.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");
    // 空ディレクトリでもクラッシュしないこと
    assert!(output.status.success());

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

// ---- sequence バッチ処理テスト ----

#[test]
fn sequence_batch() {
    let output = cargo_bin()
        .args(["sequence", "--paths", "src/main.rs,src/service.rs"])
        .output()
        .expect("failed to run");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.trim().lines().collect();
    assert_eq!(lines.len(), 2, "2ファイル → 2行の NDJSON 出力");

    for line in &lines {
        let json: serde_json::Value =
            serde_json::from_str(line).expect("各行が有効な JSON であるべき");
        assert!(json["diagram"].as_str().is_some() || json.get("error").is_some());
    }
}

#[test]
fn symbols_cache_returns_fresh_result_after_content_change() {
    // Issue 2026-07-10-ast-symbols-cache-hash-double-read の周辺検証:
    // cache key は内容 hash 由来のため、内容変更後に古い結果を返さない。
    // (TOCTOU race そのものは決定的に再現できないため、put ガードの前提となる
    //  「解析結果と key の整合」を連続実行で確認する)
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    let file = root.join("t.rs");
    std::fs::write(&file, "pub fn first() {}\n").unwrap();

    let run = || {
        let output = cargo_bin()
            .args(["symbols", "--path", file.to_str().unwrap()])
            .output()
            .expect("failed to run");
        assert!(output.status.success());
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let out1 = run();
    assert!(out1.contains("first"), "{out1}");
    let out2 = run();
    assert!(out2.contains("first"), "cache hit でも同じ結果: {out2}");

    std::fs::write(&file, "pub fn second() {}\n").unwrap();
    let out3 = run();
    assert!(
        out3.contains("second") && !out3.contains("first"),
        "内容変更後は新しい解析結果が返る: {out3}"
    );
}

/// `typescript` のルールは `.tsx` にも `.ts` と同じ箇所に当たり、知らない言語名の
/// ルールは黙って飛ばさず `warnings` に出る (#898)。
#[test]
fn lint_typescript_rule_applies_to_tsx_and_unknown_language_warns() {
    let dir = tempfile::TempDir::new().unwrap();
    let source = r#"import { danger } from './lib';
const opts = { danger };
class A { #danger = 1; f() { return this.#danger; } }
danger();
"#;
    std::fs::write(dir.path().join("a.ts"), source).unwrap();
    std::fs::write(dir.path().join("a.tsx"), source).unwrap();
    std::fs::write(
        dir.path().join("rules.yaml"),
        r#"- id: no-danger
  language: typescript
  severity: warning
  message: found
  pattern: "danger"
- id: typo
  language: ts
  severity: warning
  message: found
  pattern: "danger"
"#,
    )
    .unwrap();

    let run = |file: &str| -> serde_json::Value {
        let output = cargo_bin()
            .current_dir(dir.path())
            .args(["lint", "--path", file, "--rules", "rules.yaml"])
            .output()
            .expect("failed to run");
        assert!(output.status.success());
        serde_json::from_slice(&output.stdout).expect("invalid JSON")
    };
    let positions = |json: &serde_json::Value| -> Vec<(u64, u64, String)> {
        json["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                assert_eq!(m["rule_id"], "no-danger", "{json}");
                (
                    m["line"].as_u64().unwrap(),
                    m["column"].as_u64().unwrap(),
                    m["matched_text"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    };

    let ts = run("a.ts");
    let tsx = run("a.tsx");
    assert_eq!(ts["lang"], "typescript");
    assert_eq!(tsx["lang"], "tsx");
    // import・省略形のプロパティ・private 名 2 つ・呼び出し
    assert_eq!(
        positions(&ts),
        vec![
            (0, 9, "danger".to_string()),
            (1, 15, "danger".to_string()),
            (2, 10, "#danger".to_string()),
            (2, 41, "#danger".to_string()),
            (3, 0, "danger".to_string()),
        ],
        "{ts}"
    );
    assert_eq!(positions(&tsx), positions(&ts), "{tsx}");

    for json in [&ts, &tsx] {
        let warnings = json["warnings"].as_array().expect("warnings");
        assert_eq!(warnings.len(), 1, "{json}");
        let warning = warnings[0].as_str().unwrap();
        assert!(
            warning.contains("'typo'") && warning.contains("unknown language 'ts'"),
            "{warning}"
        );
    }
}

#[test]
fn qualified_owner_symbols_use_the_innermost_named_type() {
    let repo = TestRepo::new();
    let mut errors = Vec::new();
    for (ext, source, method, owner) in [
        (
            "swift",
            "extension Account { func export() {} }",
            "export",
            Some("Account"),
        ),
        (
            "swift",
            "extension Shop.Rates { public func convert() {} }",
            "convert",
            Some("Rates"),
        ),
        (
            "swift",
            "extension Array<Int> { public func convert() {} }",
            "convert",
            Some("Array"),
        ),
        ("cpp", "void Buffer::flush() {}", "flush", Some("Buffer")),
        (
            "cpp",
            "void shop::Buffer<int>::drain() {}",
            "drain",
            Some("Buffer"),
        ),
        (
            "rs",
            "impl model::User { fn id(&self) {} }",
            "id",
            Some("User"),
        ),
        (
            "rs",
            "impl<T> model::User<T> { fn id(&self) {} }",
            "id",
            Some("User"),
        ),
        (
            "rb",
            "module Billing\n  def helper; end\nend",
            "helper",
            Some("Billing"),
        ),
        (
            "rb",
            "class Shop::Rates\n  def convert; end\nend",
            "convert",
            Some("Rates"),
        ),
        (
            "zig",
            "const Stack = struct { pub fn push() void {} };",
            "push",
            Some("Stack"),
        ),
        ("js", "const Expr = class { m() {} }", "m", Some("Expr")),
        (
            "ts",
            "const Expr = class Named { m() {} }",
            "m",
            Some("Named"),
        ),
        (
            "java",
            "class Flat { class In { void a() { } } }",
            "a",
            Some("In"),
        ),
        (
            "cs",
            "class Flat { class In { void a() { } } }",
            "a",
            Some("In"),
        ),
        (
            "php",
            "<?php class Outer { public function outer() { return new class { public function inner() {} }; } }",
            "inner",
            None,
        ),
        (
            "php",
            "<?php class Outer { public function outer() { return new class {}; } }",
            "outer",
            Some("Outer"),
        ),
        ("cpp", "void flush() {}", "flush", None),
    ] {
        let file = format!("owners.{ext}");
        repo.write(&file, source);
        let output = cargo_bin()
            .args(["symbols", "--no-cache", "--path"])
            .arg(repo.path(&file))
            .output()
            .unwrap();
        assert!(output.status.success());
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let symbol = json["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == method)
            .unwrap_or_else(|| panic!("{source}: {json}"));
        if symbol["cn"].as_str() != owner {
            errors.push(format!("{source}: {symbol} expected {owner:?}"));
        }
    }
    assert!(errors.is_empty(), "{errors:#?}");
}

fn assert_qualified_owner_change(
    ext: &str,
    before: &str,
    after: &str,
    call: &str,
    owner: &str,
    public: bool,
) {
    let repo = TestRepo::new();
    repo.init_git();
    let lib = format!("rates.{ext}");
    let client = format!("report.{ext}");
    repo.write(&lib, before);
    repo.write(&client, call);
    if ext == "rb" {
        repo.write("shop.rb", "module Shop\nend\n");
    }
    repo.commit_all("before");
    repo.write(&lib, after);
    let out = cargo_bin()
        .args(["impact", "--git", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    let text = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(1), "{after}: {text}");
    assert!(text.contains(&client) && text.contains("convert"), "{text}");
    if public {
        let review = repo.run_json("review", &["--git"]);
        let api = &review["api_changes"];
        for key in ["added", "removed"] {
            assert!(api[key].as_array().unwrap().is_empty(), "{api}");
        }
        assert!(
            api["modified"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["name"] == format!("{owner}.convert")),
            "{api}"
        );
    }
}

#[test]
fn qualified_owner_ruby_class_impact() {
    let before =
        "require_relative 'shop'\nclass Shop::Rates\n  def convert(value)\n    value\n  end\nend\n";
    assert_qualified_owner_change(
        "rb",
        before,
        &before.replace("value)", "value, rate)"),
        "require_relative 'rates'\nputs Shop::Rates.new.convert(1)\n",
        "Rates",
        true,
    );
}

#[test]
fn qualified_owner_swift_extension_impact() {
    for (ty, receiver, prefix) in [
        ("Shop", "Shop()", "public "),
        ("Shop.Rates", "Shop.Rates()", ""),
        ("Shop.Rates", "Shop.Rates()", "public "),
        ("Shop.Rates", "Shop.Rates", "public static "),
        ("Array<Int>", "xs", "public "),
    ] {
        let before = format!(
            "extension {ty} {{\n    {prefix}func convert(_ value: Int) -> Int {{ value }}\n}}\n"
        );
        let call = format!("func report(_ xs: Array<Int>) {{ print({receiver}.convert(1)) }}\n");
        let owner = match ty {
            "Shop" => "Shop",
            "Shop.Rates" => "Rates",
            _ => "Array",
        };
        assert_qualified_owner_change(
            "swift",
            &before,
            &before.replace("value: Int)", "value: Int, _ rate: Int)"),
            &call,
            owner,
            !prefix.is_empty(),
        );
    }
}

#[test]
fn qualified_owner_rust_impl_impact() {
    let before =
        "impl crate::model::User {\n    pub fn convert(&self, value: i32) -> i32 { value }\n}\n";
    assert_qualified_owner_change(
        "rs",
        before,
        &before.replace("value: i32)", "value: i32, rate: i32)"),
        "use crate::model::User;\nfn report(user: User) { user.convert(1); }\n",
        "User",
        true,
    );
}
