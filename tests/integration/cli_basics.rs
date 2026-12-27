//! CLI の基本挙動 (exit status / 出力形式 / doctor / init / skill / batch) の統合テスト。

#[allow(unused_imports)]
use super::support::*;
#[allow(unused_imports)]
use std::process::{Command, Stdio};

#[test]
fn refs_and_symbols_help_explain_zero_based_positions() {
    for (command, column) in [("refs", "col"), ("symbols", "column")] {
        let output = cargo_bin().args([command, "--help"]).output().unwrap();
        assert!(output.status.success());
        let help = String::from_utf8(output.stdout).unwrap();
        assert!(
            help.contains("zero-based") && help.contains("ln") && help.contains(column),
            "{command} help: {help}"
        );
    }
}

#[cfg(any(unix, windows))]
#[test]
fn symbols_dir_reports_non_utf8_sources() {
    use std::ffi::OsString;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStringExt;
    #[cfg(windows)]
    use std::os::windows::ffi::OsStringExt;

    #[cfg(unix)]
    let invalid = OsString::from_vec(vec![0xff]);
    #[cfg(windows)]
    let invalid = OsString::from_wide(&[0xdcff]);
    let mut name = OsString::from("bad-");
    name.push(invalid);
    let script = std::path::PathBuf::from(name);

    let repo = TestRepo::new();
    repo.write("good.py", "def visible(): pass\n");
    repo.write("generated.py", "# @generated\ndef ignored(): pass\n");
    let non_utf8_created = match std::fs::write(
        repo.path(script.with_extension("py")),
        "def hidden(): pass\n",
    ) {
        Ok(()) => true,
        // APFS などでファイル名自体が拒否されたときだけ、通常名と生成物を検査する。
        #[cfg(target_os = "macos")]
        Err(error) if error.raw_os_error() == Some(libc::EILSEQ) => false,
        Err(error) => panic!("failed to write non-UTF-8 fixture: {error}"),
    };
    if non_utf8_created {
        repo.write(&script, "#!/usr/bin/env python3\ndef script(): pass\n");
        repo.write(script.with_extension("txt"), "not code\n");
    }

    let output = cargo_bin()
        .args(["symbols", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let rows: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0]["path"], "good.py");
    assert_eq!(rows[0]["symbols"][0]["name"], "visible");
    assert_eq!(
        rows[1]["skipped"]["paths"],
        serde_json::json!(["generated.py"])
    );
    if !non_utf8_created {
        assert!(rows[1].get("truncations").is_none(), "{rows:?}");
        return;
    }
    let failures = &rows[1]["truncations"];
    assert_eq!(failures[0]["reason"], "source_analysis_failed", "{rows:?}");
    let message = failures[0]["message"].as_str().unwrap();
    assert!(
        message.contains("2 file") && message.contains("non-UTF-8"),
        "{message}"
    );

    // 通常名も生成物も残っていないときは、未解析の申告だけを出す。
    repo.remove_file("good.py");
    repo.remove_file("generated.py");
    repo.remove_file(script.with_extension("py"));
    let trailer = repo.run_json("symbols", &[]);
    assert!(
        trailer["truncations"][0]["message"]
            .as_str()
            .unwrap()
            .contains("1 file"),
        "{trailer}"
    );
}

