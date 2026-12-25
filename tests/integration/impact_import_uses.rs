//! 変えた宣言と違う名前で受けた import の利用 (Issue #874)。

use super::support::*;

const NAMED: &str = "export function convert(value: number): number {\n  return value;\n}\n";
const DEFAULT: &str =
    "export default function convert(value: number): number {\n  return value;\n}\n";
const CLASS: &str = "export default class Rates {\n  constructor(readonly value: number) {}\n}\n";

/// 引数を足した版。
fn extended(source: &str) -> String {
    source.replace("value: number)", "value: number, rate: number)")
}

/// `impact` に出た呼び出し元。`(パス, 行)` で、行は 1 始まり。
fn callers(repo: &TestRepo, staged: bool) -> Vec<(String, u64)> {
    let args: &[&str] = if staged {
        &["--git", "--staged"]
    } else {
        &["--git"]
    };
    let context = repo.run_json("context", args);
    let callers = context["changes"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|change| change["impacted_callers"].as_array().into_iter().flatten());
    callers
        .map(|caller| {
            let path = caller["path"].as_str().unwrap().to_owned();
            (path, caller["line"].as_u64().unwrap() + 1)
        })
        .collect()
}

/// `files` と `path` の変更前の版をコミットしてから、`path` を変更後の版にし、作業ツリーと index の両方で呼び出し元を
/// 調べる。
pub(super) fn assert_callers(
    path: &str,
    [before, after]: [&str; 2],
    files: &[(&str, &str)],
    expected: &[(&str, u64)],
) {
    let repo = TestRepo::new();
    repo.init_git();
    for (path, text) in files.iter().chain([&(path, before)]) {
        repo.create_dir_all(std::path::Path::new(path).parent().unwrap());
        repo.write(path, text);
    }
    repo.commit_all("before");
    repo.write(path, after);
    let expected: Vec<_> = expected
        .iter()
        .map(|&(path, line)| (path.to_owned(), line))
        .collect();
    assert_eq!(callers(&repo, false), expected, "worktree: {files:?}");
    repo.stage_all();
    assert_eq!(callers(&repo, true), expected, "index: {files:?}");
}

/// 既定の公開は、受ける側が付けた名前で呼ぶ。
#[test]
fn default_imports_are_followed_under_any_name() {
    assert_callers(
        "rates.ts",
        [DEFAULT, &extended(DEFAULT)],
        &[
            (
                "a.ts",
                "import toYen from './rates';\nexport const a = toYen(1);\n",
            ),
            (
                "b.ts",
                "import { default as toYen } from './rates';\nexport const b = toYen(1);\n",
            ),
            ("index.ts", "export { default } from './rates';\n"),
            (
                "c.ts",
                "import convert from './index';\nexport const c = convert(1);\n",
            ),
            ("named.ts", "export { default as toYen } from './rates';\n"),
            (
                "d.ts",
                "import { toYen } from './named';\nexport const d = toYen(1);\n",
            ),
            // 対照: `export *` は既定の公開を運ばない。別の宣言の既定の公開と、隠した名前も数えない。
            (
                "star.ts",
                "export * from './rates';\nexport default function other(): number { return 1; }\n",
            ),
            (
                "x.ts",
                "import toYen from './star';\nexport const x = toYen();\n",
            ),
            (
                "y.ts",
                "import toYen from './rates';\nexport const y = (toYen: (v: number) => number) => toYen(1);\n",
            ),
        ],
        &[("a.ts", 2), ("b.ts", 2), ("c.ts", 2), ("d.ts", 2)],
    );
}

