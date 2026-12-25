//! 変えた関数と同じ綴りの変数・メンバー・自前の関数を、影響と `api.mod` の呼び出しに数えない (Issue #885)。
//!
//! 場合は `tests/fixtures/own_names/<言語>.txt` に並べる (形式は `marked_cases`)。どの場合でも、変えた関数の本当の
//! 呼び出しは直してある。`hit` の印は、変えた関数を指しうるので残す行に付ける。

use super::marked_cases::*;

const NAMES: &[&str] = &["Convert", "Main", "Rates", "convert"];

/// `bucket` は、残す行の無い場合の変更が入る `api` の区分。
fn assert_own_names(text: &str, bucket: Option<&str>) {
    let mut cases = read_cases(text);
    number_names(&mut cases, NAMES);
    let is_marked = |case: &Case| case.lines().any(|line| line.ends_with(" hit"));
    let (kept, own): (Vec<_>, Vec<_>) = cases.into_iter().partition(is_marked);

    let count = own.len();
    let own = Changed::new(own);
    own.assert_exit_code();
    own.for_each_hook(|json| {
        assert_eq!(array(&json["impacts"]).count(), 0, "{json}");
        if let Some(bucket) = bucket {
            assert_eq!(array(&json["api"][bucket]).count(), count, "{json}");
        }
    });

    let kept = Changed::new(kept);
    kept.assert_exit_code();
    kept.assert_hook_impacts();
}

macro_rules! languages {
    ($($test:ident: $file:literal, $bucket:expr;)*) => {
        $(
            #[test]
            fn $test() {
                let text = include_str!(concat!("../fixtures/own_names/", $file));
                assert_own_names(text, $bucket);
            }
        )*
    };
}

languages! {
    c_names_of_the_file_are_not_calls: "c.txt", Some("mod_closed");
    // C++ のヘッダーの関数は、呼び出しを全部直しても `api.mod` に残る。
    cpp_names_of_the_file_are_not_calls: "cpp.txt", Some("mod");
    java_names_of_the_file_are_not_calls: "java.txt", Some("mod_closed");
    csharp_names_of_the_file_are_not_calls: "csharp.txt", Some("mod_closed");
    kotlin_names_of_the_file_are_not_calls: "kotlin.txt", Some("mod_closed");
    php_names_of_the_file_are_not_calls: "php.txt", Some("mod_closed");
    ruby_names_of_the_file_are_not_calls: "ruby.txt", Some("mod_closed");
    zig_names_of_the_file_are_not_calls: "zig.txt", Some("mod_closed");
    typescript_names_of_the_file_are_not_calls: "typescript.txt", Some("mod_closed");
    // 公開範囲を書かない関数は、公開 API の差分に出ない。
    swift_names_of_the_file_are_not_calls: "swift.txt", None;
}
