//! 宣言とは別の文で公開した関数とメソッドの、別のファイルに残った利用 (Issue #873)。

use super::impact_import_uses::assert_callers;
use super::support::*;

/// `convert` の引数を足した 2 つの版。
fn versions(source: &str) -> [String; 2] {
    let extended = source.replace("(value", "(value, rate");
    assert_ne!(source, extended);
    [source.to_owned(), extended]
}

fn assert_all_reported(
    definitions: &[&str],
    path: &str,
    files: &[(&str, &str)],
    expected: &[(&str, u64)],
) {
    for definition in definitions {
        let [before, after] = versions(definition);
        assert_callers(path, [&before, &after], files, expected);
    }
}

const FUNCTION: &str = "function convert(value) {\n  return value;\n}\n";

/// 名前で公開した関数は、公開の書き方と受け方によらず、残った呼び出しが出る。
#[test]
fn functions_published_by_name_reach_require_callers() {
    let declared = |tail: &str| format!("{FUNCTION}{tail}\n");
    let definitions = [
        declared("module.exports = { convert };"),
        declared("module.exports.convert = convert;"),
        declared("exports['convert'] = convert;"),
        declared("const api = { convert };\nmodule.exports = api;"),
        declared("module.exports = { convert: require('util').deprecate(convert, 'x') };"),
        declared("Object.assign(module.exports, { convert });"),
        declared("Object.defineProperty(exports, 'convert', { get: () => convert });"),
        declared("if (process.env.RATES) {\n  module.exports = { convert };\n}"),
        "exports.convert = function (value) {\n  return value;\n};\n".to_owned(),
        "module.exports.convert = (value) => value;\n".to_owned(),
        "module.exports = {\n  convert(value) {\n    return value;\n  },\n};\n".to_owned(),
        "module.exports = {\n  convert: function (value) {\n    return value;\n  },\n};\n"
            .to_owned(),
        "const app = module.exports = {};\napp.convert = (value) => value;\n".to_owned(),
    ];
    let definitions: Vec<_> = definitions.iter().map(String::as_str).collect();
    assert_all_reported(
        &definitions,
        "rates.js",
        &[
            (
                "a.js",
                "const { convert } = require('./rates');\nconvert(1);\n",
            ),
            (
                "b.js",
                "const rates = require('./rates');\nrates.convert(1);\nrates['convert'](1);\n",
            ),
            ("c.js", "require('./rates').convert(1);\n"),
            (
                "d.js",
                "const { convert: toYen } = require('./rates');\ntoYen(1);\n",
            ),
            (
                "e.js",
                "function run() {\n  const toYen = require('./rates').convert;\n  return toYen(1);\n}\nrun();\n",
            ),
            (
                "f.mjs",
                "import { convert as toYen } from './rates.js';\ntoYen(1);\n",
            ),
            (
                "index.js",
                "module.exports = { ...require('./rates'), other: 1 };\n",
            ),
            (
                "g.js",
                "const { convert } = require('./index');\nconvert(1);\n",
            ),
            // 対照: 同じ名前の別の関数、名前を隠した引数、公開し直すだけの行。
            ("other.js", "exports.convert = (value) => value;\n"),
            (
                "x.js",
                "const { convert } = require('./other');\nconvert(1);\n",
            ),
            (
                "y.js",
                "const { convert } = require('./rates');\nmodule.exports = { convert, run: (convert) => convert(1) };\n",
            ),
        ],
        &[
            ("a.js", 2),
            ("b.js", 2),
            ("b.js", 3),
            ("c.js", 1),
            ("d.js", 2),
            ("e.js", 3),
            ("f.mjs", 2),
            ("g.js", 2),
        ],
    );
}

