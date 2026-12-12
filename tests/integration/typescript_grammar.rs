use super::support::{TestRepo, cargo_bin};
use serde_json::Value;
use std::path::Path;

const TYPESCRIPT_TYPE_QUERY_SOURCE: &str = include_str!("../fixtures/typescript_type_query.ts");
const TSX_TYPE_QUERY_SOURCE: &str = include_str!("../fixtures/typescript_type_query.tsx");

fn typescript_cli_json(command: &str, path: &Path, args: &[&str]) -> Value {
    let output = cargo_bin()
        .arg(command)
        .arg("--path")
        .arg(path)
        .args(args)
        .output()
        .expect("failed to run astro-sight");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("invalid JSON")
}

#[test]
fn typescript_next_line_separates_identifiers_in_ts_and_tsx() {
    for extension in ["ts", "tsx"] {
        let repo = TestRepo::new();
        let name = format!("global.{extension}");
        let source = "interface\u{85}Object\u{85}{ tone: number }\nclass Box { #tone\u{85}= 1; }\n";
        repo.write(&name, source);
        for (line, col, kind, spelling) in [
            ("0", "13", "type_identifier", "Object"),
            ("1", "15", "private_property_identifier", "#tone"),
        ] {
            let ast =
                typescript_cli_json("ast", &repo.path(&name), &["--line", line, "--col", col]);
            assert_eq!(ast["ast"][0]["kind"], kind, "{ast}");
            assert_eq!(ast["ast"][0]["text"], spelling, "{ast}");
        }
    }
}

#[test]
fn typescript_next_line_in_global_object_declaration_keeps_conflicts_blocking() {
    for (global, expected_code, bucket) in [
        ("interface Object\u{85}{ tone: number }", 1, "mod"),
        ("interface Other\u{85}{ tone: number }", 0, "mod_compat"),
    ] {
        let repo = TestRepo::new();
        repo.init_git();
        repo.write("globals.d.ts", global);
        repo.write(
            "tsconfig.json",
            r#"{"compilerOptions":{"strict":true,"noEmit":true,"types":[]}}"#,
        );
        repo.write("model.ts", "export interface Entry { name: string }\n");
        repo.write(
            "reader.ts",
            "import type { Entry } from './model';\nexport const one: Entry = { name: 'a' };\n",
        );
        repo.commit_all("base");
        repo.write(
            "model.ts",
            "export interface Entry { name: string; tone?: string }\n",
        );
        let output = cargo_bin()
            .args(["review", "--git", "--hook", "--dir"])
            .arg(repo.path(""))
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(expected_code), "{report}");
        assert!(
            report["api"][bucket]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item["n"] == "Entry")),
            "{report}"
        );
    }
}

fn typescript_ast_nodes(value: &Value) -> Vec<&Value> {
    let mut nodes = Vec::new();
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        match value {
            Value::Object(map) => {
                if map.contains_key("kind") {
                    nodes.push(value);
                }
                pending.extend(map.values());
            }
            Value::Array(items) => pending.extend(items),
            _ => {}
        }
    }
    nodes
}

fn typescript_ast_field<'a>(node: &'a Value, field: &str) -> &'a Value {
    &node["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|child| child["field"] == field)
        .unwrap()["node"]
}

fn assert_typescript_cli_clean(ast: &Value, source: &str) {
    assert!(
        ast["diagnostics"]
            .as_array()
            .is_none_or(|items| items.iter().all(|item| item["severity"] != "error")),
        "有効な TypeScript の構文エラー: {}",
        ast["diagnostics"]
    );
    assert_eq!(
        ast["hash"],
        blake3::hash(source.as_bytes()).to_hex().as_str()
    );
    assert!(
        typescript_ast_nodes(&ast["ast"])
            .iter()
            .all(|node| node["kind"] != "ERROR")
    );
}

#[test]
fn typescript_cli_parses_type_only_star_exports_at_the_type_keyword() {
    let repo = TestRepo::new();
    for extension in ["ts", "tsx"] {
        let path = repo.path(format!("api.{extension}"));
        for (declaration, namespace) in [
            ("export type * from './types.js';", false),
            ("export type * as Rows from './types.js';", true),
        ] {
            repo.write(format!("api.{extension}"), declaration);
            let ast = typescript_cli_json(
                "ast",
                &path,
                &["--line", "0", "--col", "7", "--depth", "4", "--full"],
            );
            assert_typescript_cli_clean(&ast, declaration);
            let stmt = &ast["ast"][0];
            assert_eq!(stmt["kind"], "export_statement");
            assert_eq!(typescript_ast_field(stmt, "source")["kind"], "string");
            assert_eq!(
                typescript_ast_nodes(stmt)
                    .iter()
                    .any(|node| node["kind"] == "namespace_export"),
                namespace
            );
        }
    }
}

