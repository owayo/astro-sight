//! context サブコマンド (変更前の影響確認) の統合テスト。

#[allow(unused_imports)]
use super::support::*;
#[allow(unused_imports)]
use std::process::{Command, Stdio};

#[test]
fn untracked_ignore_rules_distinguish_excluded_and_visible_sources() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write("initial.txt", "base\n");
    repo.commit_all("initial");
    repo.create_dir_all("pkg");
    repo.write("pkg/.gitignore", "excluded.rs\n");
    repo.write("pkg/excluded.rs", "pub fn excluded() {}\n");
    repo.write("pkg/visible.rs", "pub fn visible() {}\n");
    let context = || {
        repo.run_json_in(
            "pkg",
            [("GIT_TRACE", "1"), ("LANGUAGE", "ja")],
            "context",
            &["--git"],
        )
    };
    let normal = context();
    assert_eq!(normal["changes"].as_array().unwrap().len(), 1, "{normal}");
    assert_eq!(normal["changes"][0]["path"], "visible.rs", "{normal}");
    assert!(normal.get("truncations").is_none(), "{normal}");

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        let _lock = std::fs::File::options()
            .read(true)
            .share_mode(0)
            .open(repo.path("pkg/.gitignore"))
            .unwrap();
        let locked = context();
        assert!(locked["changes"].as_array().unwrap().is_empty(), "{locked}");
        let failure = &locked["truncations"][0];
        assert_eq!(failure["reason"], "source_analysis_failed", "{locked}");
        assert!(
            failure["message"].as_str().unwrap().contains(".gitignore"),
            "{locked}"
        );
    }

    repo.remove_file("pkg/visible.rs");
    let excluded = context();
    assert!(
        excluded["changes"].as_array().unwrap().is_empty(),
        "{excluded}"
    );
    assert!(excluded.get("truncations").is_none(), "{excluded}");
}

#[test]
fn ts_inline_body_change_keeps_context_and_hooks_consistent() {
    for extension in ["ts", "tsx"] {
        let repo = TestRepo::new();
        repo.init_git();
        let api = format!("api.{extension}");
        repo.write(&api, "export function execute(): number { return 0; }\n");
        repo.write(
            format!("use.{extension}"),
            "import { execute } from './api';\nexport function main(): number { return execute(); }\nmain();\n",
        );
        repo.commit_all("initial");
        repo.write(&api, "export function execute(): number { return 1; }\n");
        repo.stage_all();
        let patch = format!(
            "--- a/{api}\n+++ b/{api}\n@@ -1 +1 @@\n-export function execute(): number {{ return 0; }}\n+export function execute(): number {{ return 1; }}\n"
        );
        repo.write("change.patch", patch);
        let patch_path = repo.path("change.patch");
        for args in [
            vec!["--diff-file", patch_path.to_str().unwrap()],
            vec!["--git"],
            vec!["--git", "--staged"],
        ] {
            if args.contains(&"--staged") {
                repo.write(
                    &api,
                    "export function execute(value: string): string { return value; }\n",
                );
            }
            let context = repo.run_json("context", &args);
            let change = &context["changes"][0];
            assert_eq!(
                change["affected_symbols"][0]["name"], "execute",
                "{context}"
            );
            assert_eq!(
                change["affected_symbols"][0]["change_type"], "modified",
                "{context}"
            );
            assert!(change.get("signature_changes").is_none(), "{context}");
            assert!(change.get("impacted_callers").is_none(), "{context}");
            for command in ["impact", "review"] {
                if command == "impact" && args.contains(&"--diff-file") {
                    continue;
                }
                let output = cargo_bin()
                    .args([command, "--dir"])
                    .arg(repo.root())
                    .args(&args)
                    .arg("--hook")
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{extension}: {command}: {args:?}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
    }
}

#[test]
fn ts_inline_body_change_still_blocks_changed_parameters_and_return_types() {
    for new in [
        "export function execute(value: number): number { return value; }\n",
        "export function execute(): string { return 'one'; }\n",
    ] {
        let repo = TestRepo::new();
        repo.init_git();
        repo.write(
            "api.ts",
            "export function execute(): number { return 0; }\n",
        );
        repo.write(
            "use.ts",
            "import { execute } from './api';\nexport function main(): number { return execute(); }\nmain();\n",
        );
        repo.commit_all("initial");
        repo.write("api.ts", new);
        let context = repo.run_json("context", &["--git"]);
        assert_eq!(
            context["changes"][0]["signature_changes"][0]["name"], "execute",
            "{new}: {context}"
        );
        for command in ["impact", "review"] {
            let output = cargo_bin()
                .args([command, "--dir"])
                .arg(repo.root())
                .args(["--git", "--hook"])
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1), "{new}: {command}");
        }
    }
}