/// 名前を変えた再公開と、名前空間を通した利用。
#[test]
fn renamed_and_namespace_reexports_are_followed() {
    assert_callers(
        "rates.ts",
        [NAMED, &extended(NAMED)],
        &[
            ("index.ts", "export { convert as toYen } from './rates';\n"),
            ("mid.ts", "export { toYen as yen } from './index';\n"),
            ("space.ts", "export * as rates from './rates';\n"),
            (
                "local.ts",
                "import * as rates from './rates';\nimport { convert } from './rates';\nexport { rates, convert as toYen };\n",
            ),
            (
                "mixed.ts",
                "export * from 'elsewhere';\nexport * from './index';\nexport * from './rates';\n",
            ),
            (
                "a.ts",
                "import { toYen } from './index';\nexport const a = toYen(1);\n",
            ),
            (
                "b.ts",
                "import { yen } from './mid';\nexport const b = yen(1);\n",
            ),
            (
                "c.ts",
                "import { rates } from './space';\nexport const c = rates.convert(1);\nconst { convert: f } = rates;\nexport const g = rates['convert'];\nexport { f };\n",
            ),
            (
                "d.ts",
                "import * as api from './space';\nexport const d = api.rates.convert(1);\n",
            ),
            (
                "e.ts",
                "import { rates, toYen } from './local';\nexport const e = [rates.convert(1), toYen(1)];\n",
            ),
            (
                "f.ts",
                "import * as api from './mixed';\nexport const f = [api.toYen(1), api.convert(1)];\n",
            ),
            // 対照: 名前の指す先が、変えていない宣言。
            (
                "other.ts",
                "export function round(value: number): number { return value; }\n",
            ),
            (
                "away.ts",
                "export { round as convert, round as toYen } from './other';\n",
            ),
            (
                "x.ts",
                "import * as api from './away';\nimport { toYen } from './away';\nexport const x = [api.convert(1), api.toYen(1), toYen(1)];\n",
            ),
        ],
        &[
            ("a.ts", 2),
            ("b.ts", 2),
            ("c.ts", 2),
            ("c.ts", 3),
            ("c.ts", 4),
            ("d.ts", 2),
            ("e.ts", 2),
            ("f.ts", 2),
        ],
    );
}

/// 別の名前で受けたクラスの、引数の合わなくなった生成の呼び出し。
#[test]
fn renamed_classes_are_followed_to_their_constructors() {
    assert_callers(
        "rates.ts",
        [CLASS, &extended(CLASS)],
        &[
            ("index.ts", "export { default as Yen } from './rates';\n"),
            ("space.ts", "export * as rates from './index';\n"),
            (
                "a.ts",
                "import R from './rates';\nexport const a = new R(1);\n",
            ),
            (
                "b.ts",
                "import { Yen } from './index';\nexport const b = new Yen(1);\n",
            ),
            (
                "c.ts",
                "import { rates } from './space';\nexport const c = new rates.Yen(1);\n",
            ),
            (
                "d.ts",
                "import R from './rates';\nexport class D extends R {\n  constructor() {\n    super(1);\n  }\n}\n",
            ),
            // 対照: 引数の合う呼び出しと、別のクラス。
            (
                "other.ts",
                "export class Yen {\n  constructor(readonly value: number) {}\n}\n",
            ),
            (
                "x.ts",
                "import R from './rates';\nimport { Yen } from './other';\nexport const x = [new R(1, 2), new Yen(1)];\n",
            ),
        ],
        &[("a.ts", 2), ("b.ts", 2), ("c.ts", 2), ("d.ts", 4)],
    );
}

/// ほかの設定を引き継ぐ `tsconfig.json` でも、書いてあるとおりのパスにあるファイルを取り込む先とみなす。
#[test]
fn imports_are_followed_in_projects_with_extended_configs() {
    let config = "{ \"extends\": \"./base.json\", \"compilerOptions\": { \"paths\": { \"@/*\": [\"./src/*\"] } } }\n";
    assert_callers(
        "src/rates.ts",
        [DEFAULT, &extended(DEFAULT)],
        &[
            (
                "base.json",
                "{ \"compilerOptions\": { \"strict\": true } }\n",
            ),
            ("tsconfig.json", config),
            (
                "src/a.ts",
                "import toYen from './rates';\nexport const a = toYen(1);\n",
            ),
            (
                "src/app/b.ts",
                "import toYen from '@/rates';\nexport const b = toYen(1);\n",
            ),
            // 対照: 端末ごとの版があると、設定によって取り込む先が変わる。
            ("src/size.ts", "export { default } from './rates';\n"),
            (
                "src/size.ios.ts",
                "export default function size(value: number): number { return value; }\n",
            ),
            (
                "src/x.ts",
                "import size from './size';\nexport const x = size(1);\n",
            ),
        ],
        &[("src/a.ts", 2), ("src/app/b.ts", 2)],
    );
}
