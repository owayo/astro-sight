//! Python の自由関数を消したとき、別モジュールに残る同名の定義と呼び出しを区別する。

use super::support::*;

const REMOVED: &str = "import sys\n\n\ndef main():\n    print(\"tally\")\n    return 0\n\n\nif __name__ == \"__main__\":\n    sys.exit(main())\n";

/// `legacy/tally.py` をコミットしてから作業ツリーで消し、`review --git --hook` を流す。
fn remove_tally(extras: &[(&str, String)]) -> std::process::Output {
    let mut files = vec![("legacy/tally.py", REMOVED)];
    files.extend(extras.iter().map(|(path, source)| (*path, source.as_str())));
    a3_review_hook(
        |root| std::fs::remove_file(root.join("legacy/tally.py")).unwrap(),
        &files,
    )
}

#[test]
fn python_free_function_removal_reads_literal_getattr_like_attribute_access() {
    let hello = "import os\n\n\ndef main():\n    uid = getattr(os, \"getuid\", None)\n    print(\"uid:\", uid() if uid else \"-\")\n\n\nmain()\n";
    let one = "import os\n\n\ndef main():\n    return getattr(os, \"sep\", \"/\")\n";
    let two = "def main():\n    return 2\n";
    let cases = [
        (vec![("tools/hello.py", hello.to_owned())], false),
        (
            vec![
                ("tools/one.py", one.to_owned()),
                ("tools/two.py", two.to_owned()),
            ],
            false,
        ),
        // 名前が変数の getattr と、値として束縛した getattr は、今のとおり証明をやめる。
        (
            vec![("tools/hello.py", hello.replace("\"getuid\"", "NAME"))],
            true,
        ),
        (
            vec![(
                "tools/hello.py",
                hello.replace(
                    "uid = getattr(os, \"getuid\", None)",
                    "get = getattr\n    uid = get(os, \"getuid\", None)",
                ),
            )],
            true,
        ),
    ];
    let removed = serde_json::json!([{"f": "legacy/tally.py", "n": "main"}]);
    for (extras, should_block) in cases {
        let output = remove_tally(&extras);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(i32::from(should_block)),
            "{extras:?}\n{stderr}"
        );
        let hook: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        let (kept, dropped) = if should_block {
            ("rm", "rm_dead")
        } else {
            ("rm_dead", "rm")
        };
        assert_eq!(hook["api"][kept], removed, "{extras:?}\n{stderr}");
        assert!(hook["api"].get(dropped).is_none(), "{extras:?}\n{stderr}");
    }
}

const UTIL_OLD: &str = "def total(x):\n    return x\n\n\ndef keep():\n    return 1\n";
const UTIL_NEW: &str = "def keep():\n    return 1\n";

#[test]
fn python_renamed_function_distinguishes_an_independent_module_assignment() {
    let repo = TestRepo::new();
    repo.init_git();
    let declaration = "def total(x):\n    return x + 1\n";
    let caller = "from api import total\n\ndef run():\n    return total(2)\n";
    let independent = "total = 7\nassert total == 7\n";
    repo.write("api.py", declaration);
    repo.write("caller.py", caller);
    repo.write("independent.py", independent);
    repo.commit_all("baseline");
    repo.write("api.py", declaration.replace("total", "sum_values"));
    repo.write("caller.py", caller.replace("total", "sum_values"));
    repo.stage_all();
    let assert_rename = |args: &[&str], blocks| {
        let hook = cargo_bin()
            .args(["review", "--dir"])
            .arg(repo.root())
            .args(["--git", "--hook"])
            .args(args)
            .output()
            .unwrap();
        let report: serde_json::Value = serde_json::from_slice(&hook.stderr).unwrap();
        assert_eq!(hook.status.code(), Some(i32::from(blocks)), "{report}");
        assert_eq!(
            report["rename_candidates"][0]["old"]["name"], "total",
            "{report}"
        );
        assert_eq!(
            report["rename_candidates"][0]["new"]["name"], "sum_values",
            "{report}"
        );
        assert_eq!(
            report["api"]["rm"]
                .as_array()
                .is_some_and(|rm| rm.iter().any(|s| s["f"] == "api.py" && s["n"] == "total")),
            blocks,
            "{report}"
        );
    };
    assert_rename(&[], false);
    repo.write(
        "independent.py",
        "from api import total\ntotal = 7\nassert total == 7\n",
    );
    assert_rename(&[], true);
    assert_rename(&["--staged"], false);
}