#[test]
fn typescript_template_literal_type_escape_keeps_the_breaking_api_and_consumer() {
    let source = r#"export const LABEL: `a\${x} b${string}` = `a\${x} b/old`;
"#;
    for extension in ["ts", "tsx"] {
        let repo = TestRepo::new();
        repo.init_git();
        let file = format!("values.{extension}");
        let caller = format!("use.{extension}");
        repo.write(&file, source);
        repo.write(
            &caller,
            r#"import { LABEL } from "./values";
export const old: `a\${x} b${string}` = LABEL;
"#,
        );
        repo.commit_all("initial");
        repo.write(&file, source.replace("} b", "}  b").replace("/old", "/new"));
        for staged in [false, true] {
            let mut cmd = cargo_bin();
            cmd.args(["review", "--dir"])
                .arg(repo.root())
                .args(["--git", "--hook"]);
            if staged {
                repo.stage_all();
                repo.write(&file, source);
                cmd.arg("--staged");
            }
            let output = cmd.output().unwrap();
            let hook: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(output.status.code(), Some(1), "{hook}");
            assert_eq!(hook["api"]["mod"][0]["n"], "LABEL", "{hook}");
            assert!(hook["api"]["const_value"].is_null(), "{hook}");
            let references = hook["impacts"][0]["refs"].as_array().unwrap();
            assert!(
                references.iter().any(|r| r["p"] == caller
                    && r["ln"] == 1
                    && r["s"] == serde_json::json!(["LABEL"])),
                "{hook}"
            );
        }
    }
}

#[test]
fn typescript_type_query_cli_preserves_reported_parse_and_locations() {
    for (extension, source, language) in [
        ("ts", TYPESCRIPT_TYPE_QUERY_SOURCE, "typescript"),
        ("tsx", TSX_TYPE_QUERY_SOURCE, "tsx"),
    ] {
        let repo = TestRepo::new();
        let filename = format!("query.{extension}");
        repo.write(&filename, source);
        let path = repo.path(&filename);
        let ast = typescript_cli_json("ast", &path, &["--full", "--depth", "32", "--no-cache"]);
        assert_typescript_cli_clean(&ast, source);
        assert_eq!(ast["language"], language);
        let nodes = typescript_ast_nodes(&ast["ast"]);
        let query = nodes
            .iter()
            .find(|node| node["kind"] == "type_query")
            .unwrap();
        assert_eq!(query["range"]["start"]["line"], 1);
        assert_eq!(query["range"]["start"]["column"], 38);
        assert_eq!(query["range"]["end"]["column"], 62);
        let call = nodes
            .iter()
            .find(|node| {
                node["kind"] == "call_expression"
                    && node["range"]["start"]["line"] == 1
                    && node["children"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|child| child["field"] == "type_arguments")
            })
            .unwrap();
        assert!(
            typescript_ast_nodes(typescript_ast_field(call, "function"))
                .iter()
                .any(|node| {
                    node["kind"] == "identifier"
                        && node["text"] == "importOriginal"
                        && node["range"]["start"]["column"] == 23
                })
        );
        assert_eq!(
            typescript_ast_field(call, "type_arguments")["kind"],
            "type_arguments"
        );
        assert_eq!(
            typescript_ast_field(call, "arguments")["range"]["start"]["column"],
            63
        );
        assert_eq!(call["range"]["end"]["column"], 65);
        assert_eq!(
            nodes
                .iter()
                .filter(|node| node["kind"] == "await_expression")
                .count(),
            1
        );
        assert_eq!(
            nodes
                .iter()
                .filter(|node| node["kind"] == "method_definition")
                .count(),
            2
        );
        if extension == "tsx" {
            assert_eq!(
                nodes
                    .iter()
                    .filter(|node| node["kind"] == "jsx_element")
                    .count(),
                1
            );
        }

        let symbols = typescript_cli_json("symbols", &path, &["--no-cache"]);
        for (name, line, kind) in [
            ("load", 0, "fn"),
            ("read", 6, "method"),
            ("close", 7, "method"),
        ] {
            assert!(
                symbols["symbols"].as_array().unwrap().iter().any(|symbol| {
                    symbol["name"] == name && symbol["ln"] == line && symbol["kind"] == kind
                }),
                "{symbols}"
            );
        }
        let calls = typescript_cli_json("calls", &path, &["--function", "load"]);
        // 括弧なし generic await の callee 抽出は旧文法でも未対応。
        assert!(calls["calls"].as_array().unwrap().is_empty(), "{calls}");
        let method_calls = typescript_cli_json("calls", &path, &["--function", "read"]);
        assert_eq!(method_calls["calls"][0]["callees"][0]["name"], "load");
        assert_eq!(method_calls["calls"][0]["callees"][0]["ln"], 6);
        assert_eq!(method_calls["calls"][0]["callees"][0]["col"], 18);
        let imports = typescript_cli_json("imports", &path, &[]);
        assert_eq!(imports["imports"].as_array().unwrap().len(), 1);
        assert_eq!(imports["imports"][0]["src"], "node:fs");
        assert_eq!(imports["imports"][0]["ln"], 1);
        let refs = repo.run_json("refs", &["--name", "load", "--max-results", "unlimited"]);
        let references = refs["refs"].as_array().unwrap();
        assert_eq!(references.len(), 2, "{refs}");
        for (kind, line, column) in [("def", 0, 15), ("ref", 6, 18)] {
            assert!(references.iter().any(|reference| {
                reference["path"] == filename
                    && reference["kind"] == kind
                    && reference["ln"] == line
                    && reference["col"] == column
            }));
        }
    }
}

