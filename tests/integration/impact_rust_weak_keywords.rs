//! Rust のマクロと属性の引数に書いた `default`・`gen`・`union` の影響 (Issue #888)。
//!
//! 場合は `tests/fixtures/rust_weak_keywords.txt` に並べる (形式は `marked_cases`)。

use super::marked_cases::*;

#[test]
fn weak_keywords_in_macros_are_calls() {
    // 3 語には番号を付けられないので、場合ごとにリポジトリを分ける。
    for case in read_cases(include_str!("../fixtures/rust_weak_keywords.txt")) {
        let changed = Changed::new(vec![case]);
        changed.assert_exit_code();
        changed.assert_hook_impacts();
        changed.for_each_hook(|json| {
            let is_blocking = array(&json["blocking_categories"]).next().is_some();
            assert_eq!(is_blocking, !changed.hits.is_empty(), "{json}");
        });
    }
}