#[test]
fn python_renamed_function_checks_string_users_in_the_review_snapshot() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.create_dir_all("tools");
    repo.create_dir_all("tests");
    let declaration = "def total(x):\n    return x\n";
    let caller = "from tools.util import total\n\ndef run():\n    return total(1)\n";
    let test = "from unittest import mock\n\ndef test_patch():\n    with mock.patch('tools.util.total'):\n        pass\n";
    repo.write("tools/__init__.py", "");
    repo.write("tools/util.py", declaration);
    repo.write("tools/other.py", declaration);
    repo.write("tools/run.py", caller);
    repo.write("tests/test_util.py", test);
    repo.commit_all("base");
    repo.write("tools/util.py", declaration.replace("total", "sum_values"));
    repo.write("tools/run.py", caller.replace("total", "sum_values"));
    let followed = test.replace(
        "with mock.patch('tools.util.total'):",
        "print('tools.util.total')\n    with mock.patch('tools.other.total'), mock.patch('tools.util.sum_values'):",
    );
    repo.stage_all();
    repo.write("tests/test_util.py", &followed);
    for staged_stale in [true, false] {
        if !staged_stale {
            repo.stage_all();
            repo.write("tests/test_util.py", test);
        }
        for staged in [true, false] {
            let blocks = staged == staged_stale;
            let mut args = vec!["--git"];
            if staged {
                args.push("--staged");
            }
            let hook = cargo_bin()
                .args(["review", "--hook", "--dir"])
                .arg(repo.root())
                .args(&args)
                .output()
                .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&hook.stderr).unwrap();
            assert_eq!(hook.status.code(), Some(i32::from(blocks)), "{value}");
            let rename = &value["rename_candidates"][0];
            assert_eq!(rename["old"]["name"], "total", "{value}");
            assert_eq!(rename["new"]["name"], "sum_values", "{value}");
            if blocks {
                assert_eq!(
                    value["api"]["rm"],
                    serde_json::json!([{
                        "f": "tools/util.py",
                        "n": "total",
                        "name_lookups": one_lookup("tests/test_util.py", 3, "literal"),
                    }]),
                    "{value}"
                );
            } else {
                assert!(value["api"].get("rm").is_none(), "{value}");
            }
            assert!(value["api"].get("rm_dead").is_none(), "{value}");
        }
    }
}

#[test]
fn removal_preserves_reexported_and_rebound_module_receivers() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.create_dir_all("tools");
    repo.write("tools/__init__.py", "");
    repo.write("tools/util.py", UTIL_OLD);
    repo.write("tools/other.py", UTIL_OLD);
    repo.write("bridge.py", "from tools import util as u\n");
    repo.create_dir_all("reexport");
    repo.write("reexport/__init__.py", "from tools import util as u\n");
    repo.write("reexport/u.py", UTIL_OLD);
    repo.write("report.py", "");
    repo.commit_all("base");
    repo.write("tools/util.py", UTIL_NEW);

    let control = "from tools import other as u\ndef run(): return u.total(1)\n";
    for (binding, receiver) in [
        (
            "from bridge import u\ndef other():\n    import spare.u as u\n    return u",
            "u",
        ),
        ("import bridge as b", "b.u"),
        (
            "import tools as b\nimport tools.util as target\nb.other = target",
            "b.other",
        ),
        ("from reexport import u", "u"),
        (
            "import math as u\nimport importlib\nglobals()['u'] = importlib.import_module('tools.util')",
            "u",
        ),
        (
            "import tools.util as ｕ\ndef other():\n    import math as u\n    return u.pi",
            "u",
        ),
    ] {
        repo.write(
            "report.py",
            format!("{binding}\ndef run(): return {receiver}.total(1)\n"),
        );
        repo.stage_all();
        repo.write("report.py", control);
        for (flags, bucket) in [
            (vec!["--git", "--staged"], "removed"),
            (vec!["--git"], "removed_dead"),
        ] {
            let review = repo.run_json("review", &flags);
            assert_eq!(
                review["api_changes"][bucket][0]["name"], "total",
                "{binding}: {review}"
            );
        }
    }
    let refs = repo.run_json("refs", &["--name", "total"]);
    assert!(
        refs["refs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["path"] == "report.py" && r["ln"] == 1),
        "{refs}"
    );
}

