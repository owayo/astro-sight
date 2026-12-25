//! C・C++ の定義の抜けと、型を使っただけの行を定義とみなす誤りが、影響に出ないこと (Issue #883)。
//!
//! 場合は `tests/fixtures/cpp_definitions.txt` に並べる (形式は `marked_cases`)。

use super::marked_cases::*;

const NAMES: &[&str] = &[
    "Mode", "config", "convert", "depth", "mode", "parse", "start", "stat", "twice",
];

#[test]
fn cpp_definitions_are_found_and_type_uses_are_not_definitions() {
    let mut cases = read_cases(include_str!("../fixtures/cpp_definitions.txt"));
    number_names(&mut cases, NAMES);
    let is_marked = |case: &Case| case.lines().any(|line| line.ends_with(" hit"));
    let (broken, unrelated): (Vec<_>, Vec<_>) = cases.into_iter().partition(is_marked);
    for cases in [broken, unrelated] {
        let changed = Changed::new(cases);
        changed.assert_exit_code();
        changed.assert_hook_impacts();
    }
}