#[test]
fn context_with_diff() {
    use std::io::Write;
    use std::process::Stdio;

    // 合成 diff: extract_symbols のシグネチャ変更。行番号は実コードから動的に取得する。
    let symbols_src = std::fs::read_to_string("src/engine/symbols/mod.rs")
        .expect("read src/engine/symbols/mod.rs");
    let extract_line_idx = symbols_src
        .lines()
        .position(|l| l.starts_with("pub fn extract_symbols("))
        .expect("extract_symbols 関数が見つからない");
    let line_no = extract_line_idx + 1;
    let diff = format!(
        "--- a/src/engine/symbols/mod.rs\n\
         +++ b/src/engine/symbols/mod.rs\n\
         @@ -{line_no},7 +{line_no},7 @@\n\
         -pub fn extract_symbols(root: Node<'_>, source: &[u8], lang_id: LangId) -> Result<Vec<Symbol>> {{\n\
         +pub fn extract_symbols(root: Node<'_>, source: &[u8], lang_id: LangId, include_refs: bool) -> Result<Vec<Symbol>> {{\n\
             let query_src = symbol_query(lang_id);\n"
    );

    let mut child = cargo_bin()
        .args(["context", "--dir", "."])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("failed to spawn context");

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(diff.as_bytes())
        .unwrap();
    drop(child.stdin.take());

    let output = child.wait_with_output().expect("failed to wait");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert!(
        json.get("version").is_none(),
        "context should not have version"
    );

    let changes = json["changes"].as_array().unwrap();
    assert!(!changes.is_empty(), "Should have changes");
    assert_eq!(changes[0]["path"], "src/engine/symbols/mod.rs");

    let affected = changes[0]["affected_symbols"].as_array().unwrap();
    assert!(!affected.is_empty(), "Should have affected symbols");
    assert_eq!(affected[0]["name"], "extract_symbols");
}

#[test]
fn context_diff_file_arg() {
    use std::io::Write;

    // 自己完結フィクスチャ: diff が実ファイルのシンボル範囲に重なるようにし、
    // 「空 FileImpact はスキップする」ガードの下でも --diff-file の疎通を検証できる形にする。
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("sample.rs"),
        "pub fn helper() -> i32 {\n    1\n}\n\npub fn run() -> i32 {\n    helper()\n}\n",
    )
    .unwrap();

    let diff = r#"--- a/sample.rs