#[test]
fn removal_resolves_import_aliases_at_the_attribute_use() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.create_dir_all("tools");
    repo.write("tools/util.py", UTIL_OLD);
    repo.write("tools/other.py", "def total(value): return value\n");
    let caller = "import tools.util as u\n\ndef run():\n    return u.total(1)\n\ndef other():\n    import math as u\n    return u.pi\n";
    repo.write("report.py", caller);
    repo.commit_all("base");
    repo.write("tools/util.py", UTIL_NEW);
    repo.stage_all();
    repo.write(
        "report.py",
        caller.replace(
            "def run():\n",
            "def run():\n    from tools import other as u\n",
        ),
    );
    for (staged, blocking) in [(true, true), (false, false)] {
        let mut args = vec!["--git"];
        if staged {
            args.push("--staged");
        }
        let review = repo.run_json("review", &args);
        let bucket = if blocking { "removed" } else { "removed_dead" };
        assert_eq!(
            review["api_changes"][bucket][0]["name"], "total",
            "{review}"
        );
        let hook = cargo_bin()
            .args(["review", "--hook", "--dir"])
            .arg(repo.root())
            .args(&args)
            .output()
            .unwrap();
        let result: serde_json::Value = serde_json::from_slice(&hook.stderr).unwrap();
        assert_eq!(hook.status.code(), Some(i32::from(blocking)), "{result}");
        let bucket = if blocking { "rm" } else { "rm_dead" };
        assert_eq!(result["api"][bucket][0]["n"], "total", "{result}");
    }
    let refs = repo.run_json("refs", &["--name", "total"]);
    assert!(
        refs["refs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["path"] == "report.py" && r["ln"] == 4),
        "{refs}"
    );
}

/// 削除元と同じモジュールの、引数とローカルの代入で同じ名前を隠す関数 (変更の前後とも置く)。
const SHADOWS: &str = "\n\ndef use_param(total):\n    return total\n\n\ndef use_local():\n    total = 2\n    return total\n";

/// `tools/util.py` の `total` を消して (変更後の内容を `util_new` にして) `review --git --hook` を
/// 流し、`api.rm` に残るか (`rm_dead` に入るか) と終了コードを確かめる。ほかのファイルは
/// `extras` の内容でコミットしておき、変えない。
fn assert_total_removal(util_new: &str, extras: &[(&str, &str)], should_block: bool) {
    assert_total_removal_from(UTIL_OLD, util_new, extras, should_block);
}