/// `module.exports` か `export default` に入れた関数は、受ける側が付けた名前で呼ぶ。
#[test]
fn functions_published_as_the_module_are_followed_under_any_name() {
    let declared = format!("{FUNCTION}module.exports = convert;\n");
    assert_all_reported(
        &[
            &declared,
            "module.exports = function (value) {\n  return value;\n};\n",
            "module.exports = exports = (value) => value;\n",
        ],
        "rates.js",
        &[
            ("a.js", "const toYen = require('./rates');\ntoYen(1);\n"),
            ("b.js", "require('./rates')(1);\n"),
            ("index.js", "exports.toYen = require('./rates');\n"),
            ("c.js", "const lib = require('./index');\nlib.toYen(1);\n"),
            ("d.mjs", "import toYen from './rates.js';\ntoYen(1);\n"),
        ],
        &[("a.js", 2), ("b.js", 1), ("c.js", 2), ("d.mjs", 2)],
    );
    let typed = "function convert(value: number): number {\n  return value;\n}\n";
    assert_all_reported(
        &[
            &format!("{typed}export default convert;\n"),
            "export default (value: number): number => value;\n",
        ],
        "rates.ts",
        &[
            ("a.ts", "import convert from './rates';\nconvert(1);\n"),
            ("b.ts", "import toYen from './rates';\ntoYen(1);\n"),
        ],
        &[("a.ts", 2), ("b.ts", 2)],
    );
    assert_all_reported(
        &[&format!("{typed}export = convert;\n")],
        "rates.ts",
        &[("a.ts", "import toYen = require('./rates');\ntoYen(1);\n")],
        &[("a.ts", 2)],
    );
}

/// クラスを別の文で公開したときは、そのメソッドと、継承した公開していないクラスのメソッドも出る。
#[test]
fn methods_of_separately_published_classes_reach_callers() {
    let class =
        |name: &str| format!("class {name} {{\n  convert(value) {{\n    return value;\n  }}\n}}\n");
    let files: &[_] = &[(
        "a.js",
        "const { Rates } = require('./rates');\nnew Rates().convert(1);\n",
    )];
    assert_all_reported(
        &[
            &format!("{}module.exports = {{ Rates }};\n", class("Rates")),
            &format!(
                "{}exports.Rates = class extends Base {{}};\nmodule.exports.Base = Base;\n",
                class("Base")
            ),
            &format!(
                "{}class Rates extends Base {{}}\nmodule.exports = {{ Rates }};\n",
                class("Base")
            ),
        ],
        "rates.js",
        files,
        &[("a.js", 2)],
    );
    let typed = "class Rates {\n  convert(value: number): number {\n    return value;\n  }\n}\n";
    for (export, import) in [
        ("export { Rates };\n", "import { Rates } from './rates';\n"),
        ("export default Rates;\n", "import Rates from './rates';\n"),
    ] {
        assert_all_reported(
            &[&format!("{typed}{export}")],
            "rates.ts",
            &[("a.ts", &format!("{import}new Rates().convert(1);\n"))],
            &[("a.ts", 2)],
        );
    }
}

/// `impact` と `review --hook` の終了コード。
fn codes(files: &[(&str, &str, &str)]) -> [i32; 2] {
    let repo = TestRepo::new();
    repo.init_git();
    for (path, before, _) in files {
        repo.write(path, before);
    }
    repo.commit_all("before");
    for (path, _, after) in files {
        repo.write(path, after);
    }
    [&["impact", "--git"][..], &["review", "--git", "--hook"]].map(|args| {
        let output = cargo_bin()
            .args(args)
            .arg("--dir")
            .arg(repo.root())
            .output();
        output.unwrap().status.code().unwrap()
    })
}

