//! 再公開を消す・宣言を移す・ファイルを改名する変更で、元の場所から取り込んだままの行。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::support::{TestRepo, cargo_bin};

/// パスと、変更前と変更後の中身。
pub(super) type File = (&'static str, Option<&'static str>, Option<&'static str>);

pub(super) fn same(path: &'static str, text: &'static str) -> File {
    (path, Some(text), Some(text))
}

pub(super) fn changed(path: &'static str, before: &'static str, after: &'static str) -> File {
    (path, Some(before), Some(after))
}

pub(super) fn added(path: &'static str, text: &'static str) -> File {
    (path, None, Some(text))
}

pub(super) fn deleted(path: &'static str, text: &'static str) -> File {
    (path, Some(text), None)
}

pub(super) fn repository(files: &[File]) -> TestRepo {
    let repo = TestRepo::new();
    let write = |path: &str, text: Option<&str>| match text {
        Some(text) => {
            let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
            repo.create_dir_all(folder);
            repo.write(path, text);
        }
        None if repo.path(path).exists() => repo.remove_file(path),
        None => {}
    };
    repo.init_git();
    for (path, before, _) in files {
        write(path, *before);
    }
    repo.commit_all("before");
    for (path, _, after) in files {
        write(path, *after);
    }
    repo
}

/// review の結果。`staged` なら、index に入れた変更を調べる。
pub(super) fn review(repo: &TestRepo, staged: bool) -> Value {
    let mut args = vec!["--git"];
    if staged {
        repo.stage_all();
        args.push("--staged");
    }
    repo.run_json("review", &args)
}

/// `api.rm` の (ファイル, 名前) と、残った行。
pub(super) fn stale(result: &Value) -> BTreeMap<(String, String), Vec<String>> {
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    let removed = result["api_changes"]["removed"].as_array().unwrap();
    let entry = |one: &Value| {
        let sites = one["stale_imports"]["sites"].as_array();
        let sites = sites.into_iter().flatten().map(|site| {
            let line = site["line"].as_u64().unwrap() + 1;
            format!("{}:{line}", site["file"].as_str().unwrap())
        });
        ((text(&one["file"]), text(&one["name"])), sites.collect())
    };
    removed.iter().map(entry).collect()
}

pub(super) fn names(result: &Value, bucket: &str) -> BTreeSet<(String, String)> {
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    let entries = result["api_changes"][bucket].as_array();
    let file = if bucket == "moved" { "from" } else { "file" };
    let entries = entries.into_iter().flatten();
    entries
        .map(|one| (text(&one[file]), text(&one["name"])))
        .collect()
}

pub(super) type Expected<'a> = &'a [(&'a str, &'a str, &'a [&'a str])];