#[test]
fn typescript_type_query_cli_preserves_unicode_and_crlf_ranges() {
    for extension in ["ts", "tsx"] {
        let source = format!(
            "// 名前🙂\r\n{}",
            TYPESCRIPT_TYPE_QUERY_SOURCE
                .replace(
                    "await importOriginal<typeof import(\"node:fs\")>()",
                    "await (/* 名前🙂 */ importOriginal<typeof import(\"node:fs\")>())"
                )
                .replace('\n', "\r\n")
        );
        let repo = TestRepo::new();
        let filename = format!("unicode.{extension}");
        repo.write(&filename, &source);
        let path = repo.path(&filename);
        let ast = typescript_cli_json("ast", &path, &["--full", "--depth", "32", "--no-cache"]);
        assert_typescript_cli_clean(&ast, &source);
        let nodes = typescript_ast_nodes(&ast["ast"]);
        let column = "  const actual = await (/* 名前🙂 */ ".len();
        assert!(nodes.iter().any(|node| {
            node["kind"] == "call_expression"
                && node["range"]["start"]["line"] == 2
                && node["range"]["start"]["column"] == column
                && node["range"]["end"]["column"]
                    == column + "importOriginal<typeof import(\"node:fs\")>()".len()
        }));
        let calls = typescript_cli_json("calls", &path, &["--function", "load"]);
        assert_eq!(calls["calls"][0]["callees"][0]["ln"], 2);
        assert_eq!(calls["calls"][0]["callees"][0]["col"], column);
        let refs = repo.run_json(
            "refs",
            &["--name", "importOriginal", "--max-results", "unlimited"],
        );
        assert!(refs["refs"].as_array().unwrap().iter().any(|reference| {
            reference["kind"] == "ref" && reference["ln"] == 2 && reference["col"] == column
        }));
    }
}