fn assert_total_removal_from(
    util_old: &str,
    util_new: &str,
    extras: &[(&str, &str)],
    should_block: bool,
) {
    let mut files = vec![("tools/util.py", util_old)];
    files.extend_from_slice(extras);
    let output = a3_review_hook(
        |root| std::fs::write(root.join("tools/util.py"), util_new).unwrap(),
        &files,
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let context = format!("{util_new}\n{extras:?}\n{stderr}");
    assert_eq!(
        output.status.code(),
        Some(i32::from(should_block)),
        "{context}"
    );
    let hook: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    let (kept, dropped) = if should_block {
        ("rm", "rm_dead")
    } else {
        ("rm_dead", "rm")
    };
    let mut found = hook["api"][kept].clone();
    for one in found.as_array_mut().into_iter().flatten() {
        // 残った import の行は、`stale_imports` のテストで確かめる。
        one.as_object_mut().unwrap().remove("stale_imports");
    }
    let removed = serde_json::json!([{"f": "tools/util.py", "n": "total"}]);
    assert_eq!(found, removed, "{context}");
    assert!(hook["api"].get(dropped).is_none(), "{context}");
}

/// 関数の中で `global`・`nonlocal` の宣言なしに束縛した同じ名前は、消したモジュール関数を
/// 指さない (Issue #471)。
#[test]
fn python_free_function_removal_ignores_function_local_bindings() {
    for (util_new, report) in [
        // Issue の再現と、名前を変えた対照。
        (UTIL_NEW, "def run():\n    total = 3\n    return total\n"),
        (UTIL_NEW, "def run():\n    count = 3\n    return count\n"),
        // 引数・`for`・`with`・`except` の束縛 (それぞれ単独で) と、束縛し直さない内側の関数と、
        // async・ジェネレータ。
        (UTIL_NEW, "def run(total):\n    return total\n"),
        (
            UTIL_NEW,
            "def run():\n    for total in range(3):\n        pass\n    return total\n",
        ),
        (
            UTIL_NEW,
            "def run():\n    with open(__file__) as total:\n        return total\n",
        ),
        (
            UTIL_NEW,
            "def run():\n    try:\n        pass\n    except Exception as total:\n        return total\n",
        ),
        (
            UTIL_NEW,
            "def run(total):\n    def inner():\n        return total\n    return inner()\n",
        ),
        (
            UTIL_NEW,
            "async def run():\n    total = 3\n    return total\n\n\ndef gen():\n    total = 3\n    yield total\n",
        ),
        // 同じ名前の裸の引数を持つ別々の関数 (引数の宣言の位置も参照に数えない)。
        (
            UTIL_NEW,
            "def one(total):\n    return total\n\n\ndef two(total):\n    return total + 1\n",
        ),
        // 名前を識別子として含まない文字列 (部分一致) は、証明を止めない。
        (
            UTIL_NEW,
            "from typing import Literal\n\n\ndef run(total: Literal[\"subtotal\"]):\n    return total\n",
        ),
    ] {
        assert_total_removal(util_new, &[("tools/report.py", report)], false);
    }
    // 削除元と同じモジュールの別の関数の引数とローカルの代入 (`tools/report.py` は無関係)。
    assert_total_removal_from(
        &format!("{UTIL_OLD}{SHADOWS}"),
        &format!("{UTIL_NEW}{SHADOWS}"),
        &[("tools/report.py", "def run():\n    return 1\n")],
        false,
    );
}

/// 関数のローカル束縛でない同じ名前、宣言のある名前、モジュールの関数に届く経路は、今のとおり
/// 残る参照に数える (Issue #471)。
#[test]
fn python_free_function_removal_keeps_references_that_reach_the_module_function() {
    let local = "def run():\n    total = 3\n    return total\n";
    for (util_new, report) in [
        // 削除元と同じモジュールに、束縛されていない呼び出しが残る。
        ("def keep():\n    return total(1)\n", local),
        // 別モジュールの import (呼ばないものを含む) と、別名のモジュールの属性アクセス。
        (UTIL_NEW, "from tools.util import total as t\n"),
        (
            UTIL_NEW,
            "import tools.util as u\n\n\ndef run():\n    return u.total(1)\n",
        ),
        // `global` の宣言と、束縛の無い関数の呼び出しが同じファイルにある。
        (
            UTIL_NEW,
            "def run():\n    global total\n    total = 3\n    return total\n",
        ),
        // 右辺の無い括弧付きの注釈は束縛しない (Python では `(total): int` は名前を束縛しない)。
        (
            "def keep():\n    (total): int\n    return total(1)\n",
            local,
        ),
        // 既定値・デコレータ・引数の注釈は関数の外で評価される (同じ行の引数とも区別する)。
        ("def keep(total=total(1)):\n    return total\n", local),
        (
            "@total\ndef keep():\n    total = 1\n    return total\n",
            local,
        ),
        (
            "def keep(x: total(1)):\n    total = 1\n    return total\n",
            local,
        ),
        // 内側の関数の `global` と、関数の中のクラス本体 (先に読む名前はモジュールへ届く)。
        (
            "def keep(total):\n    def inner():\n        global total\n        return total(1)\n    return inner()\n",
            local,
        ),
        (
            "def keep(total):\n    class Holder:\n        saved = total(1)\n        total = 0\n    return Holder\n",
            local,
        ),
        // 文字列の名前で引く経路と、評価されうる文字列の注釈と、f-string の補間の中の呼び出し。
        (
            "def keep():\n    total = globals()[\"total\"]\n    return total(1)\n",
            local,
        ),
        ("def keep(total: \"total(1)\"):\n    return total\n", local),
        ("def keep():\n    return f\"{total(1)}\"\n", local),
        // 関数の globals の辞書を計算した名前で引く (文字列に名前が現れない)。
        (
            "def keep(total):\n    return keep.__globals__[KEY](1)\n\n\nKEY = \"to\" + \"tal\"\n",
            local,
        ),
        // 暗黙の連結・エスケープで綴る文字列の注釈と、`__annotations__` に入れた文字列。
        (
            "def keep(total: \"to\" \"tal(1)\"):\n    return total\n",
            local,
        ),
        (
            "def keep(total: \"\\x74otal(1)\"):\n    return total\n",
            local,
        ),
        (
            "def keep(total):\n    return total\n\n\nkeep.__annotations__[\"return\"] = \"total(1)\"\n",
            local,
        ),
        // 内包表記と lambda の束縛は証明しない。
        (
            UTIL_NEW,
            "def run():\n    return [total for total in range(3)]\n",
        ),
        (UTIL_NEW, "def run():\n    return lambda total: total\n"),
    ] {
        assert_total_removal(util_new, &[("tools/report.py", report)], true);
    }
}

/// decorator で登録した関数 (pytest の fixture) は引数の名前で要求されるので、同じ名前の引数を
/// 関数のローカルの束縛として除かない。decorator の無い同じ関数なら除く (対照、Issue #471)。
#[test]
fn python_free_function_removal_keeps_parameters_that_request_fixtures() {
    let fixture_old = "import pytest\n\n\n@pytest.fixture\ndef total():\n    return 1\n\n\ndef keep():\n    return 1\n";
    let fixture_new = "import pytest\n\n\ndef keep():\n    return 1\n";
    let extras = [
        ("conftest.py", "pytest_plugins = (\"tools.util\",)\n"),
        (
            "tests/test_report.py",
            "def test_value(total):\n    assert total == 1\n",
        ),
    ];
    assert_total_removal_from(fixture_old, fixture_new, &extras, true);
    assert_total_removal_from(
        &fixture_old.replace("@pytest.fixture\n", ""),
        fixture_new,
        &extras,
        false,
    );
}

#[test]
fn python_removed_functions_reached_by_string_names_use_the_review_snapshot() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.create_dir_all("pkg");
    repo.write("pkg/__init__.py", "");
    repo.write("pkg/other.py", "def noise(): return 0\n");
    let owner = "def _keep():\n    return globals()['by_global']()\n";
    let caller = r#"from unittest.mock import patch as replace
import operator
import pkg.api as api
import pkg.other as other
from typing import Annotated, Literal

def use(row, monkeypatch):
    getattr(api, 'by_getattr')()
    replace('pkg.api.by_patch')
    vars(api)['by_vars']()
    api.__dict__['by_dict']()
    operator.methodcaller('by_operator')(api)
    monkeypatch.setattr('pkg.api.by_monkeypatch', None)
    getattr(other, 'noise')()
    print('pkg.api.noise', row['noise'])
    replace('elsewhere.api.noise')

def annotated(arg: Literal["noise"]) -> Annotated["list[api.by_annotation]", "noise"]:
    pass
"#;
    let names = [
        "by_export",
        "by_global",
        "by_getattr",
        "by_patch",
        "by_vars",
        "by_dict",
        "by_operator",
        "by_annotation",
        "by_monkeypatch",
        "noise",
    ];
    let declarations: String = names
        .iter()
        .map(|name| format!("def {name}(): pass\n"))
        .collect();
    repo.write("pkg/api.py", format!("{owner}{declarations}"));
    repo.write("caller.py", caller);
    repo.commit_all("base");
    // __all__ は削除後も列挙される名前だけの参照になる。
    repo.write("pkg/api.py", format!("__all__ = ['by_export']\n{owner}"));
    repo.stage_all();
    // index に残る caller が作業ツリーと異なる場合も調べる。
    repo.write("caller.py", "print('by_getattr', 'pkg.api.by_patch')\n");
    for staged in [true, false] {
        let mut flags = vec!["--git"];
        if staged {
            flags.push("--staged");
        }
        let report = repo.run_json("review", &flags);
        let hook = cargo_bin()
            .args(["review", "--dir"])
            .arg(repo.root())
            .args(&flags)
            .arg("--hook")
            .output()
            .unwrap();
        assert_eq!(hook.status.code(), Some(1), "{report}");
        let hook: serde_json::Value = serde_json::from_slice(&hook.stderr).unwrap();
        for name in names {
            let live = name != "noise" && (staged || matches!(name, "by_export" | "by_global"));
            for (entries, field, expected) in [
                (&report["api_changes"]["removed"], "name", live),
                (&report["api_changes"]["removed_dead"], "name", !live),
                (&hook["api"]["rm"], "n", live),
                (&hook["api"]["rm_dead"], "n", !live),
            ] {
                assert_eq!(
                    entries
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|e| e[field] == name),
                    expected,
                    "{staged}/{name}: {entries}, {report}"
                );
            }
        }
    }
}

