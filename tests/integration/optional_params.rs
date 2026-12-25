//! 末尾に省略できる引数を足しただけの変更で、直さなくてよい呼び出しを止めない (Issue #887)。
//!
//! 場合は `tests/fixtures/optional_params/<言語>.txt` に並べる (形式は `marked_cases`)。`hit` の印は、足した引数に
//! 値が渡りうるか、エラーになる行に付ける。

use super::marked_cases::*;

const NAMES: &[&str] = &[
    "Converter",
    "Rates",
    "Report",
    "Texts",
    "convert",
    "Convert",
];

/// 印を付けた行だけが影響に出る。印の無い場合の変更は、どれも `api.mod_compat` に入る。
fn assert_optional_params(text: &str, public: usize) {
    let mut cases = read_cases(text);
    number_names(&mut cases, NAMES);
    let is_marked = |case: &Case| case.lines().any(|line| line.ends_with(" hit"));
    let (broken, kept): (Vec<_>, Vec<_>) = cases.into_iter().partition(is_marked);

    let kept = Changed::new(kept);
    kept.assert_exit_code();
    kept.for_each_hook(|json| {
        let api = &json["api"];
        assert_eq!(array(&json["impacts"]).count(), 0, "{json}");
        assert_eq!(array(&api["mod"]).count(), 0, "{json}");
        let compatible = || array(&api["mod_compat"]);
        assert_eq!(compatible().count(), public, "{json}");
        assert!(
            compatible().all(|change| change["reason"] == "trailing_optional_params"),
            "{json}"
        );
    });

    let broken = Changed::new(broken);
    broken.assert_exit_code();
    broken.assert_hook_impacts();
}

macro_rules! languages {
    ($($test:ident: $file:literal, $public:literal;)*) => {
        $(
            #[test]
            fn $test() {
                let text = include_str!(concat!("../fixtures/optional_params/", $file));
                assert_optional_params(text, $public);
            }
        )*
    };
}

// 数は、印の無い場合のうち、公開 API の差分に出るもの。
languages! {
    javascript_calls_keep_working_after_optional_params: "javascript.txt", 2;
    typescript_calls_keep_working_after_optional_params: "typescript.txt", 2;
    ruby_calls_keep_working_after_optional_params: "ruby.txt", 3;
    kotlin_calls_keep_working_after_optional_params: "kotlin.txt", 2;
    swift_calls_keep_working_after_optional_params: "swift.txt", 1;
    csharp_calls_keep_working_after_optional_params: "csharp.txt", 1;
    cpp_calls_keep_working_after_optional_params: "cpp.txt", 1;
}
