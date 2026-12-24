//! テストのファイルからの参照を影響から外す判定は、ファイル名だけで決める。

use super::support::*;

const RATES: &str = "def convert(amount):\n    return amount\n";
const CHANGED_RATES: &str = "def convert(amount, percent):\n    return amount * percent\n";
/// 呼び出しは 5 行目。
const CALLER: &str =
    "from rates import convert\n\n\ndef report(amount):\n    return convert(amount)\n";

/// `impact` の終了コードと、未解決に挙がったファイル。
fn unresolved(repo: &TestRepo) -> (Option<i32>, Vec<String>) {
    let output = cargo_bin()
        .args(["impact", "--dir"])
        .arg(repo.root())
        .arg("--git")
        .output()
        .unwrap();
    let mut files: Vec<_> = String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter_map(|line| line.trim().strip_prefix("→ "))
        .filter_map(|row| row.strip_suffix(":5 [convert]"))
        .map(str::to_owned)
        .collect();
    files.sort();
    (output.status.code(), files)
}

#[test]
fn impact_recognizes_test_files_by_name_in_any_directory() {
    let parent = tempfile::tempdir().unwrap();
    for directory in ["demo", "demo.test.app", "demo.spec.app"] {
        let directory = parent.path().join(directory);
        std::fs::create_dir(&directory).unwrap();
        let repo = TestRepo::new_in(&directory);
        repo.create_dir_all("tests");
        repo.write("rates.py", RATES);
        for caller in [
            "app.py",
            "tests/helper.py",
            "tests/test_app.py",
            "tests/app_test.py",
            "tests/conftest.py",
        ] {
            repo.write(caller, CALLER);
        }
        repo.init_git();
        repo.commit_all("base");
        repo.write("rates.py", CHANGED_RATES);
        assert_eq!(
            unresolved(&repo),
            (
                Some(1),
                vec!["app.py".to_owned(), "tests/helper.py".to_owned()]
            ),
            "{}",
            directory.display()
        );
    }
}