const LEDGER_OLD: &str =
    "def settle(entries):\n    return sum(entries)\n\n\ndef opening():\n    return 0\n";
const CASHIER_OLD: &str =
    "from ledger import settle\n\n\ndef close_day(entries):\n    return settle(entries)\n";
/// `settle` を作り替えて改名した後、中身を変えずに改名した後、消した後の `ledger.py` と `cashier.py`。
const SETTLE_CHANGES: [[(&str, &str); 2]; 3] = [
    [
        (
            "ledger.py",
            "def close_out(entries, carry=0):\n    return sum(entries) + carry\n\n\ndef opening():\n    return 0\n",
        ),
        (
            "cashier.py",
            "from ledger import close_out\n\n\ndef close_day(entries):\n    return close_out(entries)\n",
        ),
    ],
    [
        (
            "ledger.py",
            "def close_out(entries):\n    return sum(entries)\n\n\ndef opening():\n    return 0\n",
        ),
        (
            "cashier.py",
            "from ledger import close_out\n\n\ndef close_day(entries):\n    return close_out(entries)\n",
        ),
    ],
    [
        ("ledger.py", "def opening():\n    return 0\n"),
        (
            "cashier.py",
            "def close_day(entries):\n    return entries\n",
        ),
    ],
];

fn write_files(repo: &TestRepo, files: &[(&str, &str)]) {
    for (path, source) in files {
        repo.create_dir_all(std::path::Path::new(path).parent().unwrap());
        repo.write(path, source);
    }
}