#[test]
fn typescript_type_query_cli_keeps_malformed_diagnostics_and_later_methods() {
    for (extension, source) in [
        ("ts", TYPESCRIPT_TYPE_QUERY_SOURCE),
        ("tsx", TSX_TYPE_QUERY_SOURCE),
    ] {
        let source = source.replace("typeof import(\"node:fs\")", "typeof import(@)");
        let repo = TestRepo::new();
        let filename = format!("broken.{extension}");
        repo.write(&filename, &source);
        let path = repo.path(&filename);
        let ast = typescript_cli_json("ast", &path, &["--full", "--depth", "32", "--no-cache"]);
        assert!(
            ast["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["severity"] == "error")
        );
        let symbols = typescript_cli_json("symbols", &path, &["--no-cache"]);
        for (name, line) in [("read", 6), ("close", 7)] {
            assert!(
                symbols["symbols"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|symbol| { symbol["name"] == name && symbol["ln"] == line })
            );
        }
    }
}

#[test]
fn typescript_type_query_cli_direct_and_grouped_calls_have_callees() {
    let source = "function direct() { return importOriginal<typeof import(\"node:fs\")>() }\nasync function grouped() { return await (importOriginal<typeof import(\"node:fs\")>()) }\n";
    for extension in ["ts", "tsx"] {
        let repo = TestRepo::new();
        let filename = format!("calls.{extension}");
        repo.write(&filename, source);
        let path = repo.path(&filename);
        let ast = typescript_cli_json("ast", &path, &["--full", "--depth", "32", "--no-cache"]);
        assert_typescript_cli_clean(&ast, source);
        let nodes = typescript_ast_nodes(&ast["ast"]);
        let outer_calls: Vec<_> = nodes
            .iter()
            .filter(|node| {
                node["kind"] == "call_expression"
                    && node["children"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|child| child["field"] == "type_arguments")
            })
            .collect();
        assert_eq!(outer_calls.len(), 2);
        for call in outer_calls {
            assert_eq!(typescript_ast_field(call, "function")["kind"], "identifier");
            assert_eq!(
                typescript_ast_field(call, "function")["text"],
                "importOriginal"
            );
            assert_eq!(
                typescript_ast_field(call, "type_arguments")["kind"],
                "type_arguments"
            );
        }
        let calls = typescript_cli_json("calls", &path, &[]);
        assert_eq!(calls["calls"].as_array().unwrap().len(), 2);
        for (line, caller) in [(0, "direct"), (1, "grouped")] {
            let call = calls["calls"]
                .as_array()
                .unwrap()
                .iter()
                .find(|call| call["caller"] == caller)
                .unwrap();
            let callees = call["callees"].as_array().unwrap();
            assert_eq!(callees.len(), 1);
            assert_eq!(callees[0]["name"], "importOriginal");
            assert_eq!(callees[0]["ln"], line);
            assert_eq!(
                callees[0]["col"],
                source
                    .lines()
                    .nth(line)
                    .unwrap()
                    .find("importOriginal")
                    .unwrap()
            );
        }
        let imports = typescript_cli_json("imports", &path, &[]);
        assert_eq!(imports["imports"].as_array().unwrap().len(), 2);
        assert!(
            imports["imports"]
                .as_array()
                .unwrap()
                .iter()
                .all(|import| import["src"] == "node:fs")
        );
        let refs = repo.run_json(
            "refs",
            &["--name", "importOriginal", "--max-results", "unlimited"],
        );
        assert_eq!(refs["refs"].as_array().unwrap().len(), 2);
        assert!(
            refs["refs"]
                .as_array()
                .unwrap()
                .iter()
                .all(|reference| reference["kind"] == "ref")
        );
    }
}

#[test]
fn typescript_await_and_tagged_template_cli_no_regression_vs_baseline() {
    let source = "async function bare() { return await call<Item>(); }\nasync function grouped() { return await (call<Item>()); }\nconst tagged = tag<Item>`value`;\n";
    for (extension, language) in [("ts", "typescript"), ("tsx", "tsx")] {
        let repo = TestRepo::new();
        let filename = format!("baseline.{extension}");
        repo.write(&filename, source);
        let path = repo.path(&filename);
        let ast = typescript_cli_json("ast", &path, &["--full", "--depth", "32", "--no-cache"]);
        assert_typescript_cli_clean(&ast, source);
        let calls = typescript_cli_json("calls", &path, &[]);
        assert_eq!(
            calls,
            serde_json::json!({
                "lang": language,
                "calls": [{"caller": "grouped", "range": [1, 0, 1, 57],
                    "callees": [{"name": "call", "ln": 1, "col": 41}]}]
            })
        );
    }
}

#[test]
fn typescript_import_type_arguments_cli_preserves_types_and_later_references() {
    let source = "declare const thing: import('./box.js').Box<string>;\nexport default thing;\nexport function read(value: import('./box.js').Box<string>): string { return value.value; }\nexport function caller(): string { return read(thing); }\n";
    for extension in ["ts", "tsx"] {
        let repo = TestRepo::new();
        let filename = format!("import_type.{extension}");
        repo.write(&filename, source);
        let path = repo.path(&filename);
        let ast = typescript_cli_json("ast", &path, &["--full", "--depth", "32", "--no-cache"]);
        assert_typescript_cli_clean(&ast, source);
        let nodes = typescript_ast_nodes(&ast["ast"]);
        let generics: Vec<_> = nodes
            .iter()
            .filter(|node| node["kind"] == "generic_type")
            .collect();
        assert_eq!(generics.len(), 2);
        for generic in generics {
            assert_eq!(
                typescript_ast_field(generic, "name")["kind"],
                "member_expression"
            );
            let arguments = typescript_ast_field(generic, "type_arguments");
            assert_eq!(arguments["kind"], "type_arguments");
            assert_eq!(arguments["children"][0]["node"]["kind"], "predefined_type");
        }
        let symbols = typescript_cli_json("symbols", &path, &["--no-cache"]);
        assert!(
            symbols["diagnostics"]
                .as_array()
                .is_none_or(|items| items.is_empty())
        );
        for (name, line) in [("read", 2), ("caller", 3)] {
            assert!(
                symbols["symbols"].as_array().unwrap().iter().any(|symbol| {
                    symbol["name"] == name && symbol["ln"] == line && symbol["kind"] == "fn"
                }),
                "{symbols}"
            );
        }
        let calls = typescript_cli_json("calls", &path, &["--function", "caller"]);
        assert_eq!(calls["calls"][0]["callees"][0]["name"], "read");
        assert_eq!(calls["calls"][0]["callees"][0]["ln"], 3);
        assert_eq!(
            calls["calls"][0]["callees"][0]["col"],
            source.lines().nth(3).unwrap().find("read").unwrap()
        );
        let imports = typescript_cli_json("imports", &path, &[]);
        assert_eq!(imports["imports"].as_array().unwrap().len(), 2);
        assert!(
            imports["imports"]
                .as_array()
                .unwrap()
                .iter()
                .all(|import| import["src"] == "./box.js")
        );
        let type_refs = repo.run_json("refs", &["--name", "Box", "--max-results", "unlimited"]);
        assert_eq!(type_refs["refs"].as_array().unwrap().len(), 2);
        for line in [0, 2] {
            assert!(
                imports["imports"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|import| import["ln"] == line)
            );
            assert!(
                type_refs["refs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|reference| {
                        reference["path"] == filename
                            && reference["kind"] == "ref"
                            && reference["ln"] == line
                            && reference["col"]
                                == source.lines().nth(line).unwrap().find("Box").unwrap()
                    }),
                "{type_refs}"
            );
        }
        let refs = repo.run_json("refs", &["--name", "read", "--max-results", "unlimited"]);
        assert_eq!(refs["refs"].as_array().unwrap().len(), 2);
        for (kind, line) in [("def", 2), ("ref", 3)] {
            assert!(
                refs["refs"].as_array().unwrap().iter().any(|reference| {
                    reference["path"] == filename
                        && reference["kind"] == kind
                        && reference["ln"] == line
                }),
                "{refs}"
            );
        }
    }
}