/// 作業ツリーと index の両方で、`api.rm` の全部が `expected` と一致する。
pub(super) fn assert_stale(files: &[File], expected: Expected<'_>) {
    let repo = repository(files);
    let expected: BTreeMap<_, _> = expected
        .iter()
        .map(|(file, name, sites)| {
            let sites: Vec<String> = sites.iter().map(|site| (*site).to_owned()).collect();
            (((*file).to_owned(), (*name).to_owned()), sites)
        })
        .collect();
    for staged in [false, true] {
        let result = review(&repo, staged);
        assert_eq!(stale(&result), expected, "staged: {staged}");
    }
    let hook = cargo_bin()
        .args(["review", "--git", "--staged", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert_eq!(hook.status.code(), Some(1), "{hook:?}");
}

const PAIR: &str = "export function keep(value: number): number {
  return value;
}

export function drop(value: number): number {
  return Math.round(value);
}
";

#[test]
fn names_a_typescript_module_stopped_publishing_are_reported_where_they_are_imported() {
    assert_stale(
        &[
            same("lib.ts", PAIR),
            // 名前を並べた再公開から 1 つ消す。
            changed(
                "named.ts",
                "export { keep, drop } from './lib';\n",
                "export { keep } from './lib';\n",
            ),
            same(
                "a.ts",
                "import { keep, drop } from './named';\nkeep(drop(1));\n",
            ),
            // `export *` をやめる。途中のモジュールは変えない。
            changed(
                "star.ts",
                "export * from './lib';\nexport const other = 1;\n",
                "export const other = 1;\n",
            ),
            same("outer.ts", "export * from './star';\n"),
            same(
                "b.ts",
                "import * as all from './outer';\nall.drop(1);\nall.other;\n",
            ),
            // 名前を変えて公開する。
            changed(
                "alias.ts",
                "function late(value: number) {\n  return value;\n}\nexport { late };\n",
                "function late(value: number) {\n  return value;\n}\nexport { late as later };\n",
            ),
            same("c.ts", "export { late } from './alias';\n"),
            // 既定の公開と型。
            changed(
                "view.ts",
                "export { default } from './button';\nexport type { Size, Tone } from './button';\n",
                "export type { Size } from './button';\n",
            ),
            same(
                "button.ts",
                "export default 1;\nexport type Size = 1;\nexport type Tone = 2;\n",
            ),
            same(
                "d.ts",
                "import Button from './view';\nimport type { Tone } from './view';\n",
            ),
            // 対照: 同じ名前を、別のモジュールから取り込む行と、残した名前を取り込む行。
            same(
                "e.ts",
                "import { drop } from './lib';\nimport { keep } from './named';\n",
            ),
        ],
        &[
            ("alias.ts", "late", &["c.ts:1"]),
            ("named.ts", "drop", &["a.ts:1"]),
            ("star.ts", "drop", &["b.ts:2"]),
            ("view.ts", "Tone", &["d.ts:2"]),
            ("view.ts", "default", &["d.ts:1"]),
        ],
    );
}

#[test]
fn typescript_moves_and_renames_are_reported_while_old_imports_remain() {
    assert_stale(
        &[
            changed(
                "rates.ts",
                "export function rate(value: number): number {\n  return value;\n}\n",
                "export const left = 1;\n",
            ),
            added(
                "money.ts",
                "export function rate(value: number): number {\n  return value;\n}\n",
            ),
            same("a.ts", "import { rate } from './rates';\nrate(1);\n"),
            same(
                "b.ts",
                "export async function f() {\n  const { rate } = await import('./rates');\n  return rate(1);\n}\n",
            ),
            // 改名したファイル。名前ごとに分けず、モジュール 1 件で出す。
            deleted("old/index.ts", PAIR),
            added("new/index.ts", PAIR),
            same(
                "c.ts",
                "import { keep } from './old';\nimport { drop } from './old/index';\n",
            ),
            same("d.ts", "import './old';\n"),
            same(
                "tsconfig.json",
                "{ \"extends\": \"@tsconfig/node20\", \"compilerOptions\": { \"paths\": { \"~/*\": [\"./*\"] } } }\n",
            ),
            same("app/e.ts", "import { keep } from '~/old';\n"),
            deleted("task.cjs", "module.exports = () => 1;\n"),
            added("job.cjs", "module.exports = () => 1;\n"),
            same("f.cjs", "const run = require('./task.cjs');\nrun();\n"),
            // 対照: 取り込めないことに備えた所と、端末ごとの版に分けたファイル。
            same("g.cjs", "try {\n  require('./task.cjs');\n} catch {}\n"),
            deleted("card.ts", "export const card = 1;\n"),
            added("card.ios.ts", "export const card = 1;\n"),
            added("card.android.ts", "export const card = 2;\n"),
            same("h.ts", "import './card';\n"),
        ],
        &[
            (
                "old/index.ts",
                "old",
                &["app/e.ts:1", "c.ts:1", "c.ts:2", "d.ts:1"],
            ),
            ("rates.ts", "rate", &["a.ts:1", "b.ts:2"]),
            ("task.cjs", "task", &["f.cjs:1"]),
        ],
    );
}

const RATES: &str = "def convert(value):
    return value


def to_int(value):
    return int(value)
";
const CONVERT: &str = "def convert(value):\n    return value\n";
const TO_INT: &str = "def to_int(value):\n    return int(value)\n";

#[test]
fn python_names_are_reported_where_the_old_module_is_still_read() {
    assert_stale(
        &[
            same("shop/__init__.py", ""),
            changed("shop/rates.py", RATES, CONVERT),
            added("shop/money.py", TO_INT),
            same(
                "a.py",
                "from shop.rates import convert, to_int\n\nto_int(convert(1))\n",
            ),
            same(
                "b.py",
                "import shop.rates as rates\n\nrates.to_int(rates.convert(1))\n",
            ),
            // `import *` のパッケージを通しても、同じ名前を失う。
            same("api/__init__.py", "from shop.rates import *\n"),
            same("c.py", "from api import to_int\n\nto_int(1)\n"),
            // パッケージの再公開から消す。`__all__` は、名前を書いた import を妨げない。
            changed(
                "kit/__init__.py",
                "from .core import start, stop\n\n__all__ = [\"start\"]\n",
                "from .core import start\n\n__all__ = [\"start\"]\n",
            ),
            same(
                "kit/core.py",
                "def start():\n    pass\n\n\ndef stop():\n    pass\n",
            ),
            same("d.py", "from kit import start, stop\n\nstart(stop())\n"),
            // 改名したモジュールを、パッケージの名前から取り込む。
            deleted("shop/tax.py", "def tax(value):\n    return value\n"),
            added("shop/duty.py", "def tax(value):\n    return value\n"),
            same("e.py", "from shop import tax\n\ntax.tax(1)\n"),
            // 対照: 取り込めないことに備えた import と、モジュールの名前を上書きした関数。
            same(
                "f.py",
                "try:\n    from shop.money import to_int\nexcept ImportError:\n    from shop.rates import to_int\n\nto_int(1)\n",
            ),
            same(
                "g.py",
                "from shop import rates\n\n\ndef show(rates):\n    return rates.to_int(1)\n",
            ),
            // 対照: テストに置いた宣言は、公開 API に数えない。
            deleted("tests/helpers.py", "def make():\n    return 1\n"),
            added("tests/tools.py", "def make():\n    return 1\n"),
            same(
                "tests/test_h.py",
                "from tests.helpers import make\n\n\ndef test_h():\n    assert make() == 1\n",
            ),
        ],
        &[
            ("kit/__init__.py", "stop", &["d.py:1"]),
            ("shop/rates.py", "to_int", &["a.py:1", "b.py:3", "c.py:1"]),
            ("shop/tax.py", "shop.tax", &["e.py:1", "e.py:3"]),
        ],
    );
}

#[test]
fn updated_imports_keep_moves_and_renames_informational() {
    let repo = repository(&[
        // 移して、再公開の元も使う側も直す。
        changed(
            "rates.ts",
            PAIR,
            "export function keep(value: number): number {\n  return value;\n}\n",
        ),
        added(
            "money.ts",
            "export function drop(value: number): number {\n  return Math.round(value);\n}\n",
        ),
        changed(
            "index.ts",
            "export { keep, drop } from './rates';\n",
            "export { keep } from './rates';\nexport { drop } from './money';\n",
        ),
        same(
            "a.ts",
            "import { keep, drop } from './index';\nkeep(drop(1));\n",
        ),
        // 使う側の無い再公開を消す。
        changed(
            "extra.ts",
            "export { keep, keep as unused } from './rates';\n",
            "export { keep } from './rates';\n",
        ),
        same("b.ts", "import { keep } from './extra';\nkeep(1);\n"),
        // フォルダのモジュールに変える。
        deleted(
            "tool.ts",
            "export function tool(value: number): number {\n  return value;\n}\n",
        ),
        added(
            "tool/index.ts",
            "export function tool(value: number): number {\n  return value;\n}\n",
        ),
        same("c.ts", "import { tool } from './tool';\ntool(1);\n"),
        same("shop/__init__.py", ""),
        // 移した先から取り込み直す。
        changed(
            "shop/rates.py",
            RATES,
            "from .money import to_int\n\n\ndef convert(value):\n    return value\n",
        ),
        added("shop/money.py", TO_INT),
        same(
            "d.py",
            "from shop.rates import convert, to_int\n\nto_int(convert(1))\n",
        ),
        deleted("shop/tax.py", "def tax(value):\n    return value\n"),
        added(
            "shop/tax/__init__.py",
            "def tax(value):\n    return value\n",
        ),
        same("e.py", "from shop.tax import tax\n\ntax(1)\n"),
    ]);
    for staged in [false, true] {
        let result = review(&repo, staged);
        assert_eq!(stale(&result), BTreeMap::new(), "staged: {staged}");
        assert_eq!(names(&result, "modified"), BTreeSet::new());
        let pair = |file: &str, name: &str| (file.to_owned(), name.to_owned());
        assert_eq!(
            names(&result, "moved"),
            BTreeSet::from([pair("rates.ts", "drop"), pair("shop/rates.py", "to_int")])
        );
        assert_eq!(
            names(&result, "removed_dead"),
            BTreeSet::from([pair("extra.ts", "unused")])
        );
    }
}

#[test]
fn imports_with_unresolved_targets_are_listed_without_blocking() {
    let repo = repository(&[
        changed("src/lib/rates.ts", PAIR, "export const keep = 1;\n"),
        added("src/lib/money.ts", "export const other = 1;\n"),
        deleted("src/lib/view.ts", "export const view = 1;\n"),
        added("src/lib/page.ts", "export const view = 1;\n"),
        same("src/a.ts", "import { view } from '@/lib/view';\nview;\n"),
        same("src/b.ts", "import { view } from 'other-package';\nview;\n"),
    ]);
    let result = review(&repo, false);
    let notes: Vec<&Value> = result["truncations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|one| one["reason"] == "unresolved_imports")
        .collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert_eq!(notes[0]["path"], "src/lib/view.ts");
    let message = notes[0]["message"].as_str().unwrap();
    assert!(
        message.contains("src/a.ts:1 from \"@/lib/view\""),
        "{message}"
    );
    assert!(!message.contains("src/b.ts"), "{message}");
}
