use super::support::{TestRepo, cargo_bin};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run(repo: &TestRepo, command: &str, args: &[&str]) -> Output {
    cargo_bin()
        .env("CARGO_HOME", cargo_home(repo))
        .arg(command)
        .arg("--dir")
        .arg(repo.root())
        .args(args)
        .output()
        .unwrap()
}

fn cargo_home(repo: &TestRepo) -> PathBuf {
    repo.root()
        .ancestors()
        .skip(1)
        .map(|dir| dir.join(".cargo"))
        .find(|dir| dir.join("config.toml").is_file() || dir.join("config").is_file())
        .unwrap_or_else(|| repo.path(".cargo"))
}

fn json_output(repo: &TestRepo, command: &str, args: &[&str]) -> Value {
    let result = run(repo, command, args);
    assert!(result.status.success(), "{command}: {result:?}");
    serde_json::from_slice(&result.stdout).unwrap()
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    let mut digest = String::new();
    for byte in bytes.as_ref() {
        write!(digest, "{byte:02x}").unwrap();
    }
    digest
}

fn write_evidence(repo: &TestRepo, path: &Path, source: &[u8]) -> Value {
    let git = Command::new("git")
        .current_dir(repo.root())
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert!(git.status.success());
    let mut tree = Sha256::new();
    tree.update(b"main.rs\0");
    tree.update(Sha256::digest(source));
    let home = cargo_home(repo);
    let mut configs = serde_json::Map::new();
    for name in ["config", "config.toml"] {
        if let Ok(bytes) = astro_sight::engine::parser::read_file(
            camino::Utf8Path::from_path(&home.join(name)).unwrap(),
        ) {
            configs.insert(
                format!("home/{name}"),
                json!(hex(Sha256::digest(bytes.as_bytes()))),
            );
        }
    }
    let scope = json!({
        "compiler": "rustc 1.100.0", "target": "x86_64-unknown-linux-gnu",
        "package": "sample", "binary": "sample", "features": ["fast"], "profile": "check",
        "cargo_configs": configs
    });
    let export = json!({
        "schema": 1, "base_commit": String::from_utf8(git.stdout).unwrap().trim(),
        "worktree_sha256": hex(tree.finalize()), "scope": scope, "sites": []
    });
    std::fs::write(path, serde_json::to_vec(&export).unwrap()).unwrap();
    scope
}

#[test]
fn rust_type_evidence_scope_reaches_json_impact_and_hook() {
    let repo = TestRepo::new();
    repo.init_git();
    let before = b"fn main() {}\n".as_slice();
    let after = b"fn main() { let _ = 1; }\n".as_slice();
    repo.write("main.rs", before);
    repo.commit_all("base");
    let scratch = tempfile::tempdir().unwrap();
    let evidence = scratch.path().join("evidence.json");
    let path = evidence.to_str().unwrap();

    for source in [before, after] {
        repo.write("main.rs", source);
        let scope = write_evidence(&repo, &evidence, source);
        let flags = ["--git", "--rust-type-evidence", path];
        for command in ["context", "review"] {
            let plain = json_output(&repo, command, &["--git"]);
            let plain = plain.get("impact").unwrap_or(&plain);
            assert!(plain.get("rust_type_evidence").is_none());
            let typed = json_output(&repo, command, &flags);
            let graph = typed.get("impact").unwrap_or(&typed);
            assert_eq!(graph["rust_type_evidence"], scope, "{command}: {typed}");
            assert_eq!(graph["changes"], plain["changes"]);
        }
        let pretty = json_output(
            &repo,
            "context",
            &["--pretty", "--git", "--rust-type-evidence", path],
        );
        assert_eq!(pretty["rust_type_evidence"], scope);

        let impact = run(&repo, "impact", &flags);
        assert!(impact.status.success(), "{impact:?}");
        let stderr = std::str::from_utf8(&impact.stderr).unwrap();
        let reported: Value =
            serde_json::from_str(stderr.trim().strip_prefix("Rust type evidence: ").unwrap())
                .unwrap();
        assert_eq!(reported, scope);
        assert!(run(&repo, "impact", &["--git"]).stderr.is_empty());

        let hook = run(
            &repo,
            "review",
            &["--git", "--hook", "--rust-type-evidence", path],
        );
        assert!(hook.status.success(), "{hook:?}");
        let payload: Value = serde_json::from_slice(&hook.stderr).unwrap();
        assert_eq!(payload["rust_type_evidence"], scope, "{payload}");
        assert_eq!(payload["blocking_categories"], json!([]));
    }
}

#[test]
fn rust_type_evidence_rejects_stale_worktrees_and_other_inputs() {
    let repo = TestRepo::new();
    repo.init_git();
    let source = b"fn main() {}\n";
    repo.write("main.rs", source);
    repo.commit_all("base");
    let scratch = tempfile::tempdir().unwrap();
    let evidence = scratch.path().join("evidence.json");
    write_evidence(&repo, &evidence, source);
    let path = evidence.to_str().unwrap();
    // このファイルは git diff に現れないが、Rust コンパイラは読み得る。
    repo.write("other.rs", "pub struct Added;\n");
    for command in ["context", "impact", "review"] {
        let stale = run(&repo, command, &["--git", "--rust-type-evidence", path]);
        assert!(!stale.status.success(), "{command}");
        let err: Value = serde_json::from_slice(&stale.stdout).unwrap();
        assert_eq!(err["error"]["code"], "INVALID_REQUEST", "{err}");
        assert!(
            err["error"]["message"]
                .as_str()
                .unwrap()
                .contains("worktree"),
            "{err}"
        );
        for flags in [vec!["--staged", "--git"], vec![]] {
            let mut flags = flags;
            flags.extend(["--rust-type-evidence", path]);
            let rejected = run(&repo, command, &flags);
            assert_eq!(rejected.status.code(), Some(2), "{command}: {rejected:?}");
            assert!(String::from_utf8_lossy(&rejected.stderr).contains("--rust-type-evidence"));
        }
    }
}