/// `before` をコミットした後、`after` を作業ツリーに書く。
fn edited_repo(before: &[(&str, &str)], after: &[(&str, &str)]) -> TestRepo {
    let repo = TestRepo::new();
    repo.init_git();
    write_files(&repo, before);
    repo.commit_all("base");
    write_files(&repo, after);
    repo
}

/// 作業ツリーの差分は残したまま、`files` だけを HEAD に入れる。
fn commit_files(repo: &TestRepo, files: &[(&str, &str)]) {
    write_files(repo, files);
    for (path, _) in files {
        repo.git(["add", path]);
    }
    repo.git(["commit", "-m", "case", "-q"]);
}

/// 消した `settle` が `api.rm` に残れば、添えられた `name_lookups` を返す。通常の JSON と hook で
/// 同じになることと、止まるのが残ったときだけであることも確かめる。
fn settle_lookups(repo: &TestRepo, flags: &[&str]) -> Option<serde_json::Value> {
    let flags = [&["--git"], flags].concat();
    let review = repo.run_json("review", &flags);
    let output = cargo_bin()
        .args(["review", "--hook", "--dir"])
        .arg(repo.root())
        .args(&flags)
        .output()
        .unwrap();
    let hook: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    let find = |entries: &serde_json::Value, key: &str| {
        let entry = entries.as_array()?.iter().find(|s| s[key] == "settle")?;
        Some(entry["name_lookups"].clone())
    };
    let removed = find(&review["api_changes"]["removed"], "name");
    assert_eq!(removed, find(&hook["api"]["rm"], "n"), "{review}\n{hook}");
    assert_eq!(
        output.status.code(),
        Some(i32::from(removed.is_some())),
        "{hook}"
    );
    for dead in [
        &review["api_changes"]["removed_dead"],
        &hook["api"]["rm_dead"],
    ] {
        for entry in dead.as_array().into_iter().flatten() {
            assert!(entry.get("name_lookups").is_none(), "{entry}");
        }
    }
    removed
}

fn one_lookup(file: &str, line: usize, kind: &str) -> Option<serde_json::Value> {
    Some(serde_json::json!({
        "observed": 1,
        "complete": true,
        "omitted": 0,
        "sites": [{"file": file, "line": line, "kind": kind}],
    }))
}

/// 標準ライブラリのモジュールから名前で引く式は、消した関数の参照に数えない。受け手が分からない式と
/// 削除元のモジュールから引く式は数え、その行を添える (Issue #826)。
#[test]
fn python_removed_function_reports_only_name_lookups_that_can_reach_it() {
    let repo = edited_repo(
        &[("ledger.py", LEDGER_OLD), ("cashier.py", CASHIER_OLD)],
        &SETTLE_CHANGES[0],
    );
    for (gauges, expected) in [
        (
            "import math\n\n\ndef reading(value):\n    return getattr(math, \"sqrt\")(value)\n",
            None,
        ),
        (
            "import math\n\n\ndef reading(kind, value):\n    return getattr(math, kind)(value)\n",
            None,
        ),
        (
            "import math\n\n\ndef reading(kind):\n    return hasattr(math, kind)\n",
            None,
        ),
        (
            "def reading(gauge, name):\n    return getattr(gauge, name)\n",
            one_lookup("gauges.py", 1, "dynamic"),
        ),
        (
            "import ledger\n\n\ndef reading(name):\n    return getattr(ledger, name)\n",
            one_lookup("gauges.py", 4, "dynamic"),
        ),
        (
            "import ledger\n\n\ndef reading():\n    return getattr(ledger, \"settle\")\n",
            one_lookup("gauges.py", 4, "literal"),
        ),
    ] {
        commit_files(&repo, &[("gauges.py", gauges)]);
        assert_eq!(settle_lookups(&repo, &[]), expected, "{gauges}");
    }
}

/// 削除だけの差分と中身を変えない改名でも同じに扱い、配布の設定ファイルは標準ライブラリの証明を
/// 妨げない。
#[test]
fn python_name_lookups_are_reported_for_every_kind_of_removal() {
    let base = [
        ("ledger.py", LEDGER_OLD),
        ("cashier.py", CASHIER_OLD),
        ("pyproject.toml", "[project]\nname = \"demo\"\n"),
        (
            "gauges.py",
            "import math\n\n\ndef reading(kind):\n    return getattr(math, kind)\n",
        ),
    ];
    let repo = edited_repo(&base, &[]);
    for changes in &SETTLE_CHANGES {
        write_files(&repo, changes);
        assert_eq!(settle_lookups(&repo, &[]), None, "{changes:?}");
    }
    commit_files(
        &repo,
        &[(
            "relay.py",
            "def relay(target, name):\n    return getattr(target, name)\n",
        )],
    );
    for changes in &SETTLE_CHANGES {
        write_files(&repo, changes);
        assert_eq!(
            settle_lookups(&repo, &[]),
            one_lookup("relay.py", 1, "dynamic"),
            "{changes:?}"
        );
    }
}