#[test]
fn cli_suppresses_broken_pipe_when_stdout_reader_drops() {
    let mut child = cargo_bin()
        .args(["symbols", "--dir", "src", "--glob", "**/*.rs"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn command");

    // パイプ先が head 等で先に終了した状況を再現する。
    drop(child.stdout.take());

    let output = child.wait_with_output().expect("failed to wait command");
    assert!(
        output.status.success(),
        "command should treat broken stdout pipe as success: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("panicked at"),
        "broken pipe should not print a Rust panic: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn cli_handles_early_pipe_close_and_complete_toon_output() {
    use std::io::{BufRead, BufReader};

    let repo = TestRepo::new();
    let source: String = (1..=5000)
        .map(|i| format!("fn example_{i}() {{}}\n"))
        .collect();
    repo.write("sample.rs", source);
    let mut command = cargo_bin();
    command
        .current_dir(repo.root())
        .args([
            "symbols",
            "-p",
            "sample.rs",
            "--format",
            "toon",
            "--no-cache",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command.spawn().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut prefix = String::new();
    for _ in 0..2 {
        assert!(reader.read_line(&mut prefix).unwrap() > 0);
    }
    drop(reader);
    let short = child.wait_with_output().unwrap();
    assert!(
        short.status.success(),
        "{}",
        String::from_utf8_lossy(&short.stderr)
    );
    assert!(short.stderr.is_empty(), "{short:?}");

    let full = command.output().unwrap();
    assert!(
        full.status.success(),
        "{}",
        String::from_utf8_lossy(&full.stderr)
    );
    let text = String::from_utf8(full.stdout).unwrap();
    assert!(text.starts_with(&prefix));
    assert!(text.lines().last().unwrap().contains("example_5000,"));
    assert!(!text.ends_with('\n'));
}

#[cfg(target_os = "linux")]
#[test]
fn cli_reports_stdout_failure_other_than_a_closed_pipe() {
    let full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let output = cargo_bin().arg("doctor").stdout(full).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        !stderr.is_empty() && !stderr.contains("panicked at"),
        "{stderr}"
    );
}

#[test]
fn doctor_returns_json() {
    let output = cargo_bin().arg("doctor").output().expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["version"], PKG_VERSION);
    let languages = json["languages"].as_array().unwrap();
    assert_eq!(languages.len(), 17);
    assert!(languages.iter().any(|lang| lang["language"] == "zig"));
    assert!(languages.iter().any(|lang| lang["language"] == "xojo"));

    // すべての対応言語が利用可能であること
    for lang in languages {
        assert!(
            lang["available"].as_bool().unwrap(),
            "Language {:?} not available",
            lang["language"]
        );
    }
}

#[test]
fn cache_works() {
    // Run ast command twice, second should be cached
    let output1 = cargo_bin()
        .args(["ast", "--path", "src/lib.rs", "--line", "0", "--col", "0"])
        .output()
        .expect("failed to run");
    assert!(output1.status.success());

    let output2 = cargo_bin()
        .args(["ast", "--path", "src/lib.rs", "--line", "0", "--col", "0"])
        .output()
        .expect("failed to run");
    assert!(output2.status.success());

    // Both should return the same result
    assert_eq!(output1.stdout, output2.stdout);
}

#[test]
fn no_cache_flag() {
    let output = cargo_bin()
        .args([
            "ast",
            "--path",
            "src/lib.rs",
            "--line",
            "0",
            "--col",
            "0",
            "--no-cache",
        ])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert_eq!(json["lang"], "rust");
}

// ---- New tests: compact/pretty, --diff, batch, MCP ----

#[test]
fn compact_output_default() {
    let output = cargo_bin()
        .args(["symbols", "--path", "src/lib.rs"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.trim().lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "Default output should be a single compact JSON line"
    );

    // Should be valid JSON
    let _: serde_json::Value = serde_json::from_str(lines[0]).expect("should be valid JSON");
}

#[test]
fn pretty_output_flag() {
    let output = cargo_bin()
        .args(["symbols", "--pretty", "--path", "src/lib.rs"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.trim().lines().collect();
    assert!(lines.len() > 1, "Pretty output should be multi-line");

    // Should be valid JSON
    let _: serde_json::Value = serde_json::from_str(&stdout).expect("should be valid JSON");
}

#[test]
fn batch_symbols() {
    let output = cargo_bin()
        .args(["symbols", "--paths", "src/lib.rs,src/cli.rs"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.trim().lines().collect();
    assert_eq!(lines.len(), 2, "Batch should produce 2 NDJSON lines");

    for line in &lines {
        let json: serde_json::Value =
            serde_json::from_str(line).expect("each line should be valid JSON");
        assert!(json["symbols"].is_array());
    }
}

#[test]
fn batch_with_error() {
    let output = cargo_bin()
        .args(["symbols", "--paths", "src/lib.rs,nonexistent.rs"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.trim().lines().collect();
    assert_eq!(lines.len(), 2, "Batch should produce 2 NDJSON lines");

    // 1行目は正常レスポンス
    let first: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert!(first["symbols"].is_array());

    // 2行目は行内エラー
    let second: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(second["error"]["code"], "FILE_NOT_FOUND");
}

#[test]
fn batch_paths_file() {
    use std::io::Write;

    let tmp = std::env::temp_dir().join("astro_sight_paths.txt");
    let mut f = std::fs::File::create(&tmp).unwrap();
    writeln!(f, "src/lib.rs").unwrap();
    writeln!(f, "src/cli.rs").unwrap();
    drop(f);

    let output = cargo_bin()
        .args(["calls", "--paths-file", tmp.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.trim().lines().collect();
    assert_eq!(lines.len(), 2, "Batch should produce 2 NDJSON lines");

    let _ = std::fs::remove_file(&tmp);
}

// ---- init サブコマンドテスト ----

#[test]
fn init_creates_config_file() {
    let dir = tempfile::TempDir::new().unwrap();
    let config_path = dir.path().join("config.toml");

    let output = cargo_bin()
        .args(["init", "--path", config_path.to_str().unwrap()])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    assert!(config_path.exists(), "init が設定ファイルを作成すべき");

    let content = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        content.contains("debug = false"),
        "デフォルト設定を含むべき"
    );
}

// ---- skill-install サブコマンドテスト ----

#[test]
fn skill_install_unknown_target() {
    let output = cargo_bin()
        .args(["skill-install", "unknown-agent"])
        .output()
        .expect("failed to run");
    assert!(!output.status.success());

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("JSON エラー出力であるべき");
    assert!(
        json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Unknown target")
    );
}

/// init / skill-install は既存 config を必要としない早期終了コマンドのため、
/// config ロードより前に処理する。壊れた既存 config を `--config` で指していても
/// init が成功する（壊れた config の再生成手段になる）ことを検証する回帰テスト。
#[test]
fn init_does_not_require_valid_existing_config() {
    let dir = tempfile::TempDir::new().unwrap();
    let bad_config = dir.path().join("bad.toml");
    let out_config = dir.path().join("generated.toml");
    std::fs::write(&bad_config, "not valid [[[").unwrap();

    let output = cargo_bin_with_explicit_config()
        .args([
            "--config",
            bad_config.to_str().unwrap(),
            "init",
            "--path",
            out_config.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "壊れた既存 config を指していても init は成功すべき: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(out_config.exists(), "config ファイルを生成すべき");
}