#[test]
fn typescript_import_type_arguments_cli_keeps_malformed_diagnostics() {
    for extension in ["ts", "tsx"] {
        for imported in [
            "import('./box.js').Box<@>",
            "import('./box.js').Box<string, @>",
            "import(@).Box<string>",
        ] {
            let source =
                format!("declare const thing: {imported};\nexport function later() {{}}\n");
            let repo = TestRepo::new();
            let filename = format!("broken_import_type.{extension}");
            repo.write(&filename, source);
            let path = repo.path(&filename);
            for command in ["ast", "symbols"] {
                let output = typescript_cli_json(command, &path, &["--no-cache"]);
                assert!(
                    output["diagnostics"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|item| item["severity"] == "error"),
                    "{output}"
                );
                if command == "symbols" {
                    assert!(
                        output["symbols"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|symbol| { symbol["name"] == "later" && symbol["ln"] == 1 }),
                        "{output}"
                    );
                }
            }
        }
    }
}

#[test]
fn typescript_import_type_array_does_not_block_optional_interface_addition() {
    for extension in ["ts", "tsx"] {
        let target = format!("shapes.{extension}");
        let old = r#"export interface Item {
  levels: import("./level").Level[];
}
export interface Change {
  oldPath: string;
  newPath: string;
}
export const existing: Change = { oldPath: "a", newPath: "b" };
"#;
        for (property, usage, compatible) in [
            ("newFile?: boolean", "", true),
            ("newFile: boolean", "", false),
            (
                "newFile?: boolean",
                "export const keys: Record<keyof import('./shapes').Change, number> = {oldPath: 1, newPath: 1};",
                false,
            ),
        ] {
            let repo = TestRepo::new();
            repo.write("level.ts", "export type Level = 'high' | 'low';\n");
            let base = format!("{old}{usage}\n");
            repo.write(&target, &base);
            repo.init_git();
            repo.commit_all("initial");
            let new = base.replace(
                "  newPath: string;",
                &format!("  newPath: string;\n  {property};"),
            );
            repo.write(&target, &new);
            let output = cargo_bin()
                .args(["review", "--git", "--hook", "--dir"])
                .arg(repo.root())
                .output()
                .unwrap();
            let hook: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(output.status.success(), compatible, "{extension}: {hook}");
            let bucket = if compatible { "mod_compat" } else { "mod" };
            assert!(
                hook["api"][bucket]
                    .as_array()
                    .is_some_and(|changes| changes.iter().any(|change| change["n"] == "Change")),
                "{extension}: {hook}"
            );
        }
    }
}

