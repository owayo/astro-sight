//! `.pyw` (Windows の画面を持つスクリプト) を、`.py` と同じに解析する (Issue #895)。

use super::support::*;

const RATES: &str = "def convert(value):\n    return value\n\n\ndef keep():\n    return 1\n";
const REPORT: &str = "from rates import convert\n\nprint(convert(1))\n";

/// `rates.py` の関数を `user` のファイルから使うリポジトリ。
fn rates_used_from(user: &str) -> TestRepo {
    let repo = TestRepo::new();
    repo.write("rates.py", RATES);
    repo.write(user, REPORT);
    repo.init_git();
    repo.commit_all("base");
    repo
}

/// `review --hook` の終了コードと、`api` の `bucket` にある名前。
fn hook(repo: &TestRepo, bucket: &str) -> (Option<i32>, Vec<String>) {
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    // 何も出なければ、標準エラーは空になる。
    let json: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap_or_default();
    let names = json["api"][bucket].as_array().into_iter().flatten();
    let names = names.map(|change| change["n"].as_str().unwrap().to_owned());
    (output.status.code(), names.collect())
}

#[test]
fn pyw_files_use_functions_like_py_files() {
    for user in ["report.py", "report.pyw"] {
        let repo = rates_used_from(user);

        let references = repo.run_json("refs", &["--name", "convert"]);
        let references = references["refs"].as_array().unwrap();
        assert_eq!(
            references.iter().filter(|r| r["path"] == user).count(),
            2,
            "{user}"
        );
        let dead = repo.run_json("dead-code", &[]);
        let dead: Vec<_> = dead["dead_symbols"].as_array().unwrap().iter().collect();
        assert!(
            dead.iter().all(|symbol| symbol["name"] != "convert"),
            "{user}: {dead:?}"
        );

        repo.write("rates.py", RATES.replace("(value)", "(value, rate)"));
        let output = cargo_bin()
            .args(["impact", "--git", "--dir"])
            .arg(repo.root())
            .output()
            .unwrap();
        let impact = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{user}: {impact}");
        assert!(
            impact.contains(&format!("{user}:3 [convert]")),
            "{user}: {impact}"
        );

        // `keep` は、どこからも使わない。
        repo.write("rates.py", "");
        assert_eq!(
            hook(&repo, "rm"),
            (Some(1), vec!["convert".to_owned()]),
            "{user}"
        );
        let (_, dead) = hook(&repo, "rm_dead");
        assert_eq!(dead, ["keep"], "{user}");
    }
}

/// root に置いたスクリプトの関数は、公開 API とみなさない。同じ名前を使うほかのファイルがあっても止めない。
#[test]
fn functions_of_a_pyw_script_are_not_public_api() {
    for script in ["app.py", "app.pyw"] {
        let repo = TestRepo::new();
        repo.write(script, "def show(title):\n    print(title)\n");
        repo.write("other.py", "def run(show):\n    show('a')\n");
        repo.init_git();
        repo.commit_all("base");
        repo.write(script, "print('a')\n");
        assert_eq!(hook(&repo, "rm"), (Some(0), Vec::new()), "{script}");
    }
}
