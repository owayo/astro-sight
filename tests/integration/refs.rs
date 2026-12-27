//! refs サブコマンド (参照検索) の統合テスト。

#[test]
fn refs_mixed_objective_c_reports_only_potentially_matching_sources() {
    let repo = TestRepo::new();
    repo.write(
        "A.m",
        "static const char *MyPrefKey = \"key\"; void useIt() { consume(MyPrefKey); }\n",
    );
    repo.write("B.m", "void unrelated() {}\n");
    repo.write("C.MM", "void useIt() { consume(OtherKey); }\n");
    repo.write("README.md", "MyPrefKey OtherKey\n");
    repo.write("Other.swift", "func other() -> Int { return 1 }\n");
    let miss = repo.run_json("refs", &["--name", "MyPrefKey"]);
    assert_eq!(miss["refs"], serde_json::json!([]));
    assert_eq!(declared_unanalyzable(&miss), vec![("m".into(), 1)]);
    assert_eq!(
        miss["truncations"][0]["detail"]["examples"],
        serde_json::json!(["A.m"])
    );
    let absent = repo.run_json("refs", &["--name", "AbsentKey", "--max-results", "1"]);
    assert!(absent.get("truncations").is_none(), "{absent}");
    repo.write(
        "Other.swift",
        "let MyPrefKey = 1\nfunc other() -> Int { return MyPrefKey }\n",
    );
    let hit = repo.run_json("refs", &["--name", "MyPrefKey", "--max-results", "1"]);
    assert_eq!(hit["refs"].as_array().unwrap().len(), 1);
    assert_eq!(declared_unanalyzable(&hit), vec![("m".into(), 1)]);
    assert_eq!(hit["result_summary"]["complete_input"], false);
    let scoped = repo.run_json("refs", &["--name", "MyPrefKey", "--glob", "*.swift"]);
    assert!(scoped.get("truncations").is_none(), "{scoped}");
    repo.write("Other.swift", "let MyPrefKey = 1\nlet OtherKey = 2\nfunc other() -> Int { return MyPrefKey + OtherKey }\n");
    let output = cargo_bin()
        .args([
            "refs",
            "--names",
            "MyPrefKey,OtherKey",
            "--max-results",
            "1",
            "--dir",
        ])
        .arg(repo.root())
        .output()
        .unwrap();
    assert!(output.status.success());
    let records: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        declared_unanalyzable(&records[0]),
        vec![("m".into(), 1), ("mm".into(), 1)]
    );
    assert!(records[1].get("truncations").is_none());
    assert_eq!(records[1]["result_summary"]["complete_input"], false);
    let output = cargo_bin()
        .args(["refs", "--name", "AbsentKey", "--glob", "*.m", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let error: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(error["error"]["code"], "UNSUPPORTED_LANGUAGE");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("2 file(s) matched"),
        "{error}"
    );
}

