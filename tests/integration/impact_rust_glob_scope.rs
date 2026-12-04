//! テストのモジュール (`#[cfg(test)]` のインラインのモジュール) の `use super::*` を、モジュールの
//! 外の、関数を指しえない位置の bare な参照の証拠にしない (Issue #648)。

use super::support::*;

/// crate root。マクロの展開で生成した `#[macro_export]` のマクロを `crate::` から呼ぶ対照のために、
/// 既定では拒否される lint を許す。
const MAIN: &str = "#![allow(macro_expanded_macro_exports_accessed_by_absolute_paths)]\n\nmod tray;\nmod ui;\n\nfn main() {\n    ui::run(1);\n    tray::start();\n}\n";

/// 変更する自由関数と、変更しない同名のメソッド。
const UI: &str = "pub struct Cleanup(u32);\n\nimpl Cleanup {\n    fn run(&self) -> u32 {\n        self.0\n    }\n}\n\npub fn run(x: u32) -> u32 {\n    Cleanup(x).run()\n}\n";

/// 変更した関数と同じ package で、テストのモジュールの `use super::*` のほかに証拠の無いファイル。
const TRAY: &str = r#"enum Command {
    Open,
}

impl Command {
    fn run(&self, n: u32) -> u32 {
        n
    }
}

pub fn start() -> u32 {
    let command = Command::Open;
    command.run(1) + Command::Open.run(2)
}

pub fn recent(runs: &[u32], now: u32) -> bool {
    runs.iter().any(|run| *run + 1 <= now)
}

pub fn status(last: Option<u32>) -> u32 {
    match last {
        Some(run) => run + 1,
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts() {
        assert_eq!(start(), 3);
    }
}
"#;

/// 別の package のファイル。標準のマクロの写しで読む `format!` の引数を含み、テストのモジュールは
/// 標準でないマクロを使う。
const STORE: &str = r#"pub struct Run {
    pub id: String,
}

pub fn record(runs: &[Run]) -> Vec<String> {
    runs.iter().map(|run| run.id.clone()).collect()
}

pub fn labels(runs: &[Run]) -> Vec<String> {
    runs.iter()
        .map(|run| {
            format!("{}", run.id)
        })
        .collect()
}

pub fn store_rows(_: &str, rows: usize) -> usize {
    rows
}

pub fn ids(runs: Vec<Run>) -> Vec<String> {
    runs.into_iter().map(|run| run.id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty() {
        assert!(ids(Vec::new()).is_empty());
        assert_eq!(store_rows("check", params![1]), 0);
    }
}
"#;

/// 標準のマクロの写しの座標: `matches!` の書き換えは式を長くし、同じ行の後ろの列を写しで右へ
/// ずらす。テストのモジュールの始まる行では、モジュールの直前の引数の写しの列を元のソースの範囲に
/// 当てるとモジュールの中に入り、終わる行では、モジュールの直後の引数の元の列を写しの範囲に当てると
/// モジュールの中に入る。正しくはどちらも外の参照として振り分ける。写しは `use super::*` を持つ
/// モジュールの中のマクロを書き換えないので、終わる行のテストのモジュールには glob を置かず、glob は
/// 別のテストのモジュールに置く。多バイト文字を含み、ファイルは CRLF で書く。
const SHAPES: &str = r#"pub fn before(runs: &[(u32, u32)]) -> bool {
    runs.iter().any(|run| matches!(run.0, 1) && matches!(run.1, 2) && matches!(run.0, 3) && matches!(run.1, 4)) } #[cfg(test)]
mod tests {
    fn shapes() -> bool { matches!(1, 1) && matches!(2, 2) && matches!(3, 3) && matches!(4, 4) && matches!(5, 5) && matches!(6, 6) } } pub fn after(runs: &[(u32, u32)]) -> Vec<String> { runs.iter().map(|run| format!("é{}", run.1)).collect()
}

#[cfg(test)]
mod checks {
    use super::*;
}
"#;

/// テストのモジュールの `use super::*` のほかに証拠の無いファイルで、関数を指しえないと位置から言えない
/// 参照。標準でないマクロの引数は展開で変更した関数の呼び出しになりうる (`params!` は `run.id,` を
/// `crate::ui::run(1)` に変える)。値として渡す関数・演算子の右辺・属性マクロが書き換えうる項目の中・
/// 文の位置のマクロ (`bring_run!`。`MACROS` で定義し、参照ファイルの構文木からは見えない `use` を足す)
/// が持ち込む関数の裸の呼び出しも同じ。
const OPAQUE: &str = r#"macro_rules! params {
    ($name:ident . $field:ident,) => {
        crate::ui::$name(1)
    };
}

pub struct Row {
    pub id: u32,
}

pub fn save(run: &Row) -> u32 {
    params![
        run.id,
    ]
}

pub fn record(run: &Row) {
    log::info!(
        "{}",
        run.id
    );
}

pub async fn fetch() -> Option<u32> {
    let run = async { 1 };
    tokio::select! {
        output = run => Some(output),
    }
}

pub fn apply(values: &[u32]) -> Vec<u32> {
    bring_run!();
    values.iter().copied().map(run).collect()
}

pub struct Pipeline(u32);

impl<F: Fn(u32) -> u32> std::ops::Shr<F> for Pipeline {
    type Output = Pipeline;

    fn shr(self, f: F) -> Pipeline {
        Pipeline(f(self.0))
    }
}

pub fn chain(pipeline: Pipeline) -> Pipeline {
    bring_run!();
    pipeline >> run
}

#[helpers::rewrite]
pub fn traced(rows: &[Row]) -> u32 {
    rows.iter().map(|run| run.id + 1).sum()
}

pub fn direct() -> u32 {
    bring_run!();
    run(16)
}

#[cfg(test)]
mod tests {
    use super::*;
}
"#;

/// 文の位置で変更した関数を持ち込むマクロ (`#[macro_use] mod macros;` で後ろのモジュールに見せる)。
const MACROS: &str = "macro_rules! bring_run {\n    () => {\n        #[allow(unused_imports)]\n        use crate::ui::run;\n    };\n}\n";

/// 変更した関数を glob で持ち込むインラインのモジュールと関数の block の中の、本物の呼び出し。
const MODES: &str = r#"mod nested {
    use crate::ui::*;

    pub fn call() -> u32 {
        run(3)
    }
}

pub fn local() -> u32 {
    use crate::ui::*;
    run(4)
}

pub fn outside() -> u32 {
    nested::call()
}
"#;

/// 親が glob で持ち込んだ関数を、子のモジュールが `use super::*` で使う本物の呼び出し。
const JOBS: &str = r#"use crate::ui::*;

pub fn job() -> u32 {
    run(5)
}

mod helpers {
    use super::*;

    pub fn helper() -> u32 {
        run(6)
    }
}
"#;

/// 外のマクロの本体の名前は、展開した位置 (テストのモジュール) の import で変更した関数を指す。
const FIRE: &str = r#"macro_rules! fire {
    () => {
        run(7)
    };
}

