//! 消した宣言 (改名・移動を含む) の、別のファイルに残った利用 (Issue #871)。
//!
//! 場合は `tests/fixtures/removed_declarations/<言語>.txt` に並べる (形式は `marked_cases`)。

use std::collections::BTreeSet;

use super::marked_cases::*;

#[test]
fn go_uses_of_removed_declarations_are_impacts() {
    let cases = read_cases(include_str!("../fixtures/removed_declarations/go.txt"));
    let changed = Changed::new(cases);
    changed.assert_impacts();
    changed.assert_hook_impacts();
}

#[test]
fn swift_uses_of_removed_declarations_are_impacts() {
    let mut cases = read_cases(include_str!("../fixtures/removed_declarations/swift.txt"));
    let names = &[
        "Fees",
        "Rates",
        "apply",
        "applyAll",
        "base",
        "baseRate",
        "convert",
        "convertAll",
        "level",
        "levels",
        "show",
    ];
    number_names(&mut cases, names);
    let changed = Changed::placed(cases, |index, case| {
        let mut files = case.files.iter();
        let has_targets = files.any(|file| file.path.starts_with("Sources/"));
        if has_targets {
            format!("case{index:02}/")
        } else {
            format!("Sources/Case{index:02}/")
        }
    });
    changed.assert_impacts();
    changed.assert_hook_impacts();
}

/// 非公開のモジュールや bin crate の `pub` は、`api.rm` に出たものを impact に重ねない。
#[test]
fn rust_uses_of_removed_declarations_are_impacts() {
    let mut cases = read_cases(include_str!("../fixtures/removed_declarations/rust.txt"));
    let names = &[
        "BASE",
        "BASE_RATE",
        "Fees",
        "LEVEL",
        "LEVELS",
        "Rates",
        "apply",
        "apply_all",
        "convert",
        "convert_all",
        "demo",
        "show",
    ];
    number_names(&mut cases, names);
    let changed = Changed::new(cases);
    changed.assert_impacts();
    changed.for_each_hook(|json| {
        let found = hook_impacts(json);
        let extra: Vec<_> = found.difference(&changed.hits).collect();
        assert!(extra.is_empty(), "{extra:?}");
        // `api.rm` に出ない宣言の利用は、どれも impact に残る。
        let reported: BTreeSet<_> = array(&json["api"]["rm"])
            .map(|removal| removal["f"].as_str().unwrap().split('/').next().unwrap())
            .collect();
        let missing: Vec<_> = changed
            .hits
            .difference(&found)
            .filter(|(path, _)| !reported.contains(path.split('/').next().unwrap()))
            .collect();
        assert!(missing.is_empty(), "{missing:?}\n{json}");
    });
}

/// モジュールやクラスを名前で探す言語は、場合ごとにリポジトリを分ける。
fn assert_impacts_apart(text: &str) {
    for case in read_cases(text) {
        Changed::new(vec![case]).assert_impacts();
    }
}

#[test]
fn python_uses_of_removed_declarations_are_impacts() {
    assert_impacts_apart(include_str!("../fixtures/removed_declarations/python.txt"));
}

#[test]
fn php_uses_of_removed_declarations_are_impacts() {
    assert_impacts_apart(include_str!("../fixtures/removed_declarations/php.txt"));
}
