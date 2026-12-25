//! `imports` に出る書き方と、`metrics` の依存の数 (Issue #894)。

use super::support::*;

/// `imports --path` の、依存先と種類。
fn imports(repo: &TestRepo, path: &str) -> Vec<(String, String)> {
    let output = cargo_bin()
        .args(["imports", "--path"])
        .arg(repo.path(path))
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let text = |edge: &serde_json::Value, key: &str| edge[key].as_str().unwrap().to_owned();
    let edges = json["imports"].as_array().unwrap().iter();
    edges
        .map(|edge| (text(edge, "src"), text(edge, "kind")))
        .collect()
}

#[test]
fn imports_lists_reexports_and_static_requires() {
    for (path, source, expected) in [
        (
            "index.ts",
            "import legacy = require('./legacy');\nexport { convert } from './rates';\nexport * from './b';\n",
            &[
                ("./legacy", "require"),
                ("./rates", "reexport"),
                ("./b", "reexport"),
            ][..],
        ),
        (
            "index.js",
            "export { convert } from './rates.js';\nimport { a } from './a.js';\n",
            &[("./rates.js", "reexport"), ("./a.js", "import")],
        ),
        (
            "index.php",
            "<?php\nrequire 'bootstrap.php';\ninclude_once('helpers.php');\nrequire_once __DIR__ . '/vendor/autoload.php';\nrequire \"$dir/x.php\";\nuse App\\Kernel;\n",
            &[
                ("bootstrap.php", "require"),
                ("helpers.php", "include"),
                ("App\\Kernel", "use"),
            ],
        ),
        (
            "index.rb",
            "require \"json\"\nrequire \"plugins/#{name}_plugin\"\n",
            &[("json", "require")],
        ),
        (
            "index.rs",
            "extern crate alloc;\nuse std::fmt;\n",
            &[("alloc", "use"), ("std::fmt", "use")],
        ),
        (
            "index.py",
            "from __future__ import annotations\nimport os\n",
            &[("os", "import")],
        ),
    ] {
        let repo = TestRepo::new();
        repo.write(path, source);
        let expected: Vec<_> = expected
            .iter()
            .map(|(source, kind)| ((*source).to_owned(), (*kind).to_owned()))
            .collect();
        assert_eq!(imports(&repo, path), expected, "{path}");
    }
}

#[test]
fn metrics_counts_each_static_import_once() {
    let repo = TestRepo::new();
    repo.write(
        "index.ts",
        "import legacy = require('./legacy');\nexport { convert } from './rates';\n\nconsole.log(legacy.old());\n",
    );
    repo.write("legacy.ts", "export function old() {}\n");
    repo.write("rates.ts", "export function convert() {}\n");
    let metrics = repo.run_json("metrics", &[]);
    let edges: Vec<_> = metrics["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| {
            let evidence = edge["evidence"].as_array().unwrap();
            assert_eq!(evidence.len(), 1, "{edge}");
            (
                edge["to"].as_str().unwrap(),
                evidence[0]["kind"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(edges, [("legacy.ts", "require"), ("rates.ts", "reexport")]);
    let summary = &metrics["resolution_summary"];
    assert_eq!(summary["static_imports"], 2, "{summary}");
    assert_eq!(summary["all_static_imports_resolved"], true, "{summary}");
}

/// 実行するまで決まらない依存先は、辺にせずに申告する。
#[test]
fn metrics_reports_interpolated_ruby_requires() {
    let repo = TestRepo::new();
    repo.write(
        "main.rb",
        "require_relative \"lib\"\nrequire_relative \"plugins/#{ARGV[0]}\"\n",
    );
    repo.write("lib.rb", "def run; end\n");
    let metrics = repo.run_json("metrics", &[]);
    assert_eq!(metrics["edges"].as_array().unwrap().len(), 1, "{metrics}");
    let summary = &metrics["resolution_summary"];
    assert_eq!(summary["dynamic_imports"], 1, "{summary}");
    assert_eq!(summary["all_static_imports_resolved"], false, "{summary}");
}
