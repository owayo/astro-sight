//! Swift の `internal` の宣言を変えたとき、SwiftPM の別のターゲットの同じ名前を影響に載せない (Issue #900)。

use super::marked_cases::*;

#[test]
fn swift_internal_declarations_are_hidden_from_other_targets() {
    let mut cases = read_cases(include_str!("../fixtures/swift_targets.txt"));
    number_names(&mut cases, &["convert", "more", "title", "tool", "total"]);
    let changed = Changed::new(cases);
    changed.assert_impacts();
    changed.assert_hook_impacts();
}
