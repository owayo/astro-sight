//! Kotlin の `fun interface` を、普通の `interface` と同じに扱う (Issue #899)。

use super::support::*;

fn repo(declaration: &str) -> TestRepo {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write(
        "Parser.kt",
        format!("package demo\n\n{declaration} Parser {{\n    fun parse(text: String): Int\n}}\n"),
    );
    repo.write(
        "Use.kt",
        "package app\n\nimport demo.Parser\n\nfun run(parser: Parser): Int = parser.parse(\"a\")\n",
    );
    repo.commit_all("before");
    repo
}

/// `Parser.kt` の `from` を `to` に変えた後の、`impact` の終了コードと `review --hook` の出力。
fn change(declaration: &str, from: &str, to: &str) -> (Option<i32>, String) {
    let repo = repo(declaration);
    let source = std::fs::read_to_string(repo.path("Parser.kt")).unwrap();
    repo.write("Parser.kt", source.replace(from, to));
    let run = |args: &[&str]| {
        let output = cargo_bin()
            .args(args)
            .args(["--git", "--dir"])
            .arg(repo.root())
            .output()
            .unwrap();
        (
            output.status.code(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    let (impact, _) = run(&["impact"]);
    let (hook, text) = run(&["review", "--hook"]);
    assert_eq!(hook, Some(1), "{text}");
    (impact, text.replace("fun interface", "interface"))
}

#[test]
fn fun_interface_is_treated_like_an_interface() {
    let output = cargo_bin()
        .args(["symbols", "--no-cache", "--path"])
        .arg(repo("public fun interface").path("Parser.kt"))
        .output()
        .unwrap();
    let symbols: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let names: Vec<_> = symbols["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|symbol| (symbol["name"].as_str().unwrap(), symbol["cn"].as_str()))
        .collect();
    assert_eq!(names, [("Parser", None), ("parse", Some("Parser"))]);
    assert!(symbols.get("diagnostics").is_none(), "{symbols}");

    for (from, to, expected) in [
        ("Parser", "Reader", "\"rm\""),
        ("text: String", "text: String, base: Int", "\"impacts\""),
    ] {
        let plain = change("interface", from, to);
        assert!(plain.1.contains(expected), "{}", plain.1);
        assert_eq!(change("fun interface", from, to), plain);
    }
}