#[test]
fn refs_swift_declarations_are_definitions_without_reclassifying_uses() {
    let repo = TestRepo::new();
    repo.write(
        "sample.swift",
        include_str!("../fixtures/swift_declaration_refs.swift"),
    );

    let declarations = [
        ("required", &[1, 19][..]),
        ("draw", &[2, 20]),
        ("Pixels", &[5]),
        ("draft", &[8]),
        ("final", &[8]),
        ("maxRetries", &[12]),
        ("scale", &[13]),
        ("computedScale", &[14]),
        ("sharedScale", &[15]),
        ("total", &[16]),
        ("label", &[17]),
        ("cached", &[18]),
        ("globalScale", &[23]),
        ("first", &[24]),
        ("second", &[24]),
        ("left", &[25]),
        ("right", &[25]),
        ("labeledLeft", &[26]),
        ("labeledRight", &[26]),
        ("local", &[29]),
        ("mutable", &[30]),
    ];
    for (name, expected_lines) in declarations {
        let output = repo.run_json("refs", &["--name", name]);
        let refs = output["refs"].as_array().unwrap();
        let mut actual_lines: Vec<_> = refs
            .iter()
            .filter(|reference| reference["kind"] == "def")
            .map(|reference| reference["ln"].as_u64().unwrap())
            .collect();
        actual_lines.sort_unstable();
        assert_eq!(actual_lines, expected_lines, "{name}: {output}");
    }

    for (name, expected_refs) in [
        ("label", 0),
        ("maxRetries", 1),
        ("draft", 1),
        ("draw", 1),
        ("Pixels", 1),
        ("mutable", 2),
        ("x", 2),
        ("y", 2),
    ] {
        let output = repo.run_json("refs", &["--name", name]);
        let actual = output["refs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|reference| reference["kind"] == "ref")
            .count();
        assert_eq!(actual, expected_refs, "{name}: {output}");
    }
    let int_refs = repo.run_json("refs", &["--name", "Int"]);
    assert!(
        int_refs["refs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|reference| reference["kind"] == "ref"),
        "型注釈と typealias の右辺は参照: {int_refs}"
    );

    let batch = cargo_bin()
        .args(["refs", "--names", "draw,label,draft,x", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert!(batch.status.success());
    for (row, name) in String::from_utf8(batch.stdout)
        .unwrap()
        .lines()
        .zip(["draw", "label", "draft", "x"])
    {
        let parsed: serde_json::Value = serde_json::from_str(row).unwrap();
        assert_eq!(parsed, repo.run_json("refs", &["--name", name]));
    }

    let dead = repo.run_json("dead-code", &[]);
    assert!(
        dead["dead_symbols"].as_array().unwrap().is_empty(),
        "protocol 要件と実装は呼び出しがなくても未使用と断定しない: {dead}"
    );
}

#[test]
fn refs_python_lambda_binding_has_definition_and_real_use() {
    let repo = TestRepo::new();
    repo.write("sample.py", "normalize = lambda text: text.strip()\nprint(normalize(' A '))\nplain = 42\nfor item in [1]:\n    conditional = lambda text: text\ndef outer():\n    local = lambda text: text\n    return local('x')\n_private = lambda text: text\nchain = another = lambda text: text\n");
    repo.write("surface.py", "__all__ = ['listed']\nlisted: object = lambda text: text\nunlisted = lambda text: text\nclass Handler:\n    member = lambda self, text: text\n");
    let output = repo.run_json("refs", &["--name", "normalize"]);
    let refs = output["refs"].as_array().unwrap();
    assert_eq!(refs.len(), 2, "{output}");
    assert_eq!(refs[0]["kind"], "def", "{output}");
    assert_eq!(refs[1]["kind"], "ref", "{output}");
    let output = cargo_bin()
        .args(["symbols", "--path"])
        .arg(repo.path("sample.py"))
        .output()
        .unwrap();
    assert!(output.status.success());
    let symbols: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    for name in ["normalize", "conditional", "local", "_private"] {
        assert!(
            symbols["symbols"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["name"] == name && s["kind"] == "fn"),
            "{symbols}"
        );
    }
    assert!(
        symbols["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "plain" && s["kind"] == "var"),
        "直下の通常の代入は変数として一覧に出す: {symbols}"
    );
    for name in ["plain", "chain", "another"] {
        assert!(
            !symbols["symbols"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["name"] == name && s["kind"] == "fn"),
            "単純な lambda 束縛以外は新たに callable と扱わない: {symbols}"
        );
    }
    let dead = repo.run_json("dead-code", &[]);
    let names: Vec<_> = dead["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"conditional"),
        "未使用のモジュール束縛は候補に残る: {dead}"
    );
    assert!(
        !names.contains(&"local") && !names.contains(&"_private") && !names.contains(&"normalize"),
        "ローカル・private・使用中を未使用扱いしない: {dead}"
    );
    assert!(
        names.contains(&"listed")
            && names.contains(&"Handler.member")
            && !names.contains(&"unlisted"),
        "モジュールの __all__ は class メンバーを除外しない: {dead}"
    );
}

#[allow(unused_imports)]
use super::support::*;
#[allow(unused_imports)]
use std::process::{Command, Stdio};

#[test]
fn refs_bash_variables_are_occurrences_in_single_and_batch_search() {
    let repo = TestRepo::new();
    repo.write(
        "sample.sh",
        "foo() { :; }\nfoo=1\nfoo+=2\nscope() { local foo; }\nexport foo\ndeclare -i foo\nreadonly foo\necho \"$foo\" \"${foo:-fallback}\" \"'$foo'\"\necho '$foo'\n# $foo\n",
    );
    repo.write(
        "sample.php",
        "<?php function php_name() {} $php_name = 1; echo $php_name;\n",
    );
    let single = repo.run_json("refs", &["--name", "foo"]);
    let refs = single["refs"].as_array().unwrap();
    let shell: Vec<_> = refs.iter().filter(|r| r["path"] == "sample.sh").collect();
    assert_eq!(shell.len(), 10, "{single}");
    let defs: Vec<_> = shell
        .iter()
        .filter(|r| r["kind"] == "def")
        .map(|r| r["ln"].as_u64().unwrap())
        .collect();
    assert_eq!(defs, vec![0, 1, 2, 3, 4, 5, 6], "{single}");
    assert_eq!(
        shell
            .iter()
            .filter(|r| r["kind"] == "ref" && r["ln"] == 7)
            .count(),
        3,
        "{single}"
    );
    let php = repo.run_json("refs", &["--name", "php_name"]);
    assert_eq!(
        php["refs"].as_array().unwrap().len(),
        3,
        "PHP の既存結果を維持する: {php}"
    );
    let output = cargo_bin()
        .args(["refs", "--names", "foo,missing_name", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert!(output.status.success());
    let rows: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows[0], single);
    assert!(rows[1]["refs"].as_array().unwrap().is_empty());
    // Session も CLI と同じ変数の出現を返す。
    {
        use std::io::Write;
        let mut child = cargo_bin()
            .arg("session")
            .env("ASTRO_SIGHT_WORKSPACE", repo.root())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let request = serde_json::json!({"command":"refs", "name":"foo", "dir":"."});
        writeln!(child.stdin.as_mut().unwrap(), "{request}").unwrap();
        drop(child.stdin.take());
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let session: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(session, single);
    }
    let variables = TestRepo::new();
    variables.write("sample.sh", "foo() { :; }\nfoo=1\necho \"$foo\"\n");
    let dead = variables.run_json("dead-code", &[]);
    assert!(
        dead["dead_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "foo"),
        "変数だけでは同名関数は live にならない: {dead}"
    );
}

#[test]
fn refs_bash_overridden_declaration_commands_keep_function_calls_live() {
    let repo = TestRepo::new();
    repo.write("functions.sh", "foo() { :; }\n");
    repo.write("commands.sh", "local() { \"$@\"; }\nlocal foo\n");
    repo.init_git();
    repo.commit_all("initial");
    let dead = repo.run_json("dead-code", &[]);
    assert!(
        !dead["dead_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "foo"),
        "上書き関数の引数は本物の呼び出しになり得る: {dead}"
    );
    repo.write("functions.sh", "# removed\n");
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    for commands in [
        "builtin() { shift; \"$@\"; }\nbuiltin local foo\n",
        "command() { shift; \"$@\"; }\ncommand local foo\n",
        "local foo\n",
    ] {
        repo.write("functions.sh", "foo() { :; }\nlocal() { \"$@\"; }\n");
        repo.write("commands.sh", commands);
        let dead = repo.run_json("dead-code", &[]);
        assert!(
            !dead["dead_symbols"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["name"] == "foo"),
            "別ファイルや前置コマンドの上書きも保守的に保持する: {commands}: {dead}"
        );
    }
}

#[test]
fn refs_bash_variable_occurrences_do_not_keep_removed_functions_blocking() {
    let repo = TestRepo::new();
    repo.write("functions.sh", "foo() { :; }\n");
    repo.write("variables.sh", "foo=1\necho \"${foo}\"\n");
    repo.init_git();
    repo.commit_all("initial");
    repo.write("functions.sh", "# removed\n");
    let refs = repo.run_json("refs", &["--name", "foo"]);
    assert_eq!(refs["refs"].as_array().unwrap().len(), 2, "{refs}");
    let hook = || {
        cargo_bin()
            .args(["review", "--git", "--hook", "--dir"])
            .arg(repo.root())
            .output()
            .unwrap()
    };
    let output = hook();
    assert!(
        output.status.success(),
        "変数は削除した関数の参照ではない: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    repo.write("variables.sh", "foo=1\necho \"${foo}\"\nfoo\n");
    let output = hook();
    assert_eq!(
        output.status.code(),
        Some(1),
        "関数呼び出しが残れば blocking を維持する"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("foo"));
}

#[test]
fn refs_finds_symbol() {
    let output = cargo_bin()
        .args(["refs", "--name", "AstgenResponse", "--dir", "src/"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert!(
        json.get("version").is_none(),
        "refs should not have version"
    );
    assert_eq!(json["symbol"], "AstgenResponse");

    let refs = json["refs"].as_array().unwrap();
    assert!(
        refs.len() >= 2,
        "Should find AstgenResponse in multiple files"
    );

    // Should have at least one definition
    let defs: Vec<_> = refs.iter().filter(|r| r["kind"] == "def").collect();
    assert!(!defs.is_empty(), "Should find definition of AstgenResponse");
}

/// JS/TS の object literal shorthand (`{ handler }`) を参照として数え、
/// destructuring の shorthand (`const { picked } = ...`) は数えないことを固定する。
///
/// 旧実装は `shorthand_property_identifier` を identifier として扱わなかったため、
/// レジストリ / DI / `module.exports = { a, b }` のような JS/TS で最も一般的な参照形が
/// 1 件も数えられず、**使われている関数が dead-code に出ていた**。
/// 束縛側 (`shorthand_property_identifier_pattern`) を数えてしまう逆方向の事故を防ぐため、
/// 「shorthand が ref になる」ことと「束縛が ref にならない」ことを同じテストで固定する。
#[test]
fn refs_counts_object_shorthand_value_but_not_destructuring_binding() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("registry.ts"),
        "export function handler() { return 1; }\n\
         export const registry = { handler };\n\
         function source() { return { picked: 1 }; }\n\
         const { picked } = source();\n\
         export const out = picked;\n",
    )
    .expect("write fixture");
    let dir_arg = dir.path().to_str().expect("utf-8 path");

    let refs_of = |name: &str| -> Vec<serde_json::Value> {
        let output = cargo_bin()
            .args(["refs", "--name", name, "--dir", dir_arg])
            .output()
            .expect("failed to run");
        assert!(output.status.success());
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
        json["refs"].as_array().cloned().unwrap_or_default()
    };

    // `{ handler }` は値の読み出しなので ref として数える
    let handler = refs_of("handler");
    assert!(
        handler.iter().any(|r| r["kind"] == "ref" && r["ln"] == 1),
        "object shorthand `{{ handler }}` should be counted as a reference: {handler:?}"
    );

    // `const { picked } = ...` は束縛なので ref にしない (数えると dead-code が fail-open する)。
    // 変数宣言の束縛位置なので def として出す (定義位置を refs で辿れるようにする)。
    let picked = refs_of("picked");
    assert!(
        !picked.iter().any(|r| r["ln"] == 3 && r["kind"] == "ref"),
        "destructuring binding should not be counted as a reference: {picked:?}"
    );
    assert!(
        picked.iter().any(|r| r["ln"] == 3 && r["kind"] == "def"),
        "destructuring binding in a variable declaration should be reported as a definition: {picked:?}"
    );

    // shorthand で参照されている関数が dead に出ないこと (本来の症状)
    let output = cargo_bin()
        .args(["dead-code", "--dir", dir_arg])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead: Vec<&str> = json["dead_symbols"]
        .as_array()
        .map(|a| a.iter().filter_map(|s| s["name"].as_str()).collect())
        .unwrap_or_default();
    assert!(
        !dead.contains(&"handler"),
        "`handler` is referenced via object shorthand and must not be dead: {dead:?}"
    );
}

/// JS/TS の private 名 (`#load`) を `refs --name '#load'` で辿れることを固定する。
///
/// 旧実装は `private_property_identifier` を識別子として扱わなかったため、定義
/// (`#load() {}`) も呼び出し (`this.#load()`) もあるのに 0 件を返していた。
/// 0 件の AST 検索は「参照なし」として扱う運用なので、最悪方向の誤りになる。
///
/// **対照ケースを内蔵する**: `#load` と公開名 `load` は JS では別の名前。
/// `refs --name load` が `#load` の行を拾わないこと、単一検索と `--names` の結果が
/// 一致することも同じテストで確かめる。
#[test]
fn refs_finds_js_private_names_without_conflating_public_names() {
    let dir = tempfile::tempdir().expect("tempdir");
    let class_body = "export class Svc {\n\
                      \x20 #count = 0;\n\
                      \x20 #load() {\n\
                      \x20   return 1;\n\
                      \x20 }\n\
                      \x20 load() {\n\
                      \x20   return 2;\n\
                      \x20 }\n\
                      \x20 run(other) {\n\
                      \x20   return this.#load() + this.#count + (#count in other ? 1 : 0);\n\
                      \x20 }\n\
                      }\n";
    std::fs::write(dir.path().join("svc.ts"), class_body).expect("write ts fixture");
    std::fs::write(dir.path().join("svc.js"), class_body).expect("write js fixture");
    let dir_arg = dir.path().to_str().expect("utf-8 path");

    let run_refs = |args: &[&str]| -> Vec<serde_json::Value> {
        let output = cargo_bin()
            .args(["refs"])
            .args(args)
            .args(["--dir", dir_arg])
            .output()
            .expect("failed to run");
        assert!(
            output.status.success(),
            "refs failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("invalid JSON"))
            .collect()
    };
    let hits = |result: &serde_json::Value| -> Vec<(String, u64, String)> {
        let mut out: Vec<(String, u64, String)> = result["refs"]
            .as_array()
            .map(|refs| {
                refs.iter()
                    .map(|r| {
                        (
                            r["path"].as_str().unwrap_or_default().to_string(),
                            r["ln"].as_u64().unwrap_or_default(),
                            r["kind"].as_str().unwrap_or_default().to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.sort();
        out
    };

    let private = run_refs(&["--name", "#load"]);
    let private_hits = hits(&private[0]);
    for file in ["svc.ts", "svc.js"] {
        // 定義 (`#load() {`) は def、`this.#load()` は ref
        assert!(
            private_hits.contains(&(file.to_string(), 2, "def".to_string())),
            "{file}: `#load()` should be the definition: {private_hits:?}"
        );
        assert!(
            private_hits.contains(&(file.to_string(), 9, "ref".to_string())),
            "{file}: `this.#load()` should be a reference: {private_hits:?}"
        );
    }

    // private フィールドの `#count in other` (brand check) も参照として拾う
    let count_hits = hits(&run_refs(&["--name", "#count"])[0]);
    assert!(
        count_hits
            .iter()
            .filter(|(file, line, _)| file == "svc.ts" && *line == 9)
            .count()
            >= 2,
        "`this.#count` and `#count in other` should both be references: {count_hits:?}"
    );

    // 対照: 公開名 `load` は private 名 `#load` の行を拾わない
    let public_hits = hits(&run_refs(&["--name", "load"])[0]);
    assert_eq!(
        public_hits,
        vec![
            ("svc.js".to_string(), 5, "def".to_string()),
            ("svc.ts".to_string(), 5, "def".to_string()),
        ],
        "public `load` must not match `#load`: {public_hits:?}"
    );

    // 単一検索と `--names` のバッチ検索が同じ結果を返す
    let batch = run_refs(&["--names", "#load,load"]);
    let batch_private = batch
        .iter()
        .find(|r| r["symbol"] == "#load")
        .expect("batch result for #load");
    let batch_public = batch
        .iter()
        .find(|r| r["symbol"] == "load")
        .expect("batch result for load");
    assert_eq!(hits(batch_private), private_hits);
    assert_eq!(hits(batch_public), public_hits);
}

/// TS の computed member 名 `class A { [SOME_KEY]() {} }` は定数への**参照**であって
/// 定義ではないことを固定する。
///
/// 旧実装は「grandparent が定義ノードで、その name フィールドが parent と同一なら def」
/// という判定 (分割代入パターン向け) を持っており、method_definition の name フィールドが
/// `computed_property_name` になる TS でこの条件に該当してしまっていた。結果として
/// 同一ファイル内で使われている定数が dead-code に出ていた。
///
/// **対照ケースを内蔵する**: 通常のメソッド名 (`plain()`) は従来どおり def のまま。
/// これが無いと「computed を ref にする」修正が通常のメソッド定義まで ref に落とす
/// 逆方向の事故 (定義が 1 つも無くなる) を検出できない。
#[test]
fn refs_treats_computed_member_name_as_reference_not_definition() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("keys.ts"),
        "export const SOME_KEY = \"s\";\n\
         export class A {\n\
         \x20 [SOME_KEY]() { return 1; }\n\
         \x20 plain() { return 2; }\n\
         }\n",
    )
    .expect("write fixture");
    let dir_arg = dir.path().to_str().expect("utf-8 path");

    let refs_of = |name: &str| -> Vec<serde_json::Value> {
        let output = cargo_bin()
            .args(["refs", "--name", name, "--dir", dir_arg])
            .output()
            .expect("failed to run");
        assert!(output.status.success());
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
        json["refs"].as_array().cloned().unwrap_or_default()
    };

    let some_key = refs_of("SOME_KEY");
    let computed = some_key
        .iter()
        .find(|r| r["ln"] == 2)
        .unwrap_or_else(|| panic!("computed member name not found in refs: {some_key:?}"));
    assert_eq!(
        computed["kind"], "ref",
        "`[SOME_KEY]()` reads the constant, so it is a reference: {some_key:?}"
    );

    // 対照: 通常のメソッド名は定義のまま
    let plain = refs_of("plain");
    assert!(
        plain.iter().any(|r| r["kind"] == "def"),
        "a normal method name must stay a definition: {plain:?}"
    );

    let output = cargo_bin()
        .args(["dead-code", "--dir", dir_arg])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead: Vec<&str> = json["dead_symbols"]
        .as_array()
        .map(|a| a.iter().filter_map(|s| s["name"].as_str()).collect())
        .unwrap_or_default();
    assert!(
        !dead.contains(&"SOME_KEY"),
        "`SOME_KEY` is used as a computed member name and must not be dead: {dead:?}"
    );
}

#[test]
fn refs_with_glob_filter() {
    let output = cargo_bin()
        .args([
            "refs",
            "--name",
            "AstgenResponse",
            "--dir",
            "src/",
            "--glob",
            "**/*.rs",
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let refs = json["refs"].as_array().unwrap();
    assert!(!refs.is_empty());
}

#[test]
fn refs_reports_generated_skips_and_supports_opt_in_and_explicit_glob() {
    let dir = tempfile::TempDir::new().unwrap();
    let generated = dir.path().join("generated.rb");
    std::fs::write(
        &generated,
        "# @generated by a tool\ndef generated_needle; end\ngenerated_needle\n",
    )
    .unwrap();

    let run = |extra: &[&str]| {
        let mut command = cargo_bin();
        command.args(["refs", "--name", "generated_needle", "--dir"]);
        command.arg(dir.path());
        command.args(extra);
        command.output().expect("run refs")
    };

    let default = run(&[]);
    assert!(default.status.success());
    let json: serde_json::Value = serde_json::from_slice(&default.stdout).unwrap();
    assert!(json["refs"].as_array().unwrap().is_empty());
    assert_eq!(json["skipped"]["generated"], 1);
    assert_eq!(json["skipped"]["paths"][0], "generated.rb");

    let included = run(&["--include-generated"]);
    assert!(included.status.success());
    let json: serde_json::Value = serde_json::from_slice(&included.stdout).unwrap();
    assert!(!json["refs"].as_array().unwrap().is_empty());
    assert!(json.get("skipped").is_none());

    let explicit = run(&["--glob", "**/generated.rb"]);
    assert!(explicit.status.success());
    let json: serde_json::Value = serde_json::from_slice(&explicit.stdout).unwrap();
    assert!(!json["refs"].as_array().unwrap().is_empty());
    assert!(json.get("skipped").is_none());
}

#[test]
fn refs_legacy_generated_env_optout_is_process_isolated() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("_ide_helper.php"),
        "<?php\nfunction legacy_env_needle() {}\nlegacy_env_needle();\n",
    )
    .unwrap();

    let mut default_command = cargo_bin();
    let default = default_command
        .args(["refs", "--name", "legacy_env_needle", "--dir"])
        .arg(dir.path())
        .args(["--glob", "**/*.php"])
        .env_remove("ASTRO_SIGHT_NO_GENERATED_EXCLUSION")
        .output()
        .expect("run refs with default generated exclusion");
    assert!(default.status.success());
    let json: serde_json::Value = serde_json::from_slice(&default.stdout).unwrap();
    assert!(json["refs"].as_array().unwrap().is_empty());
    assert_eq!(json["skipped"]["generated"], 1);

    let mut optout_command = cargo_bin();
    let optout = optout_command
        .args(["refs", "--name", "legacy_env_needle", "--dir"])
        .arg(dir.path())
        .args(["--glob", "**/*.php"])
        .env("ASTRO_SIGHT_NO_GENERATED_EXCLUSION", "1")
        .output()
        .expect("run refs with legacy generated exclusion opt-out");
    assert!(optout.status.success());
    let json: serde_json::Value = serde_json::from_slice(&optout.stdout).unwrap();
    assert!(!json["refs"].as_array().unwrap().is_empty());
    assert!(json.get("skipped").is_none());
}

#[test]
fn refs_generated_marker_rejects_prose_and_string_literals() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("prose.rb"),
        "# Detects double disable comments.\n# automatically generated comments must be regenerated.\ndef marker_needle; end\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("literal.rb"),
        "NOTICE = \"DO NOT EDIT\"\ndef marker_needle; end\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["refs", "--name", "marker_needle", "--dir"])
        .arg(dir.path())
        .output()
        .expect("run refs");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let paths: std::collections::HashSet<&str> = json["refs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|reference| reference["path"].as_str())
        .collect();
    assert!(paths.contains("prose.rb"), "prose file was omitted: {json}");
    assert!(
        paths.contains("literal.rb"),
        "string-literal file was omitted: {json}"
    );
    assert!(json.get("skipped").is_none());
}

// ---- Refs --names batch tests ----

#[test]
fn refs_batch_names() {
    let output = cargo_bin()
        .args([
            "refs",
            "--names",
            "AppService,AstgenResponse",
            "--dir",
            "src/",
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.trim().lines().collect();
    assert_eq!(lines.len(), 2, "Should have 2 NDJSON lines for 2 symbols");

    let first: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(first["symbol"], "AppService");
    assert!(!first["refs"].as_array().unwrap().is_empty());

    let second: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(second["symbol"], "AstgenResponse");
    assert!(!second["refs"].as_array().unwrap().is_empty());
}

#[test]
fn refs_batch_reports_generated_skip_without_changing_record_count() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("generated.rb"),
        "# @generated\ndef hidden_name; end\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("real.rb"), "def visible_name; end\n").unwrap();

    let output = cargo_bin()
        .args(["refs", "--names", "hidden_name,visible_name", "--dir"])
        .arg(dir.path())
        .output()
        .expect("run batch refs");
    assert!(output.status.success());
    let records: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 2, "one record per requested symbol");
    assert_eq!(records[0]["symbol"], "hidden_name");
    assert_eq!(records[0]["skipped"]["generated"], 1);
    assert_eq!(records[0]["skipped"]["paths"][0], "generated.rb");
    assert_eq!(records[1]["symbol"], "visible_name");
    assert!(records[1].get("skipped").is_none());
}

/// chunk サイズより多い名前でも、複数 chunk にまたがって入力 names 順の
/// NDJSON 出力を維持することを検証（cmd_refs_batch の chunk 化回帰: 2026-05-31）。
#[test]
fn refs_batch_names_preserves_order_across_chunks() {
    // ASTRO_SIGHT_REFS_BATCH_CHUNK=2 で 3 名前を chunk [A,B] / [C] に分割させ、
    // chunk 境界をまたいでも入力順を保つことを確認する。
    let output = cargo_bin()
        .env("ASTRO_SIGHT_REFS_BATCH_CHUNK", "2")
        .args([
            "refs",
            "--names",
            "AppService,AstgenResponse,SymbolReference",
            "--dir",
            "src/",
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let stdout = String::from_utf8(output.stdout).unwrap();
    let symbols: Vec<String> = stdout
        .trim()
        .lines()
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            v["symbol"].as_str().unwrap().to_string()
        })
        .collect();
    assert_eq!(
        symbols,
        vec!["AppService", "AstgenResponse", "SymbolReference"],
        "chunk をまたいでも入力 names 順を維持すべき"
    );
}

/// find_references_batch はディレクトリ走査を 1 回に集約しつつ内部で名前を chunk
/// 分割するため、chunk サイズを変えても参照集合が完全に一致しなければならない。
/// 走査集約リファクタが結果を変えていないことを保証する回帰テスト。
#[test]
fn refs_batch_results_independent_of_chunk_size() {
    let names =
        "find_references_batch,collect_files,extract_symbols,detect_api_changes,SymbolReference";
    let run = |chunk: &str| -> String {
        let output = cargo_bin()
            .env("ASTRO_SIGHT_REFS_BATCH_CHUNK", chunk)
            .args(["refs", "--names", names, "--dir", "src/"])
            .output()
            .expect("failed to run");
        assert!(output.status.success());
        // (symbol, 参照件数) を symbol 順に正規化する。chunk 分割で参照が
        // 取りこぼされたり重複したりすれば件数が変わって検出できる。
        let mut pairs: Vec<(String, usize)> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|l| {
                let v: serde_json::Value = serde_json::from_str(l).unwrap();
                let sym = v["symbol"].as_str().unwrap().to_string();
                let n = v["refs"].as_array().map(|a| a.len()).unwrap_or(0);
                (sym, n)
            })
            .collect();
        pairs.sort();
        format!("{pairs:?}")
    };
    let chunk_big = run("64");
    assert_eq!(
        run("1"),
        chunk_big,
        "chunk=1 と chunk=64 で結果が一致すべき"
    );
    assert_eq!(
        run("2"),
        chunk_big,
        "chunk=2 と chunk=64 で結果が一致すべき"
    );
    // 全件 0 だと比較が無意味になるため、参照が実際に検出されていることも確認する。
    assert!(
        chunk_big.contains("detect_api_changes"),
        "参照が検出されているべき: {chunk_big}"
    );
}

#[test]
fn refs_name_or_names_required() {
    let output = cargo_bin()
        .args(["refs", "--dir", "src/"])
        .output()
        .expect("failed to run");
    assert!(!output.status.success());
}

#[test]
fn refs_rejects_empty_name() {
    let output = cargo_bin()
        .args(["refs", "--name", "", "--dir", "src/"])
        .output()
        .expect("failed to run");
    assert!(!output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["error"]["code"], "INVALID_REQUEST");
    assert!(
        json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--name")
    );
}

// ---- refs 異常系テスト ----

#[test]
fn refs_nonexistent_directory() {
    let output = cargo_bin()
        .args(["refs", "--name", "foo", "--dir", "/nonexistent/dir/path"])
        .output()
        .expect("failed to run");
    assert!(!output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["error"]["code"], "FILE_NOT_FOUND");
}

#[test]
fn refs_rejects_file_as_dir_argument() {
    let output = cargo_bin()
        .args(["refs", "--name", "main", "--dir", "src/main.rs"])
        .output()
        .expect("failed to run");
    assert!(!output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["error"]["code"], "INVALID_REQUEST");
    assert!(
        json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not a directory")
    );
}

#[test]
fn refs_whitespace_only_name() {
    // 空白のみの name は拒否される（trim 後に空になる）
    let output = cargo_bin()
        .args(["refs", "--name", "   ", "--dir", "src/"])
        .output()
        .expect("failed to run");
    assert!(!output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["error"]["code"], "INVALID_REQUEST");
}

// ---- refs --names 境界値テスト ----

#[test]
fn refs_batch_names_empty_after_trim() {
    // 空白のみの names は拒否される
    let output = cargo_bin()
        .args(["refs", "--names", " , , ", "--dir", "src/"])
        .output()
        .expect("failed to run");
    assert!(!output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["error"]["code"], "INVALID_REQUEST");
}

/// 拡張子なし shebang スクリプト (例: `bin/install`) が collect_files の対象として
/// 拾われ、refs / dead-code 検索に含まれることを検証
/// (Issue: shebang-script-collect-files)。
#[test]
fn refs_picks_up_shebang_script_without_extension() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("bin")).unwrap();

    // 拡張子なし bash スクリプト (shebang 付き)
    std::fs::write(
        root.join("bin/install"),
        "#!/usr/bin/env bash\nfoo() { echo hi; }\nfoo\n",
    )
    .unwrap();
    // 同じ名前を呼ぶ普通の .sh
    std::fs::write(root.join("deploy.sh"), "#!/usr/bin/env bash\nfoo\n").unwrap();

    let output = cargo_bin()
        .args(["refs", "--name", "foo", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let refs = json["refs"].as_array().unwrap();
    let paths: Vec<&str> = refs.iter().filter_map(|r| r["path"].as_str()).collect();
    assert!(
        paths.iter().any(|p| p.ends_with("bin/install")),
        "拡張子なし shebang スクリプト bin/install が refs 対象に入るべき: {paths:?}"
    );
}

#[test]
fn refs_php_callable_array_method_is_detected() {
    // N3: `[Class::class, 'method']` の string literal を method ref として扱う。
    // tree-sitter の identifier ノードには現れない (string 内) ため、
    // AST レベルで `array_creation_expression` を special-case 抽出する。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("sample.php"),
        "<?php\n\
class Target {\n\
    public static function handler() { return 1; }\n\
}\n\
class Caller {\n\
    public function dispatch() {\n\
        $x = [Target::class, 'handler'];\n\
        return call_user_func($x);\n\
    }\n\
}\n",
    )
    .unwrap();

    // refs --name (single)
    let output = cargo_bin()
        .args(["refs", "--name", "handler", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let refs = json["refs"].as_array().unwrap();
    let has_callable_ref = refs.iter().any(|r| {
        r["kind"].as_str() == Some("ref")
            && r["ctx"]
                .as_str()
                .is_some_and(|c| c.contains("[Target::class, 'handler']"))
    });
    assert!(
        has_callable_ref,
        "callable array `[Target::class, 'handler']` の 'handler' を ref として検出するべき: {refs:?}"
    );

    // dead-code 経由でも同等に効くこと (refs スコープを通って Target も生存判定)
    let output = cargo_bin()
        .args(["dead-code", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        !dead.iter().any(|n| n.contains("handler")),
        "callable array で参照される handler が dead に出てはならない: {dead:?}"
    );
}

#[test]
fn refs_php_string_callable_class_at_method_is_detected() {
    // N4: `'ClassName@method'` 形式の文字列 callable (Laravel 5.x 以前互換) を method ref として扱う。
    // tree-sitter は string 全体を 1 ノードとしてしか出さないため、内容を pattern match して
    // `@` 以降を method 名として抽出する。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("sample.php"),
        "<?php\n\
class Target {\n\
    public function handler() { return 1; }\n\
}\n\
function register() {\n\
    return 'Target@handler';\n\
}\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["refs", "--name", "handler", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let refs = json["refs"].as_array().unwrap();
    let has_string_ref = refs.iter().any(|r| {
        r["kind"].as_str() == Some("ref")
            && r["ctx"]
                .as_str()
                .is_some_and(|c| c.contains("'Target@handler'"))
    });
    assert!(
        has_string_ref,
        "'Target@handler' の 'handler' を ref として検出すべき: {refs:?}"
    );
}

#[test]
fn refs_php_concat_class_class_at_method_is_detected() {
    // N4: `Class::class . '@method'` 形式の concat callable を method ref として扱う。
    // `'@method'` 単独の string は、親が `binary_expression` (`.` operator) かつ左辺が
    // `class_constant_access_expression` (`X::class`) の場合のみ ref 認定する。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("sample.php"),
        "<?php\n\
class Target {\n\
    public function dispatch() { return 1; }\n\
}\n\
function register() {\n\
    return Target::class . '@dispatch';\n\
}\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args([
            "refs",
            "--name",
            "dispatch",
            "--dir",
            root.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let refs = json["refs"].as_array().unwrap();
    let has_concat_ref = refs.iter().any(|r| {
        r["kind"].as_str() == Some("ref")
            && r["ctx"]
                .as_str()
                .is_some_and(|c| c.contains("Target::class . '@dispatch'"))
    });
    assert!(
        has_concat_ref,
        "Target::class . '@dispatch' の 'dispatch' を ref として検出すべき: {refs:?}"
    );
}

#[test]
fn refs_php_email_string_does_not_produce_fake_ref() {
    // N4 誤検出防止: `'user@example.com'` のようなメール風文字列は method ref にしない。
    // class_part='user' は先頭小文字 → reject、method_part='example.com' は `.` 含む → reject。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("sample.php"),
        "<?php\n\
function example() { return 'example.com'; }\n\
function contact() { return 'user@example.com'; }\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["refs", "--name", "example", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let refs = json["refs"].as_array().unwrap();
    let fake_refs: Vec<_> = refs
        .iter()
        .filter(|r| {
            r["kind"].as_str() == Some("ref")
                && r["ctx"]
                    .as_str()
                    .is_some_and(|c| c.contains("'user@example.com'"))
        })
        .collect();
    assert!(
        fake_refs.is_empty(),
        "メール風文字列を method ref にしてはならない: {fake_refs:?}"
    );
}

#[test]
fn refs_php_callable_array_rejects_non_class_const_first_element() {
    // N3 誤検出防止: 第1要素が `Class::class` でない場合は ref として認めない。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("sample.php"),
        "<?php\n\
class Helper {\n\
    public static function doIt() { return 1; }\n\
}\n\
function f() { return [1, 'doIt']; }\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["refs", "--name", "doIt", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let refs = json["refs"].as_array().unwrap();
    let ref_count = refs
        .iter()
        .filter(|r| r["kind"].as_str() == Some("ref"))
        .count();
    assert_eq!(
        ref_count, 0,
        "[1, 'doIt'] は callable array ではないので ref を作るべきでない: {refs:?}"
    );
}

/// GitLab issue #7 補助テスト: `refs --name` で PHP の `ClassName::method()` 形式の
/// cross-file 呼び出しが `kind: "ref"` として返ることを確認する。
/// dead-code の usage 集計はこの refs 経路 (count_non_definition_refs_split → count_refs_in_file)
/// と同じ AST 走査で行われるため、ここが ref として認識されることが
/// dead 誤検出回避の前提条件。
#[test]
fn refs_php_cross_file_scoped_static_call_is_detected_as_ref() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("AHelper.php"),
        "<?php\nclass AHelper {\n    public static function voFoo(): string { return 'foo'; }\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("BConsumer.php"),
        "<?php\nclass BConsumer {\n    public function doSomething(): void { $x = AHelper::voFoo(); echo $x; }\n}\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["refs", "--name", "voFoo", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let refs = json["refs"].as_array().expect("refs array");
    let cross_file_refs: Vec<&serde_json::Value> = refs
        .iter()
        .filter(|r| {
            r["kind"].as_str() == Some("ref")
                && r["path"]
                    .as_str()
                    .is_some_and(|p| p.ends_with("BConsumer.php"))
        })
        .collect();
    assert_eq!(
        cross_file_refs.len(),
        1,
        "BConsumer.php からの `AHelper::voFoo()` は 1 件の ref として検出されるべき: refs={refs:?}"
    );
}

/// Python の型注釈位置は CLI 出力でも `ref` として現れる。
///
/// 戻り値型が `def` に分類されていたため、`api.add` に添える同一ファイル内実利用参照数
/// (`refs_internal`) が 0 になり「未参照の新規公開 API」と誤って警告されていた。
/// 宣言名は `def` のままであること (対照) も同時に確認する。
#[test]
fn refs_python_return_type_annotation_is_reference() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("mod.py"),
        "class Payload:\n\
    pass\n\
\n\
\n\
def build() -> Payload:\n\
    return Payload()\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["refs", "--name", "Payload", "--dir", root.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let refs = json["refs"].as_array().unwrap();

    let defs: Vec<_> = refs.iter().filter(|r| r["kind"] == "def").collect();
    let uses: Vec<_> = refs.iter().filter(|r| r["kind"] == "ref").collect();
    assert_eq!(defs.len(), 1, "class 宣言だけが def: {refs:?}");
    assert_eq!(
        uses.len(),
        2,
        "戻り値型注釈と本体のコンストラクタ呼び出しが ref: {refs:?}"
    );
}

/// PHP で `refs --name` (single 経路) と `refs --names` (batch 経路) が
/// **同じ入力に対して同じ結果**を返すことを CLI レベルで固定する。
///
/// 旧実装は batch 側の name index が case-insensitive 用の折りたたみキー (小文字) と
/// 原文キーを同じ map に混在させていたため、case-sensitive 文脈 (`$this->foo` の
/// プロパティ名や `$foo` 変数) の lookup がシンボル `Foo` の折りたたみキーへ誤ヒットした。
/// `refs --names` が使う `find_references_batch` は `ApiRefIndex` の土台なので、
/// この汚染は api.rm / api.mod / refs_internal / dead-code まで波及する。
#[test]
fn refs_single_and_batch_agree_on_php_case_domains() {
    let repo = TestRepo::new();
    repo.write(
        "app.php",
        "<?php\n\
class Foo {\n\
    public $foo = 1;\n\
    public function bar() { return $this->foo; }\n\
}\n\
function foo(): int { return 2; }\n\
$Foo = new Foo();\n\
$foo = FOO::bar();\n\
echo foo();\n",
    );

    // batch 経路: NDJSON (1 行 = 1 シンボル)
    let out = cargo_bin()
        .args(["refs", "--names", "Foo,foo", "--dir"])
        .arg(repo.root())
        .output()
        .expect("failed to run refs --names");
    assert!(out.status.success(), "refs --names failed");
    let batch: std::collections::HashMap<String, serde_json::Value> =
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                let v: serde_json::Value = serde_json::from_str(l).expect("invalid NDJSON");
                (v["symbol"].as_str().unwrap().to_string(), v)
            })
            .collect();

    // 位置と分類まで含めた指紋で比較する (件数一致だけでは取りこぼす)。
    let fingerprint = |v: &serde_json::Value| -> Vec<(u64, u64, String)> {
        let mut out: Vec<_> = v["refs"]
            .as_array()
            .expect("refs array")
            .iter()
            .map(|r| {
                (
                    r["ln"].as_u64().unwrap(),
                    r["col"].as_u64().unwrap(),
                    r["kind"].as_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        out.sort();
        out
    };

    for name in ["Foo", "foo"] {
        let single_out = cargo_bin()
            .args(["refs", "--name", name, "--dir"])
            .arg(repo.root())
            .output()
            .expect("failed to run refs --name");
        assert!(single_out.status.success(), "refs --name {name} failed");
        let single: serde_json::Value =
            serde_json::from_slice(&single_out.stdout).expect("invalid JSON");
        assert_eq!(
            fingerprint(&single),
            fingerprint(&batch[name]),
            "single と batch は同一入力に対して同一結果を返すこと (name={name})"
        );
    }

    // 症状の直接固定: case-sensitive なプロパティ `$this->foo` (0-origin 行 3) を
    // `Foo` の参照に数えない。
    let foo_class = fingerprint(&batch["Foo"]);
    assert!(
        !foo_class.iter().any(|(ln, _, _)| *ln == 3),
        "case-sensitive なプロパティ参照を class `Foo` に帰属させないこと: {foo_class:?}"
    );
    // 対照: case-insensitive な `FOO::bar()` (0-origin 行 7) は `Foo` の参照として残す。
    assert!(
        foo_class.iter().any(|(ln, _, _)| *ln == 7),
        "case-insensitive なクラス参照は残すこと (抑制しすぎない): {foo_class:?}"
    );
}

/// 出力件数の上限が既定で効き、省略が起きたときだけ `result_summary` を出す。
///
/// 「上限に当たらない問い合わせでは出力が従来とバイト単位で同一」という契約を、
/// **同じテストで対照として固定する** — 片方だけだと「常にサマリを出す」退行を
/// 検出できない (既存 consumer の JSON パースが壊れる方向の事故)。
#[test]
fn refs_applies_default_result_limits_and_declares_omissions() {
    let dir = tempfile::tempdir().expect("tempdir");
    // 上限 (既定 100) を確実に超える件数の参照を作る。
    let mut src = String::from("pub fn hotsym() {}\n");
    for i in 0..300 {
        src.push_str(&format!("pub fn caller{i}() {{ hotsym(); }}\n"));
    }
    std::fs::write(dir.path().join("a.rs"), &src).expect("write");

    let output = cargo_bin()
        .args(["refs", "--name", "hotsym", "--dir"])
        .arg(dir.path())
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");

    let shown = json["refs"].as_array().expect("refs").len();
    let summary = &json["result_summary"];
    assert!(!summary.is_null(), "省略が起きたら申告する: {json}");
    assert_eq!(summary["shown"].as_u64().expect("shown") as usize, shown);
    // 解析は止めないので total は正確 (定義 1 + 呼び出し 300)
    assert_eq!(summary["total"], 301);
    assert_eq!(
        summary["omitted"].as_u64().expect("omitted") as usize,
        301 - shown
    );
    assert!(shown < 301, "上限が効いていない: shown={shown}");
    assert_eq!(summary["complete_input"], true);
    assert!(
        summary["limited_by"]
            .as_array()
            .expect("limited_by")
            .iter()
            .any(|v| v == "max_results" || v == "token_budget"),
        "どの上限で切れたかを申告する: {summary}"
    );
    // 省略分の内訳は「省略された分だけ」を数える
    let by_kind_ref = summary["by_kind"]["ref"].as_u64().expect("by_kind.ref");
    assert_eq!(by_kind_ref as usize, 301 - shown);
    assert_eq!(summary["by_lang"]["rust"], by_kind_ref);

    // 対照: 上限に当たらない問い合わせでは result_summary を出さない
    let output = cargo_bin()
        .args(["refs", "--name", "caller7", "--dir"])
        .arg(dir.path())
        .output()
        .expect("failed to run");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert!(
        json.get("result_summary").is_none(),
        "上限に当たらなければ出力は従来と同一: {json}"
    );
}

/// 読み込み失敗は、参照が 0 件の名前が先頭でも、出力を省略しなくても申告する。
#[test]
fn refs_declares_incomplete_input_when_a_file_cannot_be_read() {
    let repo = TestRepo::new();
    repo.write("a.py", "value = 1\nprint(value)\n");
    repo.write("b.py", "value = 2\nprint(value)\n");

    let run = |args: &[&str], limits: &[&str]| -> Vec<serde_json::Value> {
        let output = cargo_bin()
            .args(["refs", "--dir"])
            .arg(repo.root())
            .args(args)
            .args(limits)
            .output()
            .expect("failed to run");
        assert!(output.status.success());
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    };
    let queries = [(["--name", "value"], 0), (["--names", "missing,value"], 1)];
    let cap = ["--max-results", "1"];
    for (args, index) in queries {
        let complete = run(&args, &[]);
        assert_eq!(complete[index]["refs"].as_array().unwrap().len(), 4);
        for record in complete {
            assert!(record.get("failed_files").is_none());
            assert!(record.get("complete_input").is_none());
            assert!(record.get("result_summary").is_none());
        }
        let capped = run(&args, &cap);
        assert_eq!(capped[index]["result_summary"]["total"], 4);
        assert_eq!(capped[index]["result_summary"]["complete_input"], true);
    }

    // 権限によらず読み込みを失敗させるため、片方を 100 MiB の上限より 1 バイト大きくする。
    std::fs::OpenOptions::new()
        .write(true)
        .open(repo.path("b.py"))
        .unwrap()
        .set_len(100 * 1024 * 1024 + 1)
        .unwrap();
    let unlimited = ["--max-results", "unlimited", "--token-budget", "unlimited"];
    for (args, index) in queries {
        let records = run(&args, &[]);
        assert_eq!(records, run(&args, &unlimited));
        assert_eq!(records.len(), index + 1);
        assert_eq!(records[0]["failed_files"], 1);
        assert_eq!(records[0]["complete_input"], false);
        for record in &records[1..] {
            assert!(record.get("failed_files").is_none());
            assert!(record.get("complete_input").is_none());
        }
        assert!(records.iter().all(|r| r.get("result_summary").is_none()));
        let refs = records[index]["refs"].as_array().unwrap();
        assert_eq!(refs.len(), 2);
        assert!(refs.iter().all(|r| r["path"] == "a.py"));

        let capped = run(&args, &cap);
        assert_eq!(capped[0]["failed_files"], 1);
        let summary = &capped[index]["result_summary"];
        assert_eq!(summary["total"], 2);
        assert_eq!(summary["shown"], 1);
        assert_eq!(summary["complete_input"], false);
    }
}

/// `unlimited` で全件返り、サマリも出ない (明示的な全件取得の導線)。
#[test]
fn refs_unlimited_returns_every_reference() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut src = String::from("pub fn hotsym() {}\n");
    for i in 0..300 {
        src.push_str(&format!("pub fn caller{i}() {{ hotsym(); }}\n"));
    }
    std::fs::write(dir.path().join("a.rs"), &src).expect("write");

    let output = cargo_bin()
        .args([
            "refs",
            "--name",
            "hotsym",
            "--max-results",
            "unlimited",
            "--token-budget",
            "unlimited",
            "--dir",
        ])
        .arg(dir.path())
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["refs"].as_array().expect("refs").len(), 301);
    assert!(json.get("result_summary").is_none());
}

/// 上限の不正値は他の入力検証と同じ機械可読エラーで弾く (clap の型エラーにしない)。
///
/// エラーメッセージが名乗る名前は **その面での指定方法**に合わせる — CLI は
/// `--max-results`、session / MCP は `max_results`。利用者が直せない名前を出すと
/// 機械可読エラーの意味がない。
#[test]
fn refs_rejects_invalid_result_limits() {
    for (flag, value, expect) in [
        ("--max-results", "lots", "--max-results"),
        ("--token-budget", "10", "--token-budget"),
        ("--token-budget", "abc", "--token-budget"),
    ] {
        let output = cargo_bin()
            .args(["refs", "--name", "x", "--dir", "src/", flag, value])
            .output()
            .expect("failed to run");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let json: serde_json::Value =
            serde_json::from_str(stdout.trim()).unwrap_or_else(|_| panic!("not JSON: {stdout}"));
        assert_eq!(
            json["error"]["code"], "INVALID_REQUEST",
            "{flag} {value} -> {stdout}"
        );
        assert!(
            json["error"]["message"]
                .as_str()
                .expect("message")
                .contains(expect),
            "{flag} {value} -> {stdout}"
        );
    }
}

/// `refs --names` の予算は **呼び出し全体で 1 つ**を round-robin 配分する。
///
/// 名前ごとに上限を課すと全体が名前数に比例して膨らみ、先頭から詰めると高頻度な
/// 1 名が予算を食い尽くして後続が 0 件になる (飢餓)。両方を同じテストで固定する。
#[test]
fn refs_batch_shares_one_budget_round_robin() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut src = String::from("pub fn alpha() {}\npub fn beta() {}\n");
    // alpha を圧倒的に多くして、飢餓が起きれば beta が 0 件になる状況を作る。
    for i in 0..200 {
        src.push_str(&format!("pub fn ca{i}() {{ alpha(); }}\n"));
    }
    for i in 0..5 {
        src.push_str(&format!("pub fn cb{i}() {{ beta(); }}\n"));
    }
    std::fs::write(dir.path().join("a.rs"), &src).expect("write");

    let output = cargo_bin()
        .args([
            "refs",
            "--names",
            "alpha,beta",
            "--max-results",
            "20",
            "--token-budget",
            "unlimited",
            "--dir",
        ])
        .arg(dir.path())
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let records: Vec<serde_json::Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("invalid NDJSON"))
        .collect();
    assert_eq!(records.len(), 2, "名前ごとに 1 レコード: {stdout}");

    let alpha = &records[0];
    let beta = &records[1];
    assert_eq!(alpha["symbol"], "alpha");
    assert_eq!(beta["symbol"], "beta");
    let a_n = alpha["refs"].as_array().expect("refs").len();
    let b_n = beta["refs"].as_array().expect("refs").len();
    // 全体で 20 件を分け合う (名前ごとに 20 ではない)
    assert_eq!(a_n + b_n, 20, "全体で 1 予算: alpha={a_n} beta={b_n}");
    // beta は参照が 6 件しかないので全部出る = 高頻度な alpha に飢餓させられない
    assert_eq!(b_n, 6, "少ない側は飢餓しない: alpha={a_n} beta={b_n}");
    assert!(
        !beta.get("result_summary").is_some_and(|v| !v.is_null()),
        "全件出た側にサマリは付かない: {beta}"
    );
    assert_eq!(alpha["result_summary"]["total"], 201);
}

/// 変数宣言の分割代入の束縛位置は深さに依らず def。default 値・computed key・
/// プロパティキーの識別子は参照のまま。
///
/// 旧実装は深さ 1 の `const [x] = ..` だけを def にし、`{ key: renamed }` / 入れ子 /
/// `y = 1` / `...rest` の束縛を ref と数えていた (自己参照で dead を見逃す)。
#[test]
fn refs_classifies_destructuring_bindings_as_definitions() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("lib.ts"),
        "export const { key: renamed, nested: { deep }, ...rest } = source();\n\
         export const [x, y = fallback] = pair();\n",
    )
    .expect("write fixture");
    let dir_arg = dir.path().to_str().expect("utf-8 path");
    let kinds_of = |name: &str| -> Vec<String> {
        let output = cargo_bin()
            .args(["refs", "--name", name, "--dir", dir_arg])
            .output()
            .expect("failed to run");
        assert!(output.status.success());
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
        json["refs"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|r| r["kind"].as_str().unwrap_or_default().to_string())
            .collect()
    };
    for binding in ["renamed", "deep", "rest", "x", "y"] {
        assert_eq!(kinds_of(binding), ["def"], "{binding}");
    }
    // default 値とプロパティキーは参照
    assert_eq!(kinds_of("fallback"), ["ref"]);
    assert_eq!(kinds_of("key"), ["ref"]);
}

// ---- 対応言語でないファイル (Issue #47) ----

const APPLESCRIPT_SAMPLE: &str = "on greetUser(userName)\n\treturn \"hello \" & userName\nend greetUser\n\nset msg to my greetUser(\"world\")\n";
const BASH_SAMPLE: &str = "greet_user() { echo \"hello $1\"; }\ngreet_user world\n";

/// `truncations` の `unanalyzable_source` を `(拡張子, 件数)` の列にする。
fn declared_unanalyzable(json: &serde_json::Value) -> Vec<(String, u64)> {
    json["truncations"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .map(|entry| {
                    assert_eq!(entry["reason"], "unanalyzable_source", "{entry}");
                    (
                        entry["detail"]["extension"].as_str().unwrap().to_string(),
                        entry["detail"]["count"].as_u64().unwrap(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 対応言語でないソースが検索範囲にあれば、参照のヒットに依らず `truncations` で申告する。
///
/// 旧実装は黙って落としていたため、`.applescript` にしか無い参照を探すと警告なしの 0 件に
/// なり、「0 件ならそれを結果として扱う」利用者が参照を「無い」と読み違えた。
/// `refs --names` では `skipped` と同じく先頭の結果にだけ付き、省略が起きたときの
/// `complete_input` は全名前で false になる。
#[test]
fn refs_declares_unsupported_language_sources() {
    let repo = TestRepo::new();
    repo.write("sample.applescript", APPLESCRIPT_SAMPLE);
    repo.write("sample.sh", BASH_SAMPLE);
    repo.write(
        "comp.vue",
        "<template><div>{{ greetUser() }}</div></template>\n",
    );
    repo.write("README.md", "# greetUser\n");
    let expected = vec![("applescript".to_string(), 1), ("vue".to_string(), 1)];

    let miss = repo.run_json("refs", &["--name", "greetUser"]);
    assert_eq!(miss["refs"], serde_json::json!([]));
    assert_eq!(
        declared_unanalyzable(&miss),
        expected,
        "README.md は申告しない"
    );

    let hit = repo.run_json("refs", &["--name", "greet_user", "--max-results", "1"]);
    assert_eq!(
        declared_unanalyzable(&hit),
        Vec::<(String, u64)>::new(),
        "検索名を含まない未対応ソースは公開検索で申告しない"
    );
    assert_eq!(hit["result_summary"]["total"], 2);
    assert_eq!(hit["result_summary"]["complete_input"], true, "{hit}");

    let output = cargo_bin()
        .args([
            "refs",
            "--names",
            "greetUser,greet_user",
            "--max-results",
            "1",
            "--dir",
        ])
        .arg(repo.root())
        .output()
        .expect("run refs --names");
    assert!(output.status.success());
    let records: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).expect("NDJSON record"))
        .collect();
    assert_eq!(records.len(), 2, "名前ごとに 1 レコードの形を保つ");
    assert_eq!(declared_unanalyzable(&records[0]), expected);
    assert!(records[1].get("truncations").is_none(), "{}", records[1]);
    assert_eq!(
        records[1]["result_summary"]["complete_input"], false,
        "申告は先頭だけでも、後続の名前の入力も不完全: {}",
        records[1]
    );

    // 対照: glob で対応言語のファイルだけに絞れば申告は無く、入力も完全。
    let scoped = repo.run_json(
        "refs",
        &[
            "--name",
            "greet_user",
            "--glob",
            "*.sh",
            "--max-results",
            "1",
        ],
    );
    assert!(scoped.get("truncations").is_none(), "{scoped}");
    assert_eq!(scoped["result_summary"]["complete_input"], true, "{scoped}");
}

/// 検索範囲のどのファイルも検索できる言語でなければ、成功の空結果ではなく
/// `UNSUPPORTED_LANGUAGE` にする (`symbols --path` と揃える)。glob の書き方には依らない。
#[test]
fn refs_rejects_scope_without_any_searchable_file() {
    let repo = TestRepo::new();
    repo.write("sample.applescript", APPLESCRIPT_SAMPLE);
    repo.write("sample.sh", BASH_SAMPLE);
    repo.create_dir_all("docs");
    repo.create_dir_all("gen");
    repo.write("docs/guide.md", "# greetUser\n");
    repo.write(
        "gen/generated.rb",
        "# @generated by a tool\ndef greet_user; end\n",
    );
    let run = |args: &[&str]| {
        cargo_bin()
            .arg("refs")
            .args(args)
            .arg("--dir")
            .arg(repo.root())
            .output()
            .expect("run refs")
    };

    for (args, example) in [
        (
            &["--name", "greetUser", "--glob", "sample.applescript"][..],
            "sample.applescript",
        ),
        (
            &["--name", "greetUser", "--glob", "*.applescript"][..],
            "sample.applescript",
        ),
        (
            &["--name", "greetUser", "--glob", "docs/**"][..],
            "docs/guide.md",
        ),
        (
            &[
                "--names",
                "greetUser,greet_user",
                "--glob",
                "sample.applescript",
            ][..],
            "sample.applescript",
        ),
    ] {
        let output = run(args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("error JSON");
        assert_eq!(
            json["error"]["code"], "UNSUPPORTED_LANGUAGE",
            "{args:?}: {json}"
        );
        let message = json["error"]["message"].as_str().unwrap();
        assert!(message.contains(example), "{args:?}: {message}");
    }

    let success = |args: &[&str]| -> serde_json::Value {
        let output = run(args);
        assert!(output.status.success(), "{args:?}");
        serde_json::from_slice(&output.stdout).expect("JSON")
    };
    // 対照: 何にも当たらない範囲は検索できなかったのではなく、対象が無いだけ。
    let none = success(&["--name", "greetUser", "--glob", "nothing/**"]);
    assert_eq!(none, serde_json::json!({"symbol": "greetUser", "refs": []}));
    // 対照: 生成物だけの範囲は対応言語なので、従来どおり `skipped` で申告する。
    let generated = success(&["--name", "greet_user", "--glob", "gen/**"]);
    assert_eq!(generated["skipped"]["generated"], 1, "{generated}");
    // 対照: 対応言語のファイルだけの範囲で参照が無ければ、従来どおりの空結果。
    let bash = success(&["--name", "greetUser", "--glob", "*.sh"]);
    assert_eq!(bash, serde_json::json!({"symbol": "greetUser", "refs": []}));
}

/// Angular の外部テンプレートは通常のファイル収集とは別経路の入力なので、`--glob '**/*.html'`
/// でも検索できる。ヒットが無くてもエラーにしない (判定にヒット数を使わない)。
#[test]
fn refs_html_glob_counts_linked_angular_templates_as_searchable_input() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.write("angular.json", "{}\n");
    repo.write(
        "src/app.component.ts",
        "@Component({ templateUrl: './app.component.html' })\nexport class AppComponent { save() {} }\n",
    );
    repo.write(
        "src/app.component.html",
        "<button (click)=\"save()\">Save</button>\n",
    );
    repo.write("src/index.html", "<app-root></app-root>\n");

    let hit = repo.run_json("refs", &["--name", "save", "--glob", "**/*.html"]);
    assert_eq!(hit["refs"].as_array().unwrap().len(), 1, "{hit}");
    let miss = repo.run_json("refs", &["--name", "missing", "--glob", "**/*.html"]);
    assert_eq!(miss["refs"], serde_json::json!([]), "{miss}");

    // 対照: component に紐付かない html だけなら検索できる入力は無い。
    let output = cargo_bin()
        .args(["refs", "--name", "save", "--glob", "**/index.html", "--dir"])
        .arg(repo.root())
        .output()
        .expect("run refs");
    assert_eq!(output.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("error JSON");
    assert_eq!(json["error"]["code"], "UNSUPPORTED_LANGUAGE", "{json}");
}

#[test]
fn refs_parse_budget_keeps_results_and_rejects_invalid_values() {
    let repo = TestRepo::new();
    repo.write("main.py", "value = 1\n");
    repo.write("ignore.py", "# @generated\nprint(value)\n");
    let large = format!("#{}\nprint(value)\n", "x".repeat(1024 * 1024));
    for i in 0..2 {
        repo.write(format!("large{i}.py"), &large);
    }
    std::fs::File::create(repo.path("too_big.py"))
        .unwrap()
        .set_len(100 * 1024 * 1024 + 1)
        .unwrap();

    for (query, index) in [(["--name", "value"], 0), (["--names", "missing,value"], 1)] {
        let run = |budget: &str, workers: &str| {
            cargo_bin()
                .args(["refs", "--dir"])
                .arg(repo.root())
                .args(query)
                .env("ASTRO_SIGHT_PARSE_BUDGET_MIB", budget)
                .env("ASTRO_SIGHT_BATCH_WORKERS", workers)
                .output()
                .unwrap()
        };
        let baseline = run("32", "1");
        assert!(baseline.status.success());
        let records: Vec<serde_json::Value> = baseline
            .stdout
            .split(|&b| b == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect();
        assert_eq!(records.len(), index + 1);
        assert_eq!(records[index]["refs"].as_array().unwrap().len(), 3);
        assert_eq!(records[0]["failed_files"], 1);
        assert_eq!(records[0]["skipped"]["generated"], 1);
        for budget in ["0", "1", "32"] {
            let result = run(budget, "4");
            assert!(result.status.success());
            assert_eq!(result.stdout, baseline.stdout, "{query:?} budget={budget}");
        }
        let invalid = run("invalid", "4");
        assert!(!invalid.status.success());
        let error: serde_json::Value = serde_json::from_slice(&invalid.stdout).unwrap();
        assert_eq!(error["error"]["code"], "INVALID_REQUEST");
    }
}