/// 標準ライブラリに無いモジュールは、workspace のどこにも同名のモジュールが無く、配布の設定も無い
/// ときだけ外部とみなす。標準ライブラリの名前は、別の場所の同名のモジュールに左右されない。
#[test]
fn python_name_lookups_separate_external_modules_from_modules_in_the_workspace() {
    let repo = edited_repo(
        &[
            ("tools/ledger.py", LEDGER_OLD),
            ("myapp/logging.py", "def configure():\n    return None\n"),
            (
                "scripts/run.py",
                "import logging\n\n\ndef run(level):\n    return getattr(logging, level)\n",
            ),
            (
                "scripts/plot.py",
                "import numpy\n\n\ndef plot(kind):\n    return getattr(numpy, kind)\n",
            ),
        ],
        &[("tools/ledger.py", "def opening():\n    return 0\n")],
    );
    assert_eq!(settle_lookups(&repo, &[]), None);
    // `tools` を探索先に足す設定 (`conftest.py`・`PYTHONPATH`) の下では、削除元のモジュールを読む。
    commit_files(
        &repo,
        &[(
            "tests/use.py",
            "import ledger\n\n\ndef use(name):\n    return getattr(ledger, name)\n",
        )],
    );
    assert_eq!(
        settle_lookups(&repo, &[]),
        one_lookup("tests/use.py", 4, "dynamic")
    );
    repo.git(["rm", "-q", "tests/use.py"]);
    commit_files(&repo, &[("pyproject.toml", "[project]\nname = \"demo\"\n")]);
    assert_eq!(
        settle_lookups(&repo, &[]),
        one_lookup("scripts/plot.py", 4, "dynamic")
    );
}

/// 差分で消したり移したりしたモジュールは、いまの workspace に無くても外部とはみなさない。
#[test]
fn python_name_lookups_treat_modules_deleted_by_the_diff_as_local() {
    let repo = edited_repo(
        &[
            ("ledger.py", LEDGER_OLD),
            ("compat.py", "from ledger import *\n"),
            (
                "use.py",
                "import compat\n\n\ndef use(name):\n    return getattr(compat, name)\n",
            ),
        ],
        &[("ledger.py", "def opening():\n    return 0\n")],
    );
    repo.git(["mv", "compat.py", "shim.py"]);
    assert_eq!(
        settle_lookups(&repo, &[]),
        one_lookup("use.py", 4, "dynamic")
    );
    repo.git(["mv", "shim.py", "compat.py"]);
    commit_files(
        &repo,
        &[(
            "use.py",
            "import ledger\n\n\ndef use(name):\n    return getattr(ledger, name)\n",
        )],
    );
    repo.remove_file("ledger.py");
    assert_eq!(
        settle_lookups(&repo, &[]),
        one_lookup("use.py", 4, "dynamic")
    );
}

/// `--staged` は index の内容から位置を求める。
#[test]
fn python_name_lookup_lines_come_from_the_reviewed_snapshot() {
    let relay = "def relay(target, name):\n    return getattr(target, name)\n";
    let repo = edited_repo(
        &[
            ("ledger.py", LEDGER_OLD),
            ("cashier.py", CASHIER_OLD),
            ("relay.py", relay),
        ],
        &SETTLE_CHANGES[0],
    );
    repo.stage_all();
    repo.write("relay.py", format!("# moved\n# down\n{relay}"));
    assert_eq!(
        settle_lookups(&repo, &["--staged"]),
        one_lookup("relay.py", 1, "dynamic")
    );
    assert_eq!(
        settle_lookups(&repo, &[]),
        one_lookup("relay.py", 3, "dynamic")
    );
}

const LEDGER_NEW: &str = "def opening():\n    return 0\n";
const SELF_MENU: &str =
    "class Menu:\n    def run(self, name):\n        return getattr(self, name)()\n";