/// CommonJS で公開した関数の変更は、壊れる呼び出しが残っているときだけ止める。
#[test]
fn published_function_changes_stop_only_when_calls_break() {
    let publish = |function: &str| format!("{function}module.exports = {{ convert }};\n");
    let before = publish(FUNCTION);
    let cart = "const { convert } = require('./rates');\nconvert(1);\n";
    for (after, cart_after, expected) in [
        (
            "function convert(value, rate) {\n  return value * rate;\n}\n",
            cart,
            1,
        ),
        (
            "function convert({ value }) {\n  return value;\n}\n",
            cart,
            1,
        ),
        (
            "async function convert(value) {\n  return value;\n}\n",
            cart,
            1,
        ),
        // 呼び出しも直した。
        (
            "function convert(value, rate) {\n  return value * rate;\n}\n",
            &cart.replace("(1)", "(1, 2)"),
            0,
        ),
        // これまでの呼び出しがそのまま使える。
        ("function convert(amount) {\n  return amount;\n}\n", cart, 0),
        (
            "function convert(value, rate = 1) {\n  return value * rate;\n}\n",
            cart,
            0,
        ),
        (
            "function convert(value = 0, ...rest) {\n  return value;\n}\n",
            cart,
            0,
        ),
        ("const convert = (value) => value;\n", cart, 0),
        (
            "function convert(value) {\n  return value + 1;\n}\n",
            cart,
            0,
        ),
    ] {
        let after = publish(after);
        let files = [
            ("rates.js", before.as_str(), after.as_str()),
            ("cart.js", cart, cart_after),
        ];
        assert_eq!(codes(&files), [expected; 2], "{after}{cart_after}");
    }
    // 公開していない関数、関数の中の `exports`、関数でない公開、使う側の無い変更。
    let helper = |tail: &str| {
        format!(
            "function helper(value) {{\n  return value;\n}}\nfunction run() {{\n  return helper(1);\n}}\n{tail}"
        )
    };
    let user = "const { run } = require('./rates');\nconst own = { helper: (value) => value };\nrun(own.helper(1));\n";
    for (before, user) in [
        (helper("module.exports = { run };\n"), user),
        (helper("module.exports = require('./wrap')(run);\n"), user),
        (
            helper(
                "function local() {\n  const exports = {};\n  exports.helper = helper;\n}\nmodule.exports = { run, local };\n",
            ),
            user,
        ),
        (publish(FUNCTION), "require('./rates');\n"),
    ] {
        let after = before
            .replace("(value) {", "(value, rate) {")
            .replace("helper(1)", "helper(1, 1)");
        assert_eq!(
            codes(&[("rates.js", &before, &after), ("cart.js", user, user)]),
            [0; 2],
            "{before}"
        );
    }
    let limit = |value: &str| format!("const LIMIT = {value};\nmodule.exports = {{ LIMIT }};\n");
    let cart = "const { LIMIT } = require('./rates');\nLIMIT.toFixed(1);\n";
    assert_eq!(
        codes(&[
            ("rates.js", &limit("1"), &limit("2")),
            ("cart.js", cart, cart)
        ]),
        [0; 2]
    );
}

/// 公開名を消すか変えたら、残った利用が出る。
#[test]
fn removed_public_names_are_reported_where_they_are_still_read() {
    let functions = "function convert(value) {\n  return value;\n}\nfunction round(value) {\n  return value;\n}\n";
    let files = |tail: &str| format!("{functions}module.exports = {tail};\n");
    let users: &[(&str, &str)] = &[
        (
            "a.js",
            "const { convert, round } = require('./rates');\nround(convert(1));\n",
        ),
        (
            "b.js",
            "const rates = require('./rates');\nrates.round(1);\n",
        ),
        ("c.js", "require('./rates').round(1);\n"),
        // 対照: 別のモジュールの同じ名前と、残した名前だけを使うファイル。
        ("other.js", "exports.round = (value) => value;\n"),
        ("x.js", "const { round } = require('./other');\nround(1);\n"),
        (
            "y.js",
            "const { convert } = require('./rates');\nconvert(1);\n",
        ),
    ];
    let expected = &[("a.js", 1), ("b.js", 2), ("c.js", 1)];
    let before = files("{ convert, round }");
    for after in [
        files("{ convert }"),
        files("{ convert, toInt: round }"),
        "exports.convert = (value) => value;\n".to_owned(),
    ] {
        assert_callers("rates.js", [&before, &after], users, expected);
    }
    // 名前を渡し続ける書き換え。
    let split = [("round.js", "exports.round = (value) => value;\n")];
    for after in [
        files("{ convert, round: (value) => value }"),
        files("{ convert, ...require('./round') }"),
        format!("{functions}exports.convert = convert;\nexports.round = round;\n"),
    ] {
        assert_callers(
            "rates.js",
            [&before, &after],
            &[users, &split].concat(),
            &[],
        );
    }
}
