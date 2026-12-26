//! フィールド・プロパティ・定数・列挙子を改名するか消して、別のファイルに残った利用を影響に出す (Issue #877)。
//!
//! 場合は `tests/fixtures/removed_fields/<言語>.txt` に並べる (形式は `marked_cases`)。`hit` の印は直さないと壊れる
//! 行に、`low` の印は受け手の型が分からない行に付ける。

use super::marked_cases::*;

/// 場合の間で混ざらないように、番号を付ける型の名前。
const TYPES: &[&str] = &[
    "Base", "Big", "Color", "Config", "Limits", "Order", "Other", "Own", "Pack", "Price", "Rate",
    "Report", "Tax",
];

fn assert_leftovers(text: &str) {
    let mut cases = read_cases(text);
    number_names(&mut cases, TYPES);
    let changed = Changed::new(cases);
    changed.assert_impacts();
    changed.assert_hook_impacts();
}

macro_rules! languages {
    ($($test:ident: $file:literal;)*) => {
        $(
            #[test]
            fn $test() {
                let text = include_str!(concat!("../fixtures/removed_fields/", $file));
                assert_leftovers(text);
            }
        )*
    };
}

languages! {
    java_leftovers_of_removed_fields: "java.txt";
    csharp_leftovers_of_removed_fields: "csharp.txt";
    kotlin_leftovers_of_removed_fields: "kotlin.txt";
    swift_leftovers_of_removed_fields: "swift.txt";
    php_leftovers_of_removed_fields: "php.txt";
    python_leftovers_of_removed_fields: "python.txt";
    ruby_leftovers_of_removed_fields: "ruby.txt";
    javascript_leftovers_of_removed_fields: "javascript.txt";
    go_leftovers_of_removed_fields: "go.txt";
    c_leftovers_of_removed_fields: "c.txt";
    cpp_leftovers_of_removed_fields: "cpp.txt";
    zig_leftovers_of_removed_fields: "zig.txt";
}
