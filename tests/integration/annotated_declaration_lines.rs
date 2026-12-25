//! 注釈の付いた宣言の行を、`symbols`・`dead-code`・`refs` でそろえる (Issue #896)。

use super::support::*;

/// 注釈を 2 行付けたメソッドとクラスで、`symbols` の行が、`refs` の定義の行と一致する。
#[test]
fn symbols_and_refs_report_the_same_line_of_annotated_declarations() {
    for (path, source, names) in [
        (
            "Page.java",
            "@Deprecated\n@Marker\npublic class Page {\n    @Deprecated\n    @SuppressWarnings(\"unused\")\n    public String render() { return \"\"; }\n    @Marker public String plain() { return \"\"; }\n}\n",
            &["Page", "render", "plain"][..],
        ),
        (
            "Page.kt",
            "@Marker\n@Other\nclass Page {\n    @Marker\n    @Other\n    fun render(): String = \"\"\n}\n",
            &["Page", "render"],
        ),
        (
            "Page.cs",
            "[Obsolete]\n[Marker]\npublic class Page {\n    [Obsolete]\n    [Marker]\n    public string Render() { return \"\"; }\n}\n",
            &["Page", "Render"],
        ),
        (
            "Page.swift",
            "@objc\n@MainActor\nclass Page {\n    @objc\n    @discardableResult\n    func render() -> String { return \"\" }\n}\n",
            &["Page", "render"],
        ),
        (
            "Page.php",
            "<?php\n#[A]\n#[B]\nclass Page {\n    #[A]\n    #[B]\n    public function render() { return \"\"; }\n}\n",
            &["Page", "render"],
        ),
        (
            "page.ts",
            "@sealed\n@frozen\nclass Page {\n    @a\n    @b\n    render() { return \"\"; }\n}\n",
            &["Page", "render"],
        ),
        (
            "page.py",
            "@first\n@second\nclass Page:\n    @first\n    @second\n    def render(self):\n        return \"\"\n",
            &["Page", "render"],
        ),
        (
            "page.rs",
            "#[a]\n#[b]\npub struct Page;\nimpl Page {\n    #[a]\n    #[b]\n    pub fn render() {}\n}\n",
            &["Page", "render"],
        ),
        (
            "page.c",
            "static int\nrender(void)\n{\n    return 1;\n}\n",
            &["render"],
        ),
    ] {
        let repo = TestRepo::new();
        repo.write(path, source);
        let output = cargo_bin()
            .args(["symbols", "--no-cache", "--path"])
            .arg(repo.path(path))
            .output()
            .unwrap();
        let symbols: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        for name in names {
            let symbols = symbols["symbols"].as_array().unwrap().iter();
            let mut lines = symbols
                .filter(|symbol| symbol["name"] == *name)
                .map(|symbol| symbol["ln"].as_u64().unwrap());
            let refs = repo.run_json("refs", &["--name", name]);
            let refs = refs["refs"].as_array().unwrap().iter();
            let definitions: Vec<_> = refs
                .filter(|found| found["kind"] == "def")
                .map(|found| found["ln"].as_u64().unwrap())
                .collect();
            assert!(
                lines.any(|line| definitions == [line]),
                "{path}: {name}: {definitions:?}"
            );
        }
    }
}

/// `src/Page.java` の、使っていないメソッドの見出しか本体を変えた後の、`review --hook` の `dead` の行。
fn dead_line(before: &str, after: &str) -> Option<u64> {
    let source = |method: &str| {
        format!(
            "package demo;\n\npublic class Page {{\n{method}\n    public int used() {{ return 1; }}\n}}\n"
        )
    };
    let repo = TestRepo::new();
    repo.init_git();
    repo.create_dir_all("src");
    repo.write("src/Page.java", source(before));
    repo.write(
        "src/Main.java",
        "package demo;\n\nclass Main {\n    int run(Page page) { return page.used(); }\n}\n",
    );
    repo.commit_all("before");
    let all = repo.run_json("dead-code", &[]);
    let all = all["dead_symbols"].as_array().unwrap().iter();
    let expected: Vec<_> = all
        .filter(|dead| dead["name"] == "Page.render")
        .map(|dead| dead["line"].as_u64())
        .collect();
    repo.write("src/Page.java", source(after));
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    let hook: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap_or_default();
    let line = hook["dead"].as_array()?.first()?["l"].as_u64();
    // 行は、全体を調べる `dead-code` と同じになる。
    assert_eq!(expected, [line], "{hook}");
    line
}

/// 注釈か宣言の行に触れたときだけ、使っていないメソッドを `dead` に出す。
#[test]
fn hook_reports_dead_methods_when_their_annotated_header_is_touched() {
    let method = |annotation: &str, header: &str, body: &str| {
        format!(
            "    @SuppressWarnings(\"{annotation}\")\n    {header} {{\n        return {body};\n    }}"
        )
    };
    let before = method("unused", "public String render()", "\"\"");
    for (after, expected) in [
        (
            method("unused", "public final String render()", "\"\""),
            Some(4),
        ),
        (method("all", "public String render()", "\"\""), Some(4)),
        (method("unused", "public String render()", "\"a\""), None),
    ] {
        assert_eq!(dead_line(&before, &after), expected, "{after}");
    }
    // 対照: 注釈の無いメソッド。
    let plain = |header: &str| format!("    {header} {{ return \"\"; }}");
    let (before, after) = ("public String render()", "public final String render()");
    assert_eq!(dead_line(&plain(before), &plain(after)), Some(3));
}