#[test]
fn typescript_generic_tagged_template_keeps_optional_parameter_compatibility() {
    for extension in ["ts", "tsx"] {
        for case in [
            "optional",
            "default",
            "required",
            "changed type",
            "broken body",
        ] {
            let repo = TestRepo::new();
            repo.create_dir_all("src");
            let target = format!("src/lock.{extension}");
            repo.write(format!("src/db.{extension}"), "export const db = { async query<T>(_strings: TemplateStringsArray, ..._values: unknown[]): Promise<T> { return [] as T; } };\n");
            repo.write(format!("src/job.{extension}"), "import { withLock } from './lock';\nexport const job = () => withLock(async () => 1);\n");
            let body = "const rows = await db.query<{ name: string }[]>`SELECT name FROM locks`;\nif (rows.length > 0) throw new Error('busy');\nreturn fn();\n";
            let old = format!(
                "import {{ db }} from './db';\nexport async function withLock<T>(fn: () => Promise<T>): Promise<T> {{\n{body}}}\n"
            );
            repo.write(&target, old);
            repo.init_git();
            repo.commit_all("initial");
            let params = match case {
                "optional" | "broken body" => "fn: () => Promise<T>, options?: { label?: string }",
                "default" => "fn: () => Promise<T>, options: { label?: string } = {}",
                "required" => "fn: () => Promise<T>, options: { label?: string }",
                _ => "fn: (value: number) => Promise<T>, options?: { label?: string }",
            };
            let body = if case == "broken body" {
                body.replace("<{ name: string }[]>", "<@>")
            } else {
                body.to_owned()
            };
            let new = format!(
                "import {{ db }} from './db';\nexport async function withLock<T>(\n{params},\n): Promise<T> {{\nvoid options;\n{body}}}\n"
            );
            repo.write(&target, &new);
            let ast = typescript_cli_json(
                "ast",
                &repo.path(&target),
                &["--full", "--depth", "32", "--no-cache"],
            );
            if case != "broken body" {
                assert_typescript_cli_clean(&ast, &new);
            }
            let compatible = matches!(case, "optional" | "default");
            for staged in [false, true] {
                if staged {
                    repo.stage_all();
                }
                let mut args = vec!["--git"];
                if staged {
                    args.push("--staged");
                }
                let review = repo.run_json("review", &args);
                assert_eq!(
                    review["api_changes"]["compatible_modified"]
                        .as_array()
                        .is_some_and(|changes| changes
                            .iter()
                            .any(|change| change["name"] == "withLock"
                                && change["reason"] == "trailing_optional_params")),
                    compatible,
                    "{extension} {case} {staged}: {review}"
                );
                let output = cargo_bin()
                    .args(["review", "--dir"])
                    .arg(repo.root())
                    .args(&args)
                    .arg("--hook")
                    .output()
                    .unwrap();
                let hook: Value = serde_json::from_slice(&output.stderr).unwrap();
                assert_eq!(
                    output.status.success(),
                    compatible,
                    "{extension} {case} {staged}: {hook}"
                );
                assert_eq!(
                    hook["api"]["mod_compat"]
                        .as_array()
                        .is_some_and(|changes| changes
                            .iter()
                            .any(|change| change["n"] == "withLock")),
                    compatible,
                    "{hook}"
                );
            }
        }
    }
}