+++ b/sample.rs
@@ -1,3 +1,3 @@
-pub fn helper() -> i32 {
-    1
+pub fn helper() -> i64 {
+    2
 }
"#;

    let tmp = std::env::temp_dir().join("astro_sight_test.diff");
    let mut f = std::fs::File::create(&tmp).unwrap();
    f.write_all(diff.as_bytes()).unwrap();
    drop(f);

    let output = cargo_bin()
        .args([
            "context",
            "--dir",
            dir.path().to_str().unwrap(),
            "--diff-file",
            tmp.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert!(
        json.get("version").is_none(),
        "context should not have version"
    );
    let changes = json["changes"].as_array().unwrap();
    assert!(!changes.is_empty());
    assert_eq!(changes[0]["path"], "sample.rs");
    let affected = changes[0]["affected_symbols"].as_array().unwrap();
    assert!(
        affected
            .iter()
            .any(|s| s["name"].as_str() == Some("helper")),
        "helper should be affected: {changes:?}"
    );

    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn context_rust_mixed_hunk_adds_method_without_borrowing_another_signature() {
    let dir = tempfile::tempdir().unwrap();
    let new = include_str!("../fixtures/rust_method_signature/new.rs");
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/parser.rs"), new).unwrap();
    // Issue の改行を維持し、削除と新規メソッドを同じ hunk に含める。
    let patch = [
        "--- a/src/parser.rs",
        "+++ b/src/parser.rs",
        "@@ -5,11 +5,22 @@",
        " }",
        " ",
        " impl State {",
        "-    fn apply<'a>(&self, text: &'a str) -> Cow<'a, str> {",
        "-        if self.blanked.is_empty() {",
        "+    fn apply<'a>(&self, text: &'a str) -> Readable<'a> {",
        "+        let analysis = if self.blanked.is_empty() {",
        "             Cow::Borrowed(text)",
        "         } else {",
        "             Cow::Owned(text.to_owned())",
        "-        }",
        "+        };",
        "+        Readable { analysis }",
        "     }",
        " }",
        "+",
        "+struct Readable<'a> {",
        "+    analysis: Cow<'a, str>,",
        "+}",
        "+",
        "+impl Readable<'_> {",
        "+    fn text(&self) -> &str {",
        "+        &self.analysis",
        "+    }",
        "+}",
        "",
    ]
    .join("\n");
    let patch_path = dir.path().join("changes.patch");
    std::fs::write(&patch_path, patch).unwrap();
    let output = cargo_bin()
        .args(["context", "--dir"])
        .arg(dir.path())
        .arg("--diff-file")
        .arg(&patch_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let change = &result["changes"][0];
    let signatures = change["signature_changes"].as_array().unwrap();
    assert_eq!(signatures.len(), 1, "{result}");
    assert_eq!(signatures[0]["name"], "apply");
    assert!(
        signatures[0]["old_signature"]
            .as_str()
            .unwrap()
            .contains("Cow<'a, str>")
    );
    assert!(
        signatures[0]["new_signature"]
            .as_str()
            .unwrap()
            .contains("Readable<'a>")
    );
    assert!(
        change["affected_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| symbol["name"] == "text" && symbol["change_type"] == "added"),
        "{result}"
    );
}

// ---- Phase 3: Batch refs unit test (via context command) ----

#[test]
fn context_batch_refs_consistency() {
    use std::io::Write;
    use std::process::Stdio;

    // batch refs アプローチでの context 出力が従来通り一貫していることを確認する。
    // 行番号は実コードから動的に取得する。
    let symbols_src = std::fs::read_to_string("src/engine/symbols/mod.rs")
        .expect("read src/engine/symbols/mod.rs");
    let extract_line_idx = symbols_src
        .lines()
        .position(|l| l.starts_with("pub fn extract_symbols("))
        .expect("extract_symbols 関数が見つからない");
    let line_no = extract_line_idx + 1;
    let diff = format!(
        "--- a/src/engine/symbols/mod.rs\n\
         +++ b/src/engine/symbols/mod.rs\n\
         @@ -{line_no},7 +{line_no},7 @@\n\
         -pub fn extract_symbols(root: Node<'_>, source: &[u8], lang_id: LangId) -> Result<Vec<Symbol>> {{\n\
         +pub fn extract_symbols(root: Node<'_>, source: &[u8], lang_id: LangId, flag: bool) -> Result<Vec<Symbol>> {{\n\
             let query_src = symbol_query(lang_id);\n"
    );

    let mut child = cargo_bin()
        .args(["context", "--dir", "."])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("failed to spawn context");

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(diff.as_bytes())
        .unwrap();
    drop(child.stdin.take());

    let output = child.wait_with_output().expect("failed to wait");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let changes = json["changes"].as_array().unwrap();
    assert!(!changes.is_empty());

    // Verify affected symbols detected
    let affected = changes[0]["affected_symbols"].as_array().unwrap();
    assert!(!affected.is_empty());
    assert_eq!(affected[0]["name"], "extract_symbols");

    // Verify impacted_callers is an array (may or may not have entries depending on workspace)
    assert!(changes[0]["impacted_callers"].is_array());
}

// ---- Context --git tests ----

#[test]
fn context_git_auto_diff() {
    // HEAD を基準にすると差分は空になり得るが、--git オプションの動作確認には十分
    let output = cargo_bin()
        .args(["context", "--dir", ".", "--git"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert!(json["changes"].is_array());
}

#[test]
fn context_git_staged() {
    let output = cargo_bin()
        .args(["context", "--dir", ".", "--git", "--staged"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert!(json["changes"].is_array());
}

#[test]
fn context_git_xojo_only_diff_skips_before_parse() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    let xojo_fixture = include_str!("../fixtures/sample.xojo_code");

    std::fs::write(root.join("sample.xojo_code"), xojo_fixture).unwrap();

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .expect("failed to run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "astro-sight@example.com"]);
    git(&["config", "user.name", "astro-sight"]);
    git(&["add", "."]);
    git(&["commit", "-m", "initial", "-q"]);

    std::fs::write(
        root.join("sample.xojo_code"),
        xojo_fixture.replace("Hello, ", "Hello!, "),
    )
    .unwrap();

    let output = cargo_bin()
        .args(["context", "--dir", root.to_str().unwrap(), "--git"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(
        json["changes"].as_array().unwrap().len(),
        0,
        "Xojo のみの diff は parse 前に skip されるべき: {json}"
    );
}

// ---- context 空 diff テスト ----

#[test]
fn context_empty_diff_returns_empty_changes() {
    use std::io::Write;
    use std::process::Stdio;

    let mut child = cargo_bin()
        .args(["context", "--dir", "."])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("failed to spawn context");

    // 空の diff を入力
    child.stdin.as_mut().unwrap().write_all(b"").unwrap();
    drop(child.stdin.take());

    let output = child.wait_with_output().expect("failed to wait");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let changes = json["changes"].as_array().unwrap();
    assert!(changes.is_empty(), "空の diff は空の changes を返すべき");
}

#[test]
fn context_streaming_validation_error_returns_valid_json() {
    let diff = "--- a/x.rs\n+++ b/x.rs\n@@ -1 +1 @@\n-a\n+b\n";
    let diff_arg = format!("--diff={diff}");
    let output = cargo_bin()
        .args(["context", "--dir", "/nonexistent/dir/path", &diff_arg])
        .output()
        .expect("failed to run context");

    assert!(!output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["error"]["code"], "FILE_NOT_FOUND");
    assert!(
        json.get("changes").is_none(),
        "streaming prefix should not be emitted before validation errors: {json}"
    );
}

// ---- impact: 既存のファイルが diff に含まれるが存在しない場合 ----

#[test]
fn context_diff_referencing_nonexistent_file() {
    use std::io::Write;
    use std::process::Stdio;

    // diff 内のファイルがワークスペースに存在しない場合はスキップされる
    let diff = r#"--- a/nonexistent_module.rs
+++ b/nonexistent_module.rs
@@ -1,3 +1,3 @@
-fn old_fn() {}
+fn new_fn() {}
"#;

    let dir = tempfile::tempdir().expect("tempdir");

    let mut child = cargo_bin()
        .args(["context", "--dir", dir.path().to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("failed to spawn context");

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(diff.as_bytes())
        .unwrap();
    drop(child.stdin.take());

    let output = child.wait_with_output().expect("failed to wait");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let changes = json["changes"].as_array().unwrap();
    assert!(
        changes.is_empty(),
        "存在しないファイルの diff は changes に含まれないべき"
    );
}

/// Phase 4: PHP `Foo::new()` は `impacted_callers`、`$x->new()` は `low_confidence_callers`
/// に振り分けられる。`new` のような generic name + receiver-bare 呼び出しが
/// 強い impact 信号を汚染しない仕様の回帰テスト。
///
/// `ASTRO_SIGHT_NO_CONFIDENCE_FILTER=1` を設定すると従来挙動 (全 caller を impacted_callers
/// に流す) に戻ることもあわせて確認する。
#[test]
fn context_php_generic_method_bare_call_routed_to_low_confidence() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    // Foo.php: 変更対象クラス (method `new` のシグネチャを変える)
    std::fs::write(
        root.join("Foo.php"),
        "<?php\nclass Foo {\n    public function new() {\n        return 'foo-new';\n    }\n}\n",
    )
    .unwrap();
    // CallerExact.php: `Foo::new()` で ExactOwner として呼び出し
    std::fs::write(
        root.join("CallerExact.php"),
        "<?php\nclass CallerExact {\n    public function callExact() {\n        return Foo::new();\n    }\n}\n",
    )
    .unwrap();
    // CallerBare.php: `$x->new()` で BareNameOnly 呼び出し。
    // `parent_in_this_file` フィルタを通過させるため、ファイル内に `Foo` 識別子を出現させる
    // (Laravel 系の `_ide_helper.php` で起きるノイズ条件を最小再現)。
    std::fs::write(
        root.join("CallerBare.php"),
        "<?php\nclass CallerBare {\n    public function callBare($x) {\n        $tmp = Foo::class;\n        return $x->new();\n    }\n}\n",
    )
    .unwrap();

    let diff = "diff --git a/Foo.php b/Foo.php\n--- a/Foo.php\n+++ b/Foo.php\n@@ -2,5 +2,5 @@\n class Foo {\n-    public function new() {\n+    public function new($flag) {\n         return 'foo-new';\n     }\n";
    let diff_path = root.join("changes.patch");
    std::fs::write(&diff_path, diff).unwrap();

    // 既定: confidence ベースのルーティングが効く
    let output = cargo_bin()
        .args([
            "context",
            "--dir",
            root.to_str().unwrap(),
            "--diff-file",
            diff_path.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run context");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let changes = json["changes"].as_array().expect("changes 配列");
    assert_eq!(changes.len(), 1, "1 ファイル分の FileImpact が出るべき");
    let impact = &changes[0];

    let impacted: Vec<&serde_json::Value> = impact["impacted_callers"]
        .as_array()
        .expect("impacted_callers 配列")
        .iter()
        .collect();
    assert_eq!(
        impacted.len(),
        1,
        "ExactOwner だけが impacted_callers に入るべき: {impacted:?}"
    );
    let exact_path = impacted[0]["path"].as_str().expect("path");
    assert!(
        exact_path.ends_with("CallerExact.php"),
        "ExactOwner caller は CallerExact.php であるべき: {exact_path}"
    );
    assert!(
        impacted[0]["confidence"].is_null(),
        "ExactOwner には confidence は付かない: {:?}",
        impacted[0]
    );

    let low: Vec<&serde_json::Value> = impact["low_confidence_callers"]
        .as_array()
        .expect("low_confidence_callers 配列")
        .iter()
        .collect();
    assert_eq!(
        low.len(),
        1,
        "BareNameOnly + generic name は low_confidence_callers に振り分けられるべき: {low:?}"
    );
    let low_path = low[0]["path"].as_str().expect("path");
    assert!(
        low_path.ends_with("CallerBare.php"),
        "low confidence caller は CallerBare.php であるべき: {low_path}"
    );
    assert_eq!(
        low[0]["confidence"].as_str(),
        Some("low"),
        "low_confidence_callers には confidence=low が付くべき: {:?}",
        low[0]
    );

    // ASTRO_SIGHT_NO_CONFIDENCE_FILTER=1: 振り分けが無効化されて全 caller が impacted_callers に
    let output = cargo_bin()
        .env("ASTRO_SIGHT_NO_CONFIDENCE_FILTER", "1")
        .args([
            "context",
            "--dir",
            root.to_str().unwrap(),
            "--diff-file",
            diff_path.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run context");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let impact = &json["changes"][0];
    let impacted_paths: Vec<&str> = impact["impacted_callers"]
        .as_array()
        .expect("impacted_callers 配列")
        .iter()
        .filter_map(|c| c["path"].as_str())
        .collect();
    assert_eq!(
        impacted_paths.len(),
        2,
        "fallback 設定下では両 caller が impacted_callers に流れるべき: {impacted_paths:?}"
    );
    assert!(
        impacted_paths
            .iter()
            .any(|p| p.ends_with("CallerExact.php")),
        "fallback 下でも ExactOwner caller は残る: {impacted_paths:?}"
    );
    assert!(
        impacted_paths.iter().any(|p| p.ends_with("CallerBare.php")),
        "fallback 下では BareNameOnly caller も impacted_callers に出る: {impacted_paths:?}"
    );
    assert!(
        impact["low_confidence_callers"].as_array().is_none()
            || impact["low_confidence_callers"]
                .as_array()
                .unwrap()
                .is_empty(),
        "fallback 下では low_confidence_callers は空 (skip_serializing_if で省略) のはず: {impact:?}"
    );
}

/// **削除のみの変更** (context 付き diff) で、削除された object literal メンバーを使う
/// 呼び出し元が影響先として検出されること。
///
/// astro-sight 自身の diff 生成は context 3 行なので、行削除だけの hunk でも
/// `new_count > 0` になる。旧実装の context-only フィルタは「symbol range 内に `+` 行が
/// 無い」だけを見ていたため、削除と重なった**全**シンボルが捨てられ、`context --git` が
/// `{"changes":[]}` を返していた。利用中のメンバー削除では review / api / dead-code が
/// すべて無音になり、実行時に落ちる破壊的変更が Stop hook を素通りする。
///
/// unit テストが `new_count: 0` (= `-U0` でしか出ない形) で書かれていたためこの乖離が
/// 検出されていなかった。ここでは実際に `git` が生成する diff を通す。
#[test]
fn context_git_detects_deletion_only_change() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.create_dir_all("src");
    repo.write(
        "src/config.ts",
        "// header\n\
// header\n\
// header\n\
export const config = {\n\
  keep: () => 1,\n\
  doomed: () => 2,\n\
};\n\
// footer\n\
// footer\n\
// footer\n",
    );
    repo.write(
        "src/app.ts",
        "import { config } from \"./config\";\n\
export function run(): number {\n\
  return config.keep();\n\
}\n",
    );
    repo.commit_all("init");

    // `doomed` の 1 行だけを削除する (追加行なし)。
    repo.write(
        "src/config.ts",
        "// header\n\
// header\n\
// header\n\
export const config = {\n\
  keep: () => 1,\n\
};\n\
// footer\n\
// footer\n\
// footer\n",
    );

    let json = repo.run_json("context", &["--git"]);
    let changes = json["changes"].as_array().expect("changes array");
    assert!(
        !changes.is_empty(),
        "削除のみの変更でも changes が空にならないこと: {json}"
    );
    let affected: Vec<String> = changes
        .iter()
        .flat_map(|c| {
            c["affected_symbols"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .map(|s| s["name"].as_str().unwrap_or_default().to_string())
        .collect();
    assert!(
        affected.iter().any(|n| n == "config"),
        "削除と重なる `config` が affected に残ること: {affected:?}"
    );
}

/// turbofish 付きメソッド呼び出し `s.fetch::<u32>()` は impact の caller として列挙する。
///
/// `call_expression > generic_function > field_expression` と祖父が `generic_function` に
/// なるため、旧実装は同名フィールドへのアクセスと同じ扱いで caller から落としていた
/// (シグネチャを変えても呼び出し側の更新漏れが検出されない)。
/// 対照: 同名フィールドの宣言とアクセス (`holder.rs`、`Store` も参照して owner 名による
/// 絞り込みを通過させている) は従来どおり caller に含めない。
#[test]
fn context_rust_turbofish_method_call_is_impacted_caller() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "pub mod holder;\npub mod store;\npub mod user;\n",
    )
    .unwrap();
    // 変更後の内容 (fetch に引数を追加)
    std::fs::write(
        root.join("src/store.rs"),
        "pub struct Store;\n\
         impl Store {\n\
         \x20   pub fn fetch<T: Default>(&self, n: u32) -> T { let _ = n; T::default() }\n\
         }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/user.rs"),
        "use crate::store::Store;\npub fn run(s: &Store) -> u32 {\n    s.fetch::<u32>()\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/holder.rs"),
        "use crate::store::Store;\n\
         pub struct Holder { pub fetch: u32 }\n\
         pub fn read(h: &Holder, _s: &Store) -> u32 {\n\
         \x20   h.fetch\n\
         }\n",
    )
    .unwrap();

    let diff = "diff --git a/src/store.rs b/src/store.rs\n\
--- a/src/store.rs\n\
+++ b/src/store.rs\n\
@@ -1,4 +1,4 @@\n\
 pub struct Store;\n\
 impl Store {\n\
-    pub fn fetch<T: Default>(&self) -> T { T::default() }\n\
+    pub fn fetch<T: Default>(&self, n: u32) -> T { let _ = n; T::default() }\n\
 }\n";
    let diff_path = root.join("changes.patch");
    std::fs::write(&diff_path, diff).unwrap();

    let output = cargo_bin()
        .args([
            "context",
            "--dir",
            root.to_str().unwrap(),
            "--diff-file",
            diff_path.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run context");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let caller_paths: Vec<&str> = json["changes"]
        .as_array()
        .expect("changes 配列")
        .iter()
        .flat_map(|change| change["impacted_callers"].as_array().into_iter().flatten())
        .filter_map(|caller| caller["path"].as_str())
        .collect();
    assert!(
        caller_paths.contains(&"src/user.rs"),
        "turbofish 付き呼び出しは caller: {json}"
    );
    assert!(
        !caller_paths.contains(&"src/holder.rs"),
        "対照: 同名フィールドの宣言・アクセスは caller ではない: {json}"
    );
}