/// HTTP の PATCH、`self` の属性、名前の一部が合わない式、自分のモジュールから引く式は、消した関数を
/// 指さない (Issue #835)。
#[test]
fn python_removed_function_ignores_name_lookups_that_cannot_reach_it() {
    let repo = edited_repo(&[("ledger.py", LEDGER_OLD)], &[("ledger.py", LEDGER_NEW)]);
    assert_eq!(settle_lookups(&repo, &[]), None, "no menu.py");
    for menu in [
        "def rename(client, item, name):\n    return client.patch(\"/items/1\", json={\"name\": name})\n",
        "def rename(client, item, name):\n    return client.patch(f\"/items/{item}\", json={\"name\": name})\n",
        "import requests\n\n\ndef rename(url, name):\n    return requests.patch(url, json={\"name\": name})\n",
        SELF_MENU,
        "class Menu:\n    def __init__(self, **options):\n        for key, value in options.items():\n            setattr(self, key, value)\n",
        "def fire(target, event):\n    return getattr(target, f\"on_{event}\")()\n",
        "def fire(target, event):\n    return getattr(target, \"on_\" + event)()\n",
        "import sys\n\n\ndef pick(name):\n    return getattr(sys.modules[__name__], name)\n",
        "def pick(name):\n    return globals()[name]\n",
    ] {
        commit_files(&repo, &[("menu.py", menu)]);
        assert_eq!(settle_lookups(&repo, &[]), None, "{menu}");
    }
}

/// 受け手や名前が分からない式と、別のファイルの式を合わせると届きうる式は、今までどおり残す。
#[test]
fn python_removed_function_keeps_name_lookups_that_can_reach_it() {
    let repo = edited_repo(&[("ledger.py", LEDGER_OLD)], &[("ledger.py", LEDGER_NEW)]);
    let requests = "import requests\n\n\ndef rename(url, name):\n    return requests.patch(url, json={\"name\": name})\n";
    for (menu, line, other) in [
        (
            "def fire(target, name):\n    return getattr(target, name)()\n",
            1,
            None,
        ),
        (
            "def fire(target, verb):\n    return getattr(target, f\"{verb}tle\")()\n",
            1,
            None,
        ),
        (
            "from unittest import mock\n\n\ndef stub(name):\n    return mock.patch(f\"ledger.{name}\")\n",
            4,
            None,
        ),
        (
            SELF_MENU,
            2,
            Some((
                "wire.py",
                "import ledger\n\n\ndef attach(menu):\n    menu.__dict__.update(vars(ledger))\n",
            )),
        ),
        (
            SELF_MENU,
            2,
            Some((
                "wire.py",
                "import types\n\n\nclass Lazy(types.ModuleType):\n    pass\n",
            )),
        ),
        (
            requests,
            4,
            Some(("tools/requests.py", "from unittest.mock import patch\n")),
        ),
    ] {
        let files: Vec<_> = [("menu.py", menu)].into_iter().chain(other).collect();
        commit_files(&repo, &files);
        assert_eq!(
            settle_lookups(&repo, &[]),
            one_lookup("menu.py", line, "dynamic"),
            "{menu}\n{other:?}"
        );
    }
}

/// 名前空間の辞書は、`get` などのメソッド・辞書を入れた変数・`eval` からも名前で引ける (Issue #846)。
/// 別のファイルの名前空間を引く式と、普通の辞書の `get` は、消した関数を指さない。
#[test]
fn python_removed_function_counts_every_read_of_its_namespace() {
    let lines = LEDGER_NEW.lines().count();
    for (pick, line, kind) in [
        (
            "\n\ndef pick(name):\n    return globals().get(f\"set{name}\")\n",
            3,
            "dynamic",
        ),
        (
            "\n\ndef pick():\n    return globals().get(\"settle\")\n",
            3,
            "literal",
        ),
        (
            "\n\nnames = globals()\n\n\ndef pick(name):\n    return names.get(name)\n",
            6,
            "dynamic",
        ),
        (
            "\n\ndef pick(name):\n    return eval(f\"{name}([])\")\n",
            3,
            "dynamic",
        ),
    ] {
        let before = format!("{LEDGER_OLD}{pick}");
        let after = format!("{LEDGER_NEW}{pick}");
        let repo = edited_repo(&[("ledger.py", &before)], &[("ledger.py", &after)]);
        let expected = one_lookup("ledger.py", lines + line, kind);
        assert_eq!(settle_lookups(&repo, &[]), expected, "{pick}");
        repo.git(["add", "-A"]);
        assert_eq!(settle_lookups(&repo, &["--staged"]), expected, "{pick}");
    }
    let repo = edited_repo(&[("ledger.py", LEDGER_OLD)], &[("ledger.py", LEDGER_NEW)]);
    for menu in [
        "def pick(name):\n    return globals().get(name)\n",
        "HANDLERS = {\"settle\": print}\n\n\ndef pick(name):\n    return HANDLERS.get(name) or HANDLERS.get(\"settle\")\n",
        "import argparse\n\nargs = vars(argparse.ArgumentParser().parse_args())\n\n\ndef pick(name):\n    return args.get(name)\n",
    ] {
        commit_files(&repo, &[("menu.py", menu)]);
        assert_eq!(settle_lookups(&repo, &[]), None, "{menu}");
    }
}