pub fn idle() -> u32 {
    0
}

#[cfg(test)]
mod checks {
    use crate::ui::{run};

    #[test]
    fn exercise() {
        assert_eq!(fire!(), 7);
    }
}
"#;

/// テストのモジュールが `#[macro_export]` で公開したマクロを外で展開し、import を作る。
const WIRE: &str = r#"#[cfg(test)]
mod checks {
    #[macro_export]
    macro_rules! wire {
        () => {
            use $crate::ui::run;
        };
    }
}

#[cfg(test)]
crate::wire!();

pub fn outside() -> u32 {
    run(8)
}
"#;

/// テストのモジュールの中のマクロの呼び出しが `#[macro_export]` のマクロを生成し、外で展開して
/// import を作る。
const ITEM: &str = r#"macro_rules! item {
    ($i:item) => {
        $i
    };
}

#[cfg(test)]
mod checks {
    item! {
        #[macro_export]
        macro_rules! wire_item {
            () => {
                use crate::ui::run;
            };
        }
    }
}

pub fn outside() -> u32 {
    #[cfg(test)]
    {
        crate::wire_item!();
        run(9)
    }
    #[cfg(not(test))]
    {
        0
    }
}
"#;

/// テストのモジュールが親へ再公開した glob を、外のマクロが import する。
const REEXPORT: &str = r#"macro_rules! bring {
    ($m:ident, $f:ident) => {
        use $m::$f;
    };
}

#[cfg(test)]
mod checks {
    pub(super) use crate::ui::*;
}

pub fn outside() -> u32 {
    #[cfg(test)]
    {
        bring!(checks, run);
        run(10)
    }
    #[cfg(not(test))]
    {
        0
    }
}
"#;

/// 別のマクロの引数に書いた `macro_rules!` の本体の名前は、展開した位置 (テストのモジュール) の
/// import で変更した関数を指す。
const NESTED_FIRE: &str = r#"macro_rules! item {
    ($i:item) => {
        $i
    };
}

item! {
    macro_rules! fire_nested {
        () => {
            run(11)
        };
    }
}

pub fn idle() -> u32 {
    0
}

#[cfg(test)]
mod checks {
    use crate::ui::{run};

    #[test]
    fn exercise() {
        assert_eq!(fire_nested!(), 11);
    }
}
"#;

/// 同じファイルのマクロを、テストのモジュールの中の無名定数で展開して `#[macro_export]` の
/// マクロを公開し、外で展開して import を作る。
const INSTALL: &str = r#"macro_rules! install {
    ($path:path) => {
        #[macro_export]
        macro_rules! bring_installed {
            () => {
                use $path;
            };
        }
    };
}

#[cfg(test)]
mod checks {
    const _: () = {
        install!(crate::ui::run);
    };
}

pub fn outside() -> u32 {
    #[cfg(test)]
    {
        crate::bring_installed!();
        run(12)
    }
    #[cfg(not(test))]
    {
        0
    }
}
"#;

/// 項目の位置のマクロが受け取った `use` の glob で、変更した関数を持ち込む (構文木には `use` の
/// 宣言として現れない)。
const ITEMS: &str = r#"macro_rules! items {
    ($($i:item)*) => {
        $($i)*
    };
}

items! {
    use crate::ui::*;
}

pub fn outside() -> u32 {
    run(13)
}

#[cfg(test)]
mod checks {
    use super::*;
}
"#;

/// マクロの引数が、生成するマクロの本体に移り、テストのモジュールの import で解決される。
const DEFINE: &str = r#"macro_rules! define {
    ($name:ident, $body:expr) => {
        macro_rules! $name {
            () => {
                $body
            };
        }
    };
}

define!(
    fire_defined,
    run(14)
);

#[cfg(test)]
mod checks {
    use crate::ui::run;

    pub fn exercise() -> u32 {
        fire_defined!()
    }
}
"#;

/// `include!` で取り込むファイルの `use` で、変更した関数を持ち込む。
const INCLUDE: &str = r#"include!("imports.inc");

pub fn outside() -> u32 {
    run(15)
}

#[cfg(test)]
mod checks {
    use super::*;
}
"#;

/// `extra` の `app/src` の直下の `.rs` はクレートの子のモジュールとして足し (`macros.rs` は
/// `#[macro_use]` を付ける)、ほかのファイルはそのまま置く。
fn workspace(extra: &[(&str, &str)]) -> TestRepo {
    let repo = TestRepo::new();
    repo.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"store\"]\nresolver = \"3\"\n",
    );
    repo.create_dir_all("app/src");
    repo.write(
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nstore = { path = \"../store\" }\n",
    );
    repo.create_dir_all("store/src");
    repo.write(
        "store/Cargo.toml",
        "[package]\nname = \"store\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nlog = \"0.4\"\n",
    );
    repo.write("app/src/ui.rs", UI);
    repo.write("app/src/tray.rs", TRAY);
    repo.write("store/src/lib.rs", STORE);
    let mut modules = String::new();
    for (path, content) in extra {
        if let Some(module) = path
            .strip_prefix("app/src/")
            .and_then(|name| name.strip_suffix(".rs"))
            .filter(|name| !name.contains('/'))
        {
            if module == "macros" {
                modules.push_str("#[macro_use]\n");
            }
            modules.push_str(&format!("mod {module};\n"));
        }
        if let Some((parent, _)) = path.rsplit_once('/') {
            repo.create_dir_all(parent);
        }
        repo.write(path, content);
    }
    let main = MAIN.replace("mod tray;\n", &format!("{modules}mod tray;\n"));
    repo.write("app/src/main.rs", &main);
    repo.init_git();
    repo.commit_all("initial");
    // 自由関数 `run` に引数を足し、唯一の呼び出し元も直す。
    repo.write(
        "app/src/ui.rs",
        UI.replace(
            "pub fn run(x: u32) -> u32 {\n    Cleanup(x).run()",
            "pub fn run(x: u32, verbose: bool) -> u32 {\n    let _ = verbose;\n    Cleanup(x).run()",
        ),
    );
    repo.write(
        "app/src/main.rs",
        main.replace("ui::run(1);", "ui::run(1, true);"),
    );
    repo
}

/// 前後の空白を除いた内容が `line` に一致する行 (0 起点)。
fn line_of(source: &str, line: &str) -> u64 {
    source
        .lines()
        .position(|text| text.trim() == line)
        .unwrap_or_else(|| panic!("{line} が見つからない")) as u64
}

fn lines_of(source: &str, lines: &[&str]) -> Vec<u64> {
    let mut found: Vec<u64> = lines.iter().map(|line| line_of(source, line)).collect();
    found.sort_unstable();
    found
}

