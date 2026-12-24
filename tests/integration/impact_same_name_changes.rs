//! 同じ名前の宣言を、別々のファイルで同時に変えたときの impact (Issue #849)。

use super::support::*;

/// 別々のファイルに置いた関数とメソッド。`{params}` と `{body}` を、変更の前後で入れ替える。
struct Language {
    extension: &'static str,
    function: &'static str,
    method: &'static str,
    /// 関数を呼ぶファイルと、呼び出しの行。
    caller: (&'static str, usize),
    /// メソッドの所属するクラスの名前を書かずに、同名のものを呼ぶファイル。
    unrelated: &'static str,
    params: [&'static str; 2],
}

const LANGUAGES: [Language; 7] = [
    Language {
        extension: "ts",
        function: "export function convert({params}) {\n  return amount;\n}\n",
        method: "export class Rates {\n  convert({params}) {\n    return amount;\n  }\n}\n",
        caller: (
            "import { convert } from './convert';\n\nconsole.log(convert(1));\n",
            3,
        ),
        unrelated: "export function show(value: any) {\n  return value.convert(1);\n}\n",
        params: ["amount: number", "amount: number, percent: number"],
    },
    Language {
        extension: "java",
        function: "class Convert {\n    static int convert({params}) {\n        return amount;\n    }\n}\n",
        method: "class Rates {\n    int convert({params}) {\n        return amount;\n    }\n}\n",
        caller: (
            "class Report {\n    int run() {\n        return Convert.convert(1);\n    }\n}\n",
            3,
        ),
        unrelated: "class Show {\n    int run(Other value) {\n        return value.convert(1);\n    }\n}\n",
        params: ["int amount", "int amount, int percent"],
    },
    Language {
        extension: "php",
        function: "<?php\nfunction convert({params}) {\n    return $amount;\n}\n",
        method: "<?php\nclass Rates {\n    public function convert({params}) {\n        return $amount;\n    }\n}\n",
        caller: ("<?php\nrequire 'convert.php';\n\necho convert(1);\n", 4),
        unrelated: "<?php\nfunction show(Other $value) {\n    return $value->convert(1);\n}\n",
        params: ["$amount", "$amount, $percent"],
    },
    Language {
        extension: "rb",
        function: "def convert({params})\n  amount\nend\n",
        method: "class Rates\n  def convert({params})\n    amount\n  end\nend\n",
        caller: ("require_relative 'convert'\n\nputs convert(1)\n", 3),
        unrelated: "def show(value)\n  value.convert(1)\nend\n",
        params: ["amount", "amount, percent"],
    },
    Language {
        extension: "swift",
        function: "public func convert({params}) -> Int {\n    return amount\n}\n",
        method: "public class Rates {\n    public func convert({params}) -> Int {\n        return amount\n    }\n}\n",
        caller: ("func report() -> Int {\n    return convert(1)\n}\n", 2),
        unrelated: "func show(value: Other) -> Int {\n    return value.convert(1)\n}\n",
        params: ["_ amount: Int", "_ amount: Int, _ percent: Int"],
    },
    Language {
        extension: "kt",
        function: "fun convert({params}): Int {\n    return amount\n}\n",
        method: "class Rates {\n    fun convert({params}): Int {\n        return amount\n    }\n}\n",
        caller: ("fun report(): Int {\n    return convert(1)\n}\n", 2),
        unrelated: "fun show(value: Other): Int {\n    return value.convert(1)\n}\n",
        params: ["amount: Int", "amount: Int, percent: Int"],
    },
    Language {
        extension: "cs",
        function: "static class Convert {\n    public static int convert({params}) {\n        return amount;\n    }\n}\n",
        method: "class Rates {\n    public int convert({params}) {\n        return amount;\n    }\n}\n",
        caller: (
            "class Report {\n    int Run() {\n        return Convert.convert(1);\n    }\n}\n",
            3,
        ),
        unrelated: "class Show {\n    int Run(Other value) {\n        return value.convert(1);\n    }\n}\n",
        params: ["int amount", "int amount, int percent"],
    },
];

/// `impact` の終了コードと、変えたファイルごとの未解決の行。
fn unresolved(repo: &TestRepo) -> (Option<i32>, Vec<String>) {
    let output = cargo_bin()
        .args(["impact", "--dir"])
        .arg(repo.root())
        .arg("--git")
        .output()
        .unwrap();
    let mut changed = String::new();
    let mut rows = Vec::new();
    for line in String::from_utf8_lossy(&output.stderr).lines() {
        if let Some((file, _)) = line.split_once(" changed [") {
            changed = file.to_owned();
        } else if let Some(row) = line.trim().strip_prefix("→ ") {
            let place = row.split(" [").next().unwrap_or(row);
            rows.push(format!("{changed} → {place}"));
        }
    }
    rows.sort();
    (output.status.code(), rows)
}

/// 関数の呼び出しは、別のファイルの同名のメソッドも変えたからといって消えない。
#[test]
fn impact_keeps_function_callers_when_a_method_of_the_same_name_also_changes() {
    for language in &LANGUAGES {
        let extension = language.extension;
        let repo = TestRepo::new();
        let [before, after] = language.params;
        // メソッドのファイルが、差分の中で関数より先にも後にも来るようにする。
        let [function, first, last] =
            ["convert", "a_rates", "z_rates"].map(|name| format!("{name}.{extension}"));
        for method in [&first, &last] {
            repo.write(method, language.method.replace("{params}", before));
        }
        repo.write(&function, language.function.replace("{params}", before));
        let report = format!("report.{extension}");
        repo.write(&report, language.caller.0);
        repo.write(format!("show.{extension}"), language.unrelated);
        repo.init_git();
        repo.commit_all("base");

        let caller = format!("{function} → {report}:{}", language.caller.1);
        repo.write(&function, language.function.replace("{params}", after));
        let alone = unresolved(&repo);
        assert!(alone.1.contains(&caller), "{extension}: {alone:?}");
        for method in [&first, &last] {
            repo.write(method, language.method.replace("{params}", after));
            let both = unresolved(&repo);
            assert_eq!(both, alone, "{extension}: {method}");
        }

        // 所属するクラスの名前が無いファイルの呼び出しは、メソッドの影響に出ない。
        repo.write(&function, language.function.replace("{params}", before));
        assert_eq!(unresolved(&repo), (Some(0), vec![]), "{extension}");
    }
}

/// インターフェースと実装をまとめて変えると、それぞれの呼び出しが、それぞれの宣言の影響に出る。
#[test]
fn impact_matches_callers_with_the_type_that_declares_each_method() {
    let repo = TestRepo::new();
    let files = [
        (
            "Store.java",
            "interface Store {\n    void save({params});\n}\n",
        ),
        (
            "FileStore.java",
            "class FileStore implements Store {\n    public void save({params}) {\n    }\n}\n",
        ),
        (
            "MemoryStore.java",
            "class MemoryStore implements Store {\n    public void save({params}) {\n    }\n}\n",
        ),
    ];
    for (path, source) in files {
        repo.write(path, source.replace("{params}", "String key"));
    }
    repo.write(
        "App.java",
        "class App {\n    void run(Store store) {\n        store.save(\"a\");\n    }\n}\n",
    );
    repo.write(
        "Tool.java",
        "class Tool {\n    void run() {\n        new FileStore().save(\"a\");\n    }\n}\n",
    );
    repo.init_git();
    repo.commit_all("base");
    for (path, source) in files {
        repo.write(path, source.replace("{params}", "String key, int ttl"));
    }
    assert_eq!(
        unresolved(&repo),
        (
            Some(1),
            vec![
                "FileStore.java → Tool.java:3".to_owned(),
                "Store.java → App.java:3".to_owned(),
            ]
        )
    );
}