/// `app/src/ui.rs` の変更の `bucket` にある、`path` の caller の行 (0 起点)。
fn caller_lines(context: &serde_json::Value, bucket: &str, path: &str) -> Vec<u64> {
    let mut lines: Vec<u64> = context["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|change| change["path"] == "app/src/ui.rs")
        .flat_map(|change| change[bucket].as_array().into_iter().flatten())
        .filter(|caller| caller["path"] == path)
        .map(|caller| caller["line"].as_u64().unwrap())
        .collect();
    lines.sort_unstable();
    lines.dedup();
    lines
}

fn impact(repo: &TestRepo) -> std::process::Output {
    cargo_bin()
        .args(["impact", "--git", "--dir"])
        .arg(repo.root())
        .output()
        .expect("impact")
}

#[test]
fn unchanged_method_can_observe_the_free_function_signature() {
    const CALLER: &str = "pub fn invoke(task: &crate::ui::Task) {\n    let _ = task.run();\n}\n#[cfg(test)]\nmod tests { use super::*; }\n";
    for (method, free, updated, blocking) in [
        (
            "fn run(&self) -> impl Copy { run(0) }",
            "pub fn run(_: u8) -> u8 { 0 }",
            "pub fn run(_: u8) -> u64 { 0 }",
            true,
        ),
        (
            "fn run(&self) -> Option<[u8; width(chosen)]> { None }",
            "pub fn run(_: u8) {}",
            "pub fn run(_: u64) {}",
            true,
        ),
        (
            "fn run(&self) -> u8 { 0 }",
            "pub fn run(_: u8) -> u8 { 0 }",
            "pub fn run(_: u8) -> u64 { 0 }",
            false,
        ),
    ] {
        let repo = TestRepo::new();
        repo.create_dir_all("app/src");
        repo.write(
            "app/Cargo.toml",
            "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n",
        );
        repo.write(
            "app/src/main.rs",
            "mod ui; mod caller; fn main() { caller::invoke(&ui::Task); }\n",
        );
        repo.write("app/src/caller.rs", CALLER);
        let prefix = "use self::run as chosen;\nconst fn width<T>(_: fn(T)) -> usize { core::mem::size_of::<T>() }\n";
        let ui = |function: &str| {
            format!("{prefix}pub struct Task;\nimpl Task {{ pub {method} }}\n{function}\n")
        };
        repo.write("app/src/ui.rs", ui(free));
        repo.init_git();
        repo.commit_all("initial");
        repo.write("app/src/ui.rs", ui(updated));
        let result = repo.run_json("context", &["--git"]);
        let expected = vec![line_of(CALLER, "let _ = task.run();")];
        let (normal, low) = if blocking {
            (expected, vec![])
        } else {
            (vec![], expected)
        };
        assert_eq!(
            caller_lines(&result, "impacted_callers", "app/src/caller.rs"),
            normal,
            "{method}"
        );
        assert_eq!(
            caller_lines(&result, "low_confidence_callers", "app/src/caller.rs"),
            low,
            "{method}"
        );
    }
}

const TRAY_METHOD: &str = "command.run(1) + Command::Open.run(2)";
/// クロージャの引数をデータとして使う行 (参照外しの値の演算)。引数の束縛と証明するので、どちらの
/// caller にも出さない。
const TRAY_BINDING: &str = "runs.iter().any(|run| *run + 1 <= now)";
const TRAY_LOW: &[&str] = &["Some(run) => run + 1,"];

/// クロージャの引数をデータとして使う行 (フィールドの値のメソッド呼び出し)。`TRAY_BINDING` と同じく
/// どちらの caller にも出さない。
const STORE_BINDING: &str = "runs.iter().map(|run| run.id.clone()).collect()";
const STORE_LOW: &[&str] = &[
    "format!(\"{}\", run.id)",
    "runs.into_iter().map(|run| run.id).collect()",
];

const SHAPES_LOW: &[&str] = &[
    "runs.iter().any(|run| matches!(run.0, 1) && matches!(run.1, 2) && matches!(run.0, 3) && matches!(run.1, 4)) } #[cfg(test)]",
    "fn shapes() -> bool { matches!(1, 1) && matches!(2, 2) && matches!(3, 3) && matches!(4, 4) && matches!(5, 5) && matches!(6, 6) } } pub fn after(runs: &[(u32, u32)]) -> Vec<String> { runs.iter().map(|run| format!(\"é{}\", run.1)).collect()",
];

/// テストモジュール外の束縛や値の参照は低確信度にする。ただし、クロージャの引数をデータとして使う
/// 位置 (参照外しの値の演算、フィールドの値のメソッド呼び出し) は引数の束縛と証明し、どちらにも出さない。
/// 標準マクロの引数は、展開による列のずれ・CRLF・多バイト文字があっても元の参照に対応させる。
/// 所有値のメソッドと同名の自由関数がある場合、型の証拠を指定しなければ未解決に残す。
#[test]
fn test_module_glob_does_not_promote_outer_references() {
    let shapes = SHAPES.replace('\n', "\r\n");
    let repo = workspace(&[("app/src/shapes.rs", shapes.as_str())]);
    let output = impact(&repo);
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let context = repo.run_json("context", &["--git"]);
    for (path, source, low, blocking) in [
        ("app/src/tray.rs", TRAY, TRAY_LOW, &[TRAY_METHOD][..]),
        ("store/src/lib.rs", STORE, STORE_LOW, &[][..]),
        ("app/src/shapes.rs", SHAPES, SHAPES_LOW, &[][..]),
    ] {
        assert_eq!(
            caller_lines(&context, "impacted_callers", path),
            lines_of(source, blocking),
            "{path}: {context}"
        );
        assert_eq!(
            caller_lines(&context, "low_confidence_callers", path),
            lines_of(source, low),
            "{path}: {context}"
        );
    }
    // refs は出現をそのまま返す (判定は impact の側だけで変える)。
    let refs = repo.run_json("refs", &["--name", "run"]);
    for (path, line) in [
        ("app/src/tray.rs", line_of(TRAY, TRAY_BINDING)),
        ("app/src/tray.rs", line_of(TRAY, TRAY_METHOD)),
        ("store/src/lib.rs", line_of(STORE, STORE_BINDING)),
    ] {
        assert!(
            refs["refs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["path"] == path && r["ln"] == line),
            "{path}:{line}: {refs}"
        );
    }
}

/// 対照: テストのモジュールの外の glob (インラインのモジュール・関数の block・ファイルの先頭と子の
/// `use super::*`) の中の本物の呼び出しは、従来どおり impacted_callers に残し、impact は終了コード 1。
/// テストのモジュールの明示の import・経路・再公開 (外のマクロの本体を中で展開する、`#[macro_export]`
/// のマクロを定義・生成する、マクロの引数で経路を渡す、glob を親へ再公開する) と、外に見えない
/// import を足しうる項目の位置のマクロ・`include!` のあるファイルの本物の呼び出しも残す。
/// テストのモジュールの `use super::*` だけが証拠のファイルでも、関数を指しえないと位置から言えない
/// 参照 (標準でないマクロの引数・値として渡す関数・演算子の右辺・属性マクロの付いた項目の中・
/// 裸の呼び出し) は残す。
#[test]
fn real_callers_outside_test_modules_stay_blocking() {
    let repo = workspace(&[
        ("app/src/macros.rs", MACROS),
        ("app/src/opaque.rs", OPAQUE),
        ("app/src/modes.rs", MODES),
        ("app/src/jobs.rs", JOBS),
        ("app/src/fire.rs", FIRE),
        ("app/src/wire.rs", WIRE),
        ("app/src/item.rs", ITEM),
        ("app/src/reexport.rs", REEXPORT),
        ("app/src/nested_fire.rs", NESTED_FIRE),
        ("app/src/install.rs", INSTALL),
        ("app/src/items.rs", ITEMS),
        ("app/src/define.rs", DEFINE),
        ("app/src/include.rs", INCLUDE),
        ("app/src/imports.inc", "use crate::ui::run;\n"),
    ]);
    let output = impact(&repo);
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let context = repo.run_json("context", &["--git"]);
    for (path, source, lines) in [
        (
            "app/src/opaque.rs",
            OPAQUE,
            &[
                "run.id,",
                "run.id",
                "output = run => Some(output),",
                "values.iter().copied().map(run).collect()",
                "pipeline >> run",
                "rows.iter().map(|run| run.id + 1).sum()",
                "run(16)",
            ][..],
        ),
        ("app/src/modes.rs", MODES, &["run(3)", "run(4)"][..]),
        ("app/src/jobs.rs", JOBS, &["run(5)", "run(6)"][..]),
        ("app/src/fire.rs", FIRE, &["run(7)"][..]),
        ("app/src/wire.rs", WIRE, &["run(8)"][..]),
        ("app/src/item.rs", ITEM, &["run(9)"][..]),
        ("app/src/nested_fire.rs", NESTED_FIRE, &["run(11)"][..]),
        ("app/src/install.rs", INSTALL, &["run(12)"][..]),
        ("app/src/items.rs", ITEMS, &["run(13)"][..]),
        ("app/src/define.rs", DEFINE, &["run(14)"][..]),
        ("app/src/include.rs", INCLUDE, &["run(15)"][..]),
    ] {
        assert_eq!(
            caller_lines(&context, "impacted_callers", path),
            lines_of(source, lines),
            "{path}: {context}"
        );
    }
    // マクロの引数の `bring!(checks, run)` の行は、行のマクロの判定でも残る。確かめたいのは次の行。
    assert!(
        caller_lines(&context, "impacted_callers", "app/src/reexport.rs")
            .contains(&line_of(REEXPORT, "run(10)")),
        "{context}"
    );
}

/// 差分の変更が通常の自由関数の変更だけでないとき (自由関数と同じ名前のメソッドやバリアントも
/// 変えた、Rust 以外のファイルも変えた)、テストのモジュールの `use super::*` だけが証拠のファイルの
/// 参照は、関数を指しえない位置でも impacted_callers に残す (受け手の後ろの名前は変えたメソッドの
/// 呼び出し、パターンの名前は変えたバリアントでありうる。Rust 以外のファイルは `include!` や
/// ビルドスクリプトの入力になりうる)。対照: 自由関数だけを変えたときは low_confidence_callers に回す。
#[test]
fn same_name_changes_keep_references_blocking() {
    const UI: &str = "pub fn run(x: u32) -> u32 {\n    x\n}\n\npub struct Task;\n\nimpl Task {\n    pub fn run(&self, x: u32) -> u32 {\n        x\n    }\n}\n\npub enum Mode {\n    run(u32),\n}\n";
    // 文の位置のマクロ (`MACROS`) が、`payload` のブロックにだけバリアントを持ち込む。参照のある
    // ファイルの証拠はテストの glob だけ。
    const MACROS: &str = "macro_rules! bring_variant {\n    () => {\n        #[allow(unused_imports)]\n        use crate::ui::Mode::run;\n    };\n}\n";
    const CALLER: &str = r#"pub struct Row {
    pub id: u32,
}

pub fn invoke(task: &crate::ui::Task) -> u32 {
    task.run(1)
}

pub fn total(rows: &[Row]) -> u32 {
    rows.iter().map(|run| run.id).sum()
}

pub fn payload(mode: crate::ui::Mode) -> u32 {
    bring_variant!();
    match mode {
        run(n) => n,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
}
"#;
    const MAIN: &str = "#[macro_use]\nmod macros;\nmod caller;\nmod ui;\n\nfn main() {\n    ui::run(1);\n    ui::Task.run(2);\n}\n";
    let references = lines_of(
        CALLER,
        &[
            "task.run(1)",
            "rows.iter().map(|run| run.id).sum()",
            "run(n) => n,",
        ],
    );
    let free_function =
        |ui: &str| ui.replacen("pub fn run(x: u32)", "pub fn run(x: u32, verbose: bool)", 1);
    // (場合, 変更後の ui.rs, 変更後の main.rs, Rust 以外のファイルも変えるか, 下げないか)
    for (label, ui, main, readme, blocking) in [
        (
            "メソッドも変える",
            free_function(UI).replace(
                "pub fn run(&self, x: u32)",
                "pub fn run(&self, x: u32, verbose: bool)",
            ),
            MAIN.replace("ui::Task.run(2);", "ui::Task.run(2, true);"),
            false,
            true,
        ),
        (
            "バリアントも変える",
            free_function(UI).replace("run(u32),", "run(u32, u32),"),
            MAIN.to_owned(),
            false,
            true,
        ),
        (
            "Rust 以外のファイルも変える",
            free_function(UI),
            MAIN.to_owned(),
            true,
            true,
        ),
        (
            "自由関数だけを変える",
            free_function(UI),
            MAIN.to_owned(),
            false,
            false,
        ),
    ] {
        let repo = TestRepo::new();
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        repo.create_dir_all("src");
        repo.write("src/main.rs", MAIN);
        repo.write("src/ui.rs", UI);
        repo.write("src/macros.rs", MACROS);
        repo.write("src/caller.rs", CALLER);
        repo.write(
            "README.md",
            "# app
",
        );
        repo.init_git();
        repo.commit_all("initial");
        if readme {
            repo.write(
                "README.md",
                "# app

run に引数を足した。
",
            );
        }
        repo.write("src/ui.rs", ui);
        repo.write(
            "src/main.rs",
            main.replace("ui::run(1);", "ui::run(1, true);"),
        );
        let context = repo.run_json("context", &["--git"]);
        let lines = |bucket: &str| -> Vec<u64> {
            let mut lines: Vec<u64> = context["changes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|change| change["path"] == "src/ui.rs")
                .flat_map(|change| change[bucket].as_array().into_iter().flatten())
                .filter(|caller| caller["path"] == "src/caller.rs")
                .map(|caller| caller["line"].as_u64().unwrap())
                .collect();
            lines.sort_unstable();
            lines.dedup();
            lines
        };
        let (normal, low) = if blocking {
            (references.clone(), Vec::new())
        } else {
            (Vec::new(), references.clone())
        };
        assert_eq!(lines("impacted_callers"), normal, "{label}: {context}");
        assert_eq!(lines("low_confidence_callers"), low, "{label}: {context}");
    }
}

/// 差分の入力で、旧新のパスが違う変更 (`include!` の基準のディレクトリが変わる rename) や、新側と
/// 合わない追加ファイルの hunk (旧側の行を持つ・追加行が新側のファイルと違う・空のファイルに行を足す
/// 矛盾したパッチ) があれば、関数を指しえない位置の参照も impacted_callers に残す。対照: 自由関数の
/// 変更だけの差分と、新側と合う追加ファイルの hunk では low_confidence_callers に回す。
#[test]
fn diff_input_renames_and_inconsistent_additions_keep_references_blocking() {
    const UI: &str = "pub fn run(x: u32) -> u32 {\n    x\n}\n\npub struct Task;\n\nimpl Task {\n    pub fn run(&self, x: u32) -> u32 {\n        x\n    }\n}\n";
    const CALLER: &str = "pub fn invoke(task: &crate::ui::Task) -> u32 {\n    task.run(1)\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n}\n";
    const MAIN: &str = "mod caller;\nmod moved;\nmod ui;\n\nfn main() {\n    ui::run(1);\n}\n";
    const BASE_DIFF: &str = "diff --git a/src/ui.rs b/src/ui.rs\nindex 1111111..2222222 100644\n--- a/src/ui.rs\n+++ b/src/ui.rs\n@@ -1,3 +1,4 @@\n-pub fn run(x: u32) -> u32 {\n+pub fn run(x: u32, verbose: bool) -> u32 {\n+    let _ = verbose;\n     x\n }\ndiff --git a/src/main.rs b/src/main.rs\nindex 3333333..4444444 100644\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -5,3 +5,3 @@\n fn main() {\n-    ui::run(1);\n+    ui::run(1, true);\n }\n";
    const RENAME: &str = "diff --git a/src/moved.rs b/src/moved/mod.rs\nsimilarity index 66%\nrename from src/moved.rs\nrename to src/moved/mod.rs\nindex 5555555..6666666 100644\n--- a/src/moved.rs\n+++ b/src/moved/mod.rs\n@@ -1,3 +1,3 @@\n pub fn marker() -> u8 {\n-    1\n+    2\n }\n";
    const ADDED_HEADER: &str = "diff --git a/tests/extra.rs b/tests/extra.rs\nnew file mode 100644\nindex 0000000..7777777\n--- /dev/null\n+++ b/tests/extra.rs\n";
    let inconsistent = format!(
        "{ADDED_HEADER}@@ -1 +1 @@\n-impl crate::ui::Task {{ pub fn run(&self, _: u32) {{}} }}\n+pub fn spare() {{}}\n"
    );
    let mismatched = format!(
        "{ADDED_HEADER}@@ -0,0 +1 @@\n+impl crate::ui::Task {{ pub fn run(&self, _: bool) {{}} }}\n"
    );
    let consistent = format!("{ADDED_HEADER}@@ -0,0 +1 @@\n+pub fn spare() {{}}\n");
    // 空のファイルは 0 行で、空行 1 行の追加とは合わない。
    let empty_line = format!("{ADDED_HEADER}@@ -0,0 +1 @@\n+\n");
    const SPARE: Option<&str> = Some("pub fn spare() {}\n");
    for (label, extra, rename, added, blocking) in [
        ("自由関数の変更だけ", String::new(), false, None, false),
        ("rename も含む", RENAME.to_owned(), true, None, true),
        (
            "旧側の行を持つ追加ファイル",
            inconsistent,
            false,
            SPARE,
            true,
        ),
        ("新側と違う追加行", mismatched, false, SPARE, true),
        ("空のファイルへの追加行", empty_line, false, Some(""), true),
        ("追加ファイル", consistent, false, SPARE, false),
    ] {
        let repo = TestRepo::new();
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        repo.create_dir_all("src");
        repo.write("src/main.rs", MAIN);
        repo.write("src/ui.rs", UI);
        repo.write("src/caller.rs", CALLER);
        repo.write("src/moved.rs", "pub fn marker() -> u8 {\n    1\n}\n");
        repo.init_git();
        repo.commit_all("initial");
        repo.write(
            "src/ui.rs",
            UI.replacen(
                "pub fn run(x: u32) -> u32 {\n",
                "pub fn run(x: u32, verbose: bool) -> u32 {\n    let _ = verbose;\n",
                1,
            ),
        );
        repo.write(
            "src/main.rs",
            MAIN.replace("ui::run(1);", "ui::run(1, true);"),
        );
        if rename {
            repo.remove_file("src/moved.rs");
            repo.create_dir_all("src/moved");
            repo.write("src/moved/mod.rs", "pub fn marker() -> u8 {\n    2\n}\n");
        }
        if let Some(content) = added {
            repo.create_dir_all("tests");
            repo.write("tests/extra.rs", content);
        }
        let diff = format!("{BASE_DIFF}{extra}");
        let context = repo.run_json("context", &["--diff", &diff]);
        let lines = |bucket: &str| -> Vec<u64> {
            let mut lines: Vec<u64> = context["changes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|change| change["path"] == "src/ui.rs")
                .flat_map(|change| change[bucket].as_array().into_iter().flatten())
                .filter(|caller| caller["path"] == "src/caller.rs")
                .map(|caller| caller["line"].as_u64().unwrap())
                .collect();
            lines.sort_unstable();
            lines.dedup();
            lines
        };
        let line = vec![line_of(CALLER, "task.run(1)")];
        let (normal, low) = if blocking {
            (line, Vec::new())
        } else {
            (Vec::new(), line)
        };
        assert_eq!(lines("impacted_callers"), normal, "{label}: {context}");
        assert_eq!(lines("low_confidence_callers"), low, "{label}: {context}");
    }
}

/// 変更したファイルを文字列リテラルのパスで書いた、変更していないソース (マクロやビルドスクリプトが
/// そのパスで読みうる。`include!` で取り込んだ `.inc` の中も) があれば、関数を指しえない位置の参照も
/// impacted_callers に残す。参照ファイルを書いたソースがあれば (マクロが読んで書き換えうる)、その
/// ファイルの参照も残す。テストの関数も変えた差分では、クレートの根の `#[macro_use]` の付いた
/// `extern crate` (`#[test]` を差し替えうる) も同じ。対照: パスをコメントにだけ書いたソース、テストの
/// 関数を変えない差分、`#[macro_use]` の無いクレートでは low_confidence_callers に回す。
#[test]
fn sources_reading_changed_files_keep_references_blocking() {
    const UI: &str = "pub fn run(x: u32) -> u32 {\n    x\n}\n\npub struct Task;\n\nimpl Task {\n    pub fn run(&self, x: u32) -> u32 {\n        x\n    }\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn check() {\n        let _ = 1;\n    }\n}\n";
    const CALLER: &str = "pub fn invoke(task: &crate::ui::Task) -> u32 {\n    task.run(1)\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n}\n";
    const MAIN: &str = "mod caller;\nmod reader;\nmod ui;\n\nfn main() {\n    ui::run(1);\n}\n";
    const COMMENT: &str = "// 画面の処理は src/ui.rs にある。\n";
    const READER: &str = "local_macros::methods_from!(\"src/ui.rs\");\n";
    const LOADER: &str = "rewriter::from_source!(\"src/caller.rs\");\n";
    const INCLUDER: &str = "include!(\"methods.inc\");\n";
    // (場合, reader.rs, `#[macro_use]` を付けるか, テストの関数も変えるか, 下げないか)
    for (label, reader, macro_use, test_changed, blocking) in [
        ("パスをコメントにだけ書く", COMMENT, false, false, false),
        ("パスを文字列リテラルで書く", READER, false, false, true),
        ("参照ファイルのパスを書く", LOADER, false, false, true),
        ("取り込んだ .inc がパスを書く", INCLUDER, false, false, true),
        ("テストの関数も変える", COMMENT, false, true, false),
        (
            "macro_use の付いた extern crate",
            COMMENT,
            true,
            false,
            false,
        ),
        (
            "macro_use の付いた extern crate とテストの関数",
            COMMENT,
            true,
            true,
            true,
        ),
    ] {
        let repo = TestRepo::new();
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        repo.create_dir_all("src");
        let main = if macro_use {
            format!("#[macro_use]\nextern crate local_macros;\n\n{MAIN}")
        } else {
            MAIN.to_owned()
        };
        repo.write("src/main.rs", &main);
        repo.write("src/ui.rs", UI);
        repo.write("src/caller.rs", CALLER);
        repo.write("src/reader.rs", reader);
        repo.write(
            "src/methods.inc",
            "pub fn size() -> usize {\n    include_bytes!(\"ui.rs\").len()\n}\n",
        );
        repo.init_git();
        repo.commit_all("initial");
        let mut ui = UI.replacen(
            "pub fn run(x: u32) -> u32 {\n",
            "pub fn run(x: u32, verbose: bool) -> u32 {\n    let _ = verbose;\n",
            1,
        );
        if test_changed {
            ui = ui.replace("let _ = 1;", "let _ = 2;");
        }
        repo.write("src/ui.rs", &ui);
        repo.write(
            "src/main.rs",
            main.replace("ui::run(1);", "ui::run(1, true);"),
        );
        let context = repo.run_json("context", &["--git"]);
        let lines = |bucket: &str| -> Vec<u64> {
            let mut lines: Vec<u64> = context["changes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|change| change["path"] == "src/ui.rs")
                .flat_map(|change| change[bucket].as_array().into_iter().flatten())
                .filter(|caller| caller["path"] == "src/caller.rs")
                .map(|caller| caller["line"].as_u64().unwrap())
                .collect();
            lines.sort_unstable();
            lines.dedup();
            lines
        };
        let line = vec![line_of(CALLER, "task.run(1)")];
        let (normal, low) = if blocking {
            (line, Vec::new())
        } else {
            (Vec::new(), line)
        };
        assert_eq!(lines("impacted_callers"), normal, "{label}: {context}");
        assert_eq!(lines("low_confidence_callers"), low, "{label}: {context}");
    }
}

/// `--staged` では、参照ファイルが index と同じときだけ位置で下げる (参照の位置を差分と同じ版で確かめる)。
/// index の参照ファイルが変更した関数を直接呼び、作業ツリーにだけメソッドの呼び出しへ書き換えた
/// 未 stage の変更があれば、作業ツリーのメソッドの位置は下げる根拠にならない。
#[test]
fn staged_references_must_match_the_index() {
    const UI: &str = "pub fn run(x: u32) -> u32 {\n    x\n}\n\npub struct Task;\n\nimpl Task {\n    pub fn run(&self, x: u32) -> u32 {\n        x\n    }\n}\n";
    const CALLER: &str = "pub fn invoke(task: &crate::ui::Task) -> u32 {\n    task.run(1)\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n}\n";
    const INDEXED: &str = "pub fn invoke(task: &crate::ui::Task) -> u32 {\n    let _ = task;\n    crate::ui::run(1)\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n}\n";
    const MAIN: &str = "mod caller;\nmod ui;\n\nfn main() {\n    ui::run(1);\n}\n";
    for (label, committed, blocking) in [
        ("作業ツリーと index が同じ", CALLER, false),
        ("作業ツリーだけを書き換えた", INDEXED, true),
    ] {
        let repo = TestRepo::new();
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        repo.create_dir_all("src");
        repo.write("src/main.rs", MAIN);
        repo.write("src/ui.rs", UI);
        repo.write("src/caller.rs", committed);
        repo.init_git();
        repo.commit_all("initial");
        repo.write(
            "src/ui.rs",
            UI.replacen(
                "pub fn run(x: u32) -> u32 {\n",
                "pub fn run(x: u32, verbose: bool) -> u32 {\n    let _ = verbose;\n",
                1,
            ),
        );
        repo.write(
            "src/main.rs",
            MAIN.replace("ui::run(1);", "ui::run(1, true);"),
        );
        repo.git(["add", "src/ui.rs", "src/main.rs"]);
        repo.write("src/caller.rs", CALLER);
        let context = repo.run_json("context", &["--git", "--staged"]);
        let lines = |bucket: &str| -> Vec<u64> {
            let mut lines: Vec<u64> = context["changes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|change| change["path"] == "src/ui.rs")
                .flat_map(|change| change[bucket].as_array().into_iter().flatten())
                .filter(|caller| caller["path"] == "src/caller.rs")
                .map(|caller| caller["line"].as_u64().unwrap())
                .collect();
            lines.sort_unstable();
            lines.dedup();
            lines
        };
        let line = vec![line_of(CALLER, "task.run(1)")];
        let (normal, low) = if blocking {
            (line, Vec::new())
        } else {
            (Vec::new(), line)
        };
        assert_eq!(lines("impacted_callers"), normal, "{label}: {context}");
        assert_eq!(lines("low_confidence_callers"), low, "{label}: {context}");
    }
}

/// 未 stage の読み手が index と食い違う場合、両コマンドが index の内容で判定することを確かめる。
#[test]
fn staged_reader_uses_index_even_when_ignored() {
    let caller = "pub fn invoke(task: &crate::ui::Task) {\n    task.run();\n}\n#[cfg(test)]\nmod tests { use super::*; }\n";
    let ui = "pub fn run(x: u8) -> u8 { x }\npub struct Task;\nimpl Task { pub fn run(&self) -> usize { crate::reader::WIDTH } }\n";
    let reader = "pub const WIDTH: usize = include_bytes!(\"ui.rs\").len();\n";
    let alias_reader = "pub const WIDTH: usize = include_bytes!(\"alias.data\").len();\n";
    let plain = "pub const WIDTH: usize = 0;\n";
    for (indexed, worktree, link, blocking) in [
        (reader, plain, false, true),
        (plain, reader, false, false),
        (alias_reader, plain, false, false),
        (alias_reader, plain, true, true),
    ] {
        let repo = TestRepo::new();
        repo.create_dir_all("src");
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        );
        repo.write("src/lib.rs", "mod ui;\nmod caller;\nmod reader;\n");
        repo.write("src/caller.rs", caller);
        repo.write("src/ui.rs", ui);
        repo.write("src/reader.rs", indexed);
        repo.write("src/alias.data", "ui.rs");
        repo.write(".ignore", "src/reader.rs\n");
        repo.init_git();
        repo.stage_all();
        if link {
            // OS の symlink 作成権限に依存せず、同じ blob の index 上の種別だけを変える。
            let output = std::process::Command::new("git")
                .args(["rev-parse", ":src/alias.data"])
                .current_dir(repo.root())
                .output()
                .unwrap();
            assert!(output.status.success());
            let oid = String::from_utf8(output.stdout).unwrap();
            repo.git([
                "update-index",
                "--cacheinfo",
                "120000",
                oid.trim(),
                "src/alias.data",
            ]);
        }
        repo.git(["commit", "-qm", "initial"]);
        repo.write("src/ui.rs", ui.replace("x: u8", "x: u8, _: bool"));
        repo.git(["add", "src/ui.rs"]);
        repo.write("src/reader.rs", worktree);
        for command in ["context", "review"] {
            let result = repo.run_json(command, &["--git", "--staged"]);
            let context = if command == "review" {
                &result["impact"]
            } else {
                &result
            };
            let change = context["changes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|change| change["path"] == "src/ui.rs")
                .unwrap();
            let contains = |bucket: &str| {
                change[bucket].as_array().into_iter().flatten().any(|site| {
                    site["path"] == "src/caller.rs"
                        && site["line"] == line_of(caller, "task.run();")
                })
            };
            assert_eq!(
                contains("impacted_callers"),
                blocking,
                "{command}: {change}"
            );
            assert_eq!(
                contains("low_confidence_callers"),
                !blocking,
                "{command}: {change}"
            );
        }
    }
}

#[test]
fn documentation_edits_preserve_independent_dot_calls() {
    let repo = TestRepo::new();
    repo.write(
        "Cargo.toml",
        "[package]\nname = 'demo'\nversion = '0.1.0'\nedition = '2024'\n",
    );
    repo.create_dir_all("src");
    repo.write(
        "src/main.rs",
        "mod ui; mod actions;\nfn main() { ui::run(1); }\n",
    );
    repo.write("src/ui.rs", "pub fn run(_: u8) {}\n");
    repo.write("src/actions.rs", "enum Action { Open }\nimpl Action { fn run(self) -> u32 { 7 } }\npub fn direct() -> u32 { Action::Open.run() }\n#[cfg(test)] mod tests { use super::*; }\n");
    repo.write("README.md", "One argument.\n");
    repo.init_git();
    repo.commit_all("initial");
    repo.write(
        "src/main.rs",
        "mod ui; mod actions;\nfn main() { ui::run(1, 0); }\n",
    );
    repo.write("src/ui.rs", "pub fn run(_: u8, _: u32) {}\n");
    for edit in [false, true] {
        if edit {
            repo.write("README.md", "Two arguments.\n");
        }
        let result = repo.run_json("context", &["--git"]);
        let change = result["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["path"] == "src/ui.rs")
            .unwrap();
        for bucket in ["impacted_callers", "low_confidence_callers"] {
            assert!(
                !change[bucket]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|c| c["path"] == "src/actions.rs"),
                "{edit}: {change}"
            );
        }
    }
}

#[test]
fn unverified_borrowed_and_owned_enum_methods_stay_blocking() {
    const ACTIONS: &str = r#"use crate::extension::Ops as _;
enum Action { Open }
impl Action { fn run(self) -> u32 { 4 } }
mod registration { crate::attach!(super::Action); }
pub fn visit() {
    let ref entry = Action::Open;
    let _ = entry.run();
    let _ = Action::Open.run();
}
#[cfg(test)]
mod checks { use super::*; }
"#;
    let extension = r#"pub trait Ops { fn run(self) -> impl Copy; }
#[macro_export] macro_rules! attach {
    ($owner:ty) => { impl $crate::extension::Ops for &$owner {
        fn run(self) -> impl Copy { $crate::ui::run(1) }
    } };
}
"#;
    let repo = TestRepo::new();
    repo.create_dir_all("app/src");
    repo.write(
        "app/Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n",
    );
    repo.write(
        "app/src/main.rs",
        "mod ui; mod extension; mod actions; fn main() { actions::visit() }\n",
    );
    repo.write("app/src/actions.rs", ACTIONS);
    repo.write("app/src/extension.rs", extension);
    repo.write("app/src/ui.rs", UI);
    repo.init_git();
    repo.commit_all("initial");
    repo.write(
        "app/src/ui.rs",
        UI.replace("pub fn run(x: u32) -> u32", "pub fn run(x: u32) -> u64")
            .replace("Cleanup(x).run()", "Cleanup(x).run() as u64"),
    );
    for command in ["context", "review"] {
        let result = repo.run_json(command, &["--git"]);
        let context = if command == "review" {
            &result["impact"]
        } else {
            &result
        };
        let blocking = caller_lines(context, "impacted_callers", "app/src/actions.rs");
        let low = caller_lines(context, "low_confidence_callers", "app/src/actions.rs");
        let lines = lines_of(
            ACTIONS,
            &["let _ = entry.run();", "let _ = Action::Open.run();"],
        );
        assert_eq!(blocking, lines, "{command}: {context}");
        assert!(low.is_empty(), "{command}: {context}");
    }
}

#[test]
fn unverified_factory_receivers_keep_methods_blocking() {
    const SOURCE: &str = r#"use worker::Worker;
#[derive(Clone)] pub struct Factory;
impl Factory {
    fn make(&self) -> Worker { Worker }
    pub async fn visit(&self) {
        let first = self.make();
        first.run().await;
        let other = self.clone();
        let second = other.make();
        second.run().await;
    }
}
#[cfg(test)]
mod checks { use super::*; }
"#;
    // 手元のクレートのメソッドが選ばれると、関数の戻り値の変更が await の結果に現れる。
    let alternate = "use crate::factory::Factory; pub struct Alternate; impl Factory { pub fn clone(&self) -> Alternate { Alternate } } impl Alternate { pub fn make(&self) -> Alternate { Alternate } pub async fn run(&self) -> impl Copy { crate::ui::run() } }";
    let extension = "trait Ops { async fn run(self) -> impl Copy; } impl Ops for Worker { async fn run(self) -> impl Copy { crate::other::value() } }";
    for (other, extra) in [
        ("", ""),
        (alternate, ""),
        (
            "pub fn value() -> impl Copy { crate::ui::run() }",
            extension,
        ),
    ] {
        let repo = TestRepo::new();
        repo.write(
            "Cargo.toml",
            "[workspace]\nmembers=['app','worker']\nresolver='2'\n",
        );
        repo.create_dir_all("app/src");
        repo.create_dir_all("worker/src");
        repo.write("app/Cargo.toml", "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nworker={path='../worker'}\n");
        repo.write(
            "worker/Cargo.toml",
            "[package]\nname='worker'\nversion='0.1.0'\nedition='2024'\n",
        );
        repo.write(
            "worker/src/lib.rs",
            "pub struct Worker; impl Worker { pub async fn run(&self) -> u8 { 0 } }\n",
        );
        repo.write(
            "app/src/main.rs",
            "mod factory; mod ui; mod other; fn main() { let _ = ui::run(); }\n",
        );
        repo.write("app/src/other.rs", other);
        let source = format!("{SOURCE}{extra}\n");
        repo.write("app/src/factory.rs", &source);
        repo.write(
            "app/src/ui.rs",
            "pub struct Seed; impl Seed { fn run(&self) -> u8 { 0 } }\npub fn run() -> u8 { 1 }\n",
        );
        repo.init_git();
        repo.commit_all("initial");
        repo.write(
            "app/src/ui.rs",
            "pub struct Seed; impl Seed { fn run(&self) -> u8 { 0 } }\npub fn run() -> u64 { 1 }\n",
        );
        let result = repo.run_json("context", &["--git"]);
        let blocking = caller_lines(&result, "impacted_callers", "app/src/factory.rs");
        let low = caller_lines(&result, "low_confidence_callers", "app/src/factory.rs");
        for needle in ["first.run().await;", "second.run().await;"] {
            let line = line_of(&source, needle);
            assert!(!low.contains(&line), "{needle}: {result}");
            assert!(blocking.contains(&line), "{needle}: {result}");
        }
    }
}

#[test]
fn shared_receiver_proof_does_not_apply_to_a_mutable_reference() {
    const CALLER: &str = r#"use crate::other::Ops as _;
pub fn fixed(shared: &crate::ui::Task) {
    let _ = shared.run();
}
pub fn mutable(writable: &mut crate::ui::Task) {
    let _ = writable.run();
}
#[cfg(test)]
mod checks { use super::*; }
"#;
    for (implementation, label, fixed) in [
        ("", "let _ = shared.run();", true),
        (
            "impl Ops for &mut crate::ui::Task { fn run(self) -> impl Copy { crate::ui::run() } }",
            "let _ = writable.run();",
            false,
        ),
    ] {
        let repo = TestRepo::new();
        repo.create_dir_all("app/src");
        repo.write(
            "app/Cargo.toml",
            "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n",
        );
        repo.write(
            "app/src/main.rs",
            "mod ui; mod caller; mod other; fn main() {}\n",
        );
        let caller = if fixed {
            repo.write("app/src/other.rs", "");
            CALLER.replace("use crate::other::Ops as _;", "")
        } else {
            repo.write(
                "app/src/other.rs",
                format!("pub trait Ops {{ fn run(self) -> impl Copy; }} {implementation}\n"),
            );
            CALLER.to_owned()
        };
        repo.write("app/src/caller.rs", &caller);
        let ui = "pub struct Task; impl Task { pub fn run(&self) -> u8 { 0 } }\npub fn run() -> u8 { 1 }\n";
        repo.write("app/src/ui.rs", ui);
        repo.init_git();
        repo.commit_all("initial");
        repo.write("app/src/ui.rs", ui.replace("run() -> u8", "run() -> u64"));
        let result = repo.run_json("context", &["--git"]);
        let blocking = caller_lines(&result, "impacted_callers", "app/src/caller.rs");
        let low = caller_lines(&result, "low_confidence_callers", "app/src/caller.rs");
        let row = line_of(CALLER, label);
        assert_eq!(low.contains(&row), fixed, "{label}: {result}");
        assert_ne!(blocking.contains(&row), fixed, "{label}: {result}");
    }
}

#[test]
fn literal_assertion_changes_preserve_method_and_free_function_callers() {
    const MAIN: &str = "mod ui;\nmod view;\nmod real;\nfn main() { ui::run(1); }\n";
    const VIEW: &str = "pub fn invoke(task: &crate::ui::Task) {\n    task.run();\n}\n#[cfg(test)]\nmod tests { use super::*; }\n";
    const REAL: &str = "pub fn actual() {\n    assert_eq!(crate::ui::run(1), 1);\n}\n";
    let old = "pub fn run(x: u32) -> u32 {\n    assert_eq!(1, 1);\n    x\n}\npub struct Task;\nimpl Task { pub fn run(&self) -> u32 { 7 } }\n";
    let repo = TestRepo::new();
    repo.create_dir_all("app/src");
    repo.write(
        "app/Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n",
    );
    repo.write("app/src/ui.rs", old);
    repo.write("app/src/main.rs", MAIN);
    repo.write("app/src/view.rs", VIEW);
    repo.write("app/src/real.rs", REAL);
    repo.init_git();
    repo.commit_all("initial");
    let new = old
        .replace("x: u32)", "x: u32, _enabled: bool)")
        .replace("(1, 1)", "(2, 2)");
    repo.write(
        "app/src/main.rs",
        MAIN.replace("ui::run(1)", "ui::run(1, true)"),
    );
    repo.write("app/src/ui.rs", &new);
    repo.stage_all();
    let actual = line_of(REAL, "assert_eq!(crate::ui::run(1), 1);");
    let method = line_of(VIEW, "task.run();");
    for args in [&["--git"][..], &["--git", "--staged"]] {
        let result = repo.run_json("context", args);
        assert!(caller_lines(&result, "impacted_callers", "app/src/view.rs").is_empty());
        assert_eq!(
            caller_lines(&result, "low_confidence_callers", "app/src/view.rs"),
            vec![method]
        );
        assert_eq!(
            caller_lines(&result, "impacted_callers", "app/src/real.rs"),
            vec![actual]
        );
    }
    for prefix in [
        "use std::assert_ne as assert_eq;\n",
        "macro_rules! assert_eq { ($a:expr, $b:expr) => {{}}; }\n",
    ] {
        repo.write("app/src/ui.rs", format!("{prefix}{new}"));
        let live = repo.run_json("context", &["--git"]);
        assert_eq!(
            caller_lines(&live, "impacted_callers", "app/src/view.rs"),
            vec![method]
        );
        let staged = repo.run_json("context", &["--git", "--staged"]);
        assert_eq!(
            caller_lines(&staged, "low_confidence_callers", "app/src/view.rs"),
            vec![method]
        );
    }
}
