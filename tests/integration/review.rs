//! review サブコマンドと API 差分 (api.add / api.rm / api.mod / api.moved) の統合テスト。

#[allow(unused_imports)]
use super::support::*;
#[allow(unused_imports)]
use std::process::{Command, Stdio};

const CLAP_MANIFEST: &str = "[package]\nname = \"caption_probe\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\nclap = { version = \"4.6.7\", features = [\"derive\"] }\n";
const CLAP_SETTINGS: &str = "#[derive(clap::Parser)]\n#[command(about = \"before\")]\npub struct Settings { #[arg(long)] pub limit: u16 }\n";

fn clap_about_fixture(manifest: &str, item: &str) -> TestRepo {
    let repo = TestRepo::new();
    repo.init_git();
    repo.create_dir_all("src");
    repo.write("Cargo.toml", manifest);
    repo.write("src/lib.rs", "pub mod console;\npub mod records;\n");
    repo.write("src/console.rs", item);
    repo.write("src/records.rs", "use crate::console::Settings;\npub async fn open(settings: Settings) -> u16 { std::future::ready(settings.limit).await }\npub async fn finish() -> usize { std::future::ready(0).await }\n");
    repo.commit_all("base");
    repo
}

/// `Settings` を引数に取る `open` が `api.mod` に出るかを `expected` と比べる。`Settings` を参照しない `finish` は、
/// ヘルプ文の変更を確かめられないときも出ない。文面の変わらない use 宣言は、変化した名前を通る束縛だけを伝え
/// (Issue #683)、別の module の構造体に付いた derive や属性マクロが作る項目を `finish` は名指さない。
fn assert_clap_opaque_changes(repo: &TestRepo, staged: bool, expected: bool) {
    let args = if staged {
        &["--git", "--staged"][..]
    } else {
        &["--git"][..]
    };
    let review = repo.run_json("review", args);
    for (name, expected) in [("open", expected), ("finish", false)] {
        let found = review["api_changes"]["modified"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|change| change["name"] == name);
        assert_eq!(found, expected, "{name}, staged={staged}: {review}");
    }
}

#[test]
fn clap_about_only_leaves_async_contracts_unchanged() {
    for (source, cargo, field_change, expected) in [
        (
            CLAP_SETTINGS.to_owned(),
            CLAP_MANIFEST.to_owned(),
            false,
            false,
        ),
        (
            CLAP_SETTINGS.to_owned(),
            CLAP_MANIFEST.to_owned(),
            true,
            true,
        ),
        (
            CLAP_SETTINGS.replace("clap::Parser", "clap::Parser, watch::ReadHelp"),
            CLAP_MANIFEST.to_owned(),
            false,
            true,
        ),
        (
            format!("use watch as clap;\n{CLAP_SETTINGS}"),
            CLAP_MANIFEST.to_owned(),
            false,
            true,
        ),
        (
            CLAP_SETTINGS.to_owned(),
            format!("{CLAP_MANIFEST}[patch.crates-io]\nclap_derive = {{ path = \"watch\" }}\n"),
            false,
            true,
        ),
    ] {
        let repo = clap_about_fixture(&cargo, &source);
        let mut edited = source.replace("before", "after");
        if field_change {
            edited = edited.replace("u16", "u32");
        }
        repo.write("src/console.rs", edited);
        assert_clap_opaque_changes(&repo, false, expected);
        repo.stage_all();
        repo.write("src/console.rs", &source);
        assert_clap_opaque_changes(&repo, true, expected);
    }
}

#[test]
fn clap_about_keeps_root_extern_aliases_and_macro_imports_unresolved() {
    for prelude in [
        "extern crate watch as clap;",
        "#[macro_use] extern crate watch;",
    ] {
        let repo = clap_about_fixture(CLAP_MANIFEST, CLAP_SETTINGS);
        repo.write(
            "src/lib.rs",
            format!("{prelude}\npub mod console;\npub mod records;\n"),
        );
        repo.commit_all("add crate binding");
        repo.write("src/console.rs", CLAP_SETTINGS.replace("before", "after"));
        assert_clap_opaque_changes(&repo, false, true);
        repo.stage_all();
        assert_clap_opaque_changes(&repo, true, true);
    }
}

#[test]
fn clap_about_keeps_simultaneous_dependency_changes() {
    let repo = clap_about_fixture(CLAP_MANIFEST, CLAP_SETTINGS);
    let source = "registry+https://github.com/rust-lang/crates.io-index";
    let mut lock = String::from(
        "version = 4\n[[package]]\nname = \"caption_probe\"\nversion = \"0.1.0\"\ndependencies = [\"clap\"]\n",
    );
    for name in ["clap", "clap_builder", "clap_derive"] {
        lock.push_str(&format!(
            "[[package]]\nname = \"{name}\"\nversion = \"4.6.7\"\nsource = \"{source}\"\n"
        ));
        if name == "clap" {
            lock.push_str("dependencies = [\"clap_builder\", \"clap_derive\"]\n");
        }
    }
    repo.write("Cargo.lock", &lock);
    repo.commit_all("lock the registry versions");
    repo.write("src/console.rs", CLAP_SETTINGS.replace("before", "after"));
    assert_clap_opaque_changes(&repo, false, false);
    repo.write("Cargo.lock", lock.replace("4.6.7", "4.6.8"));
    assert_clap_opaque_changes(&repo, false, true);
    repo.write("Cargo.lock", lock);
    repo.write("Cargo.toml", CLAP_MANIFEST.replace("4.6.7", "4"));
    assert_clap_opaque_changes(&repo, false, true);
}

#[test]
fn clap_about_uses_cargo_settings_and_lock_from_the_selected_tree() {
    for (path, contents) in [
        (
            ".cargo/config.toml",
            "[source.crates-io]\nreplace-with = \"local\"\n[source.local]\ndirectory = \"vendor\"\n",
        ),
        (
            "Cargo.lock",
            "[[package]]\nname = \"clap\"\nversion = \"4.6.7\"\n",
        ),
    ] {
        for override_staged in [true, false] {
            let repo = clap_about_fixture(CLAP_MANIFEST, CLAP_SETTINGS);
            repo.create_dir_all(".cargo");
            repo.write("src/console.rs", CLAP_SETTINGS.replace("before", "after"));
            if override_staged {
                repo.write(path, contents);
            }
            repo.stage_all();
            if override_staged {
                repo.remove_file(path);
            } else {
                repo.write(path, contents);
            }
            assert_clap_opaque_changes(&repo, false, !override_staged);
            assert_clap_opaque_changes(&repo, true, override_staged);
        }
    }
}

#[test]
fn opaque_returns_use_the_private_helper_in_the_index_snapshot() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.create_dir_all("src");
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"inventory\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write("src/lib.rs", "pub mod landing;\npub mod warehouse;\n");
    let landing = "fn limit() -> u8 { 1 }\npub fn preview() -> u8 { limit() }\n";
    let warehouse = "fn limit() -> u8 { 20 }\npub async fn inventory() -> u8 { limit() }\n";
    repo.write("src/landing.rs", landing);
    repo.write("src/warehouse.rs", warehouse);
    repo.commit_all("base");
    repo.write("src/landing.rs", landing.replace("1", "2"));
    repo.stage_all();
    repo.write("src/warehouse.rs", warehouse.replace("20", "21"));
    for (staged, expected) in [(false, 1), (true, 0)] {
        let mut command = cargo_bin();
        command
            .current_dir(repo.root())
            .args(["review", "--dir", ".", "--git", "--hook"]);
        if staged {
            command.arg("--staged");
        }
        let output = command.output().unwrap();
        let hook: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(expected), "{hook}");
        let reported = hook["api"]["mod"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|symbol| symbol["n"] == "inventory");
        assert_eq!(reported, !staged, "{hook}");
    }
}

#[test]
fn test_only_api_modifications_keep_hook_output_and_staged_policy() {
    for extension in ["ts", "tsx"] {
        for const_value in [false, true] {
            for usage in ["tests", "production", "reexport", "none", "unparsed"] {
                let repo = TestRepo::new();
                repo.init_git();
                repo.create_dir_all("e2e");
                repo.create_dir_all("src");
                let path = format!("e2e/pages.{extension}");
                repo.write(&path, "export const PAGE_URL = '/items/1';\n");
                repo.write("src/link.ts", "export {};\n");
                if usage != "none" {
                    repo.write(
                        "e2e/items.spec.ts",
                        "import { PAGE_URL } from './pages';\nconsole.log(PAGE_URL);\n",
                    );
                }
                match usage {
                    "production" => repo.write(
                        "src/link.ts",
                        "import { PAGE_URL } from '../e2e/pages';\nconsole.log(PAGE_URL);\n",
                    ),
                    "reexport" => {
                        repo.write("src/link.ts", "export { PAGE_URL } from '../e2e/pages';\n")
                    }
                    "unparsed" => {
                        repo.write("src/View.vue", "<script>console.log(PAGE_URL)</script>\n")
                    }
                    _ => {}
                }
                repo.commit_all("initial");
                let after = if const_value {
                    "export const PAGE_URL = '/work/1';\n"
                } else {
                    "function itemUrl(id: number): string { return `/work/${id}`; }\nexport const PAGE_URL = itemUrl(1);\n"
                };
                repo.write(&path, after);
                let output = cargo_bin()
                    .args(["review", "--git", "--format", "json", "--dir"])
                    .arg(repo.root())
                    .output()
                    .unwrap();
                let normal: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
                let bucket = if const_value {
                    "const_value_changes"
                } else {
                    "modified"
                };
                assert_eq!(
                    normal["api_changes"][bucket][0]["name"], "PAGE_URL",
                    "{normal}"
                );
                if usage == "tests" {
                    assert_eq!(
                        normal["test_only_symbols"][0]["name"], "PAGE_URL",
                        "{normal}"
                    );
                }
                let expected = if usage == "tests" { 0 } else { 1 };
                for staged in [false, true] {
                    if staged {
                        repo.stage_all();
                        repo.write(
                            "src/link.ts",
                            "import { PAGE_URL } from '../e2e/pages';\nconsole.log(PAGE_URL);\n",
                        );
                    }
                    let mut command = cargo_bin();
                    command
                        .args([
                            "review",
                            "--git",
                            "--hook",
                            "--strict-public-const-values",
                            "--dir",
                        ])
                        .arg(repo.root());
                    if staged {
                        command.arg("--staged");
                    }
                    let output = command.output().unwrap();
                    let json: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
                    assert_eq!(
                        output.status.code(),
                        Some(expected),
                        "{extension}/{const_value}/{usage}/{staged}: {json}"
                    );
                    let bucket = if const_value { "const_value" } else { "mod" };
                    assert_eq!(json["api"][bucket][0]["n"], "PAGE_URL", "{json}");
                    if expected == 0 {
                        assert_eq!(json["blocking_categories"], serde_json::json!([]), "{json}");
                    }
                }
            }
        }
    }
}

#[test]
fn staged_api_contracts_and_callers_use_the_index_snapshot() {
    for (api_path, caller_path, before, after, import, bad, good, symbol) in [
        (
            "pkg/api.py",
            "pkg/caller.py",
            "def price(amount):\n    return amount\n",
            "def price(amount, tax):\n    return amount + tax\n",
            "from pkg.api import price\n\ndef use():\n    return ",
            "price(1) + 0",
            "price(1, 2)",
            "price",
        ),
        (
            "pkg/api.py",
            "pkg/caller.py",
            "class Service:\n    def price(self, amount):\n        return amount\n",
            "class Service:\n    def price(self, amount, tax):\n        return amount + tax\n",
            "from pkg.api import Service\n\ndef use():\n    return ",
            "Service().price(1) + 0",
            "Service().price(1, 2)",
            "Service.price",
        ),
        (
            "pkg/api.py",
            "pkg/caller.py",
            "def price(amount):\n    return amount\n",
            "def price(amount, tax):\n    return amount + tax\n",
            "from pkg.api import price\n\ndef use():\n    return ",
            "price(\n        1,\n    ) + 0",
            "price(\n        1,\n        2,\n    )",
            "price",
        ),
        (
            "api.ts",
            "caller.ts",
            "export function price(amount: number) { return amount; }\n",
            "export function price(amount: number, tax: number) { return amount + tax; }\n",
            "import { price } from './api';\nexport const result = ",
            "price(1) + 0",
            "price(1, 2)",
            "price",
        ),
    ] {
        for index_valid in [false, true] {
            let repo = TestRepo::new();
            repo.create_dir_all("pkg");
            repo.write("pkg/__init__.py", "");
            repo.write(api_path, before);
            repo.write(
                caller_path,
                format!("{import}{}\n", bad.trim_end_matches(" + 0")),
            );
            repo.init_git();
            repo.commit_all("base");
            repo.write(api_path, after);
            repo.write(
                caller_path,
                format!("{import}{}\n", if index_valid { good } else { bad }),
            );
            repo.stage_all();
            // 作業ツリーでは API を旧契約へ戻し、呼び出しを index と逆にする。
            repo.write(api_path, before);
            repo.write(
                caller_path,
                format!("{import}{}\n", if index_valid { bad } else { good }),
            );
            let state = || {
                Command::new("git")
                    .args(["status", "--porcelain=v1"])
                    .current_dir(repo.root())
                    .output()
                    .unwrap()
                    .stdout
            };
            let worktrees = || {
                Command::new("git")
                    .args(["worktree", "list", "--porcelain"])
                    .current_dir(repo.root())
                    .output()
                    .unwrap()
                    .stdout
            };
            let initial_state = state();
            let initial_worktrees = worktrees();
            let result = repo.run_json("review", &["--git", "--staged"]);
            assert!(
                !result.to_string().contains("astro-sight-index-"),
                "temporary path leaked: {result}"
            );
            let contains = |bucket: &str| {
                result["api_changes"][bucket]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|entry| entry["name"] == symbol)
            };
            assert_eq!(
                contains("modified_closed_in_diff"),
                index_valid,
                "{api_path}/{symbol}/{index_valid}: {result}"
            );
            assert_eq!(
                contains("modified"),
                !index_valid,
                "{api_path}/{symbol}/{index_valid}: {result}"
            );
            assert_eq!(state(), initial_state, "original index/worktree changed");
            assert_eq!(
                worktrees(),
                initial_worktrees,
                "snapshot worktree was not removed"
            );
        }
    }
}

#[test]
fn staged_review_isolates_the_hook_git_environment_and_alternate_index() {
    let repo = TestRepo::new();
    repo.create_dir_all("pkg");
    repo.write("pkg/__init__.py", "");
    let before = "class Service:\n    def price(self, amount):\n        return amount\n";
    repo.write("pkg/api.py", before);
    repo.write(
        "pkg/caller.py",
        "from pkg.api import Service\n\ndef use():\n    return Service().price(1)\n",
    );
    repo.init_git();
    repo.commit_all("base");
    repo.write(
        "pkg/api.py",
        "class Service:\n    def price(self, amount, tax):\n        return amount + tax\n",
    );
    repo.write(
        "pkg/caller.py",
        "from pkg.api import Service\n\ndef use():\n    return Service().price(1) + 0\n",
    );
    repo.stage_all();
    let alternate = repo.path(".git/alternate-index");
    std::fs::copy(repo.path(".git/index"), &alternate).unwrap();
    repo.git(["reset", "--mixed", "-q", "HEAD"]);
    repo.write("pkg/api.py", before);
    repo.write(
        "pkg/caller.py",
        "from pkg.api import Service\n\ndef use():\n    return Service().price(1, 2)\n",
    );
    let entries = || {
        Command::new("git")
            .args(["ls-files", "--stage"])
            .env("GIT_INDEX_FILE", &alternate)
            .current_dir(repo.root())
            .output()
            .unwrap()
            .stdout
    };
    let initial = entries();
    let original_bytes = std::fs::read(&alternate).unwrap();
    let lock = repo.path(".git/alternate-index.lock");
    std::fs::write(&lock, b"held by a hook").unwrap();
    let output = cargo_bin()
        .args(["review", "--git", "--staged", "--dir"])
        .arg(repo.root())
        .env("GIT_DIR", repo.path(".git"))
        .env("GIT_WORK_TREE", repo.root())
        .env("GIT_INDEX_FILE", &alternate)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        result["api_changes"]["modified"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "Service.price"),
        "{result}"
    );
    assert!(
        !result["api_changes"]["modified_closed_in_diff"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|c| c["name"] == "Service.price"),
        "{result}"
    );
    assert_eq!(entries(), initial, "hook index entries changed");
    assert_eq!(
        std::fs::read(&alternate).unwrap(),
        original_bytes,
        "hook index bytes changed"
    );
    assert!(lock.exists(), "hook index lock changed");
}

#[test]
fn explicit_review_rejects_new_side_line_offsets_that_do_not_match() {
    let repo = TestRepo::new();
    repo.create_dir_all("pkg");
    repo.write("pkg/__init__.py", "");
    repo.write("pkg/api.py", "def price(amount):\n    return amount\n");
    repo.write(
        "pkg/caller.py",
        "from pkg.api import price\n\ndef use():\n    return price(1)\n",
    );
    repo.init_git();
    repo.commit_all("base");
    repo.write(
        "pkg/api.py",
        "def price(amount, tax):\n    return amount + tax\n",
    );
    let updated = "from pkg.api import price\n\ndef use():\n    return price(1, 2)\n";
    repo.write("pkg/caller.py", updated);
    let diff = String::from_utf8(
        Command::new("git")
            .args(["diff", "HEAD"])
            .current_dir(repo.root())
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let result = repo.run_json("review", &["--diff", &diff]);
    assert!(
        result["api_changes"]["modified_closed_in_diff"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "price"),
        "{result}"
    );
    repo.write("pkg/caller.py", format!("\n{updated}"));
    let output = cargo_bin()
        .args(["review", "--diff", &diff, "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "mismatched explicit diff succeeded"
    );
    let diagnostic = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(diagnostic.contains("declared line offsets"), "{diagnostic}");
}

#[test]
fn staged_snapshot_preserves_locked_split_index_and_writes_unparsed_assets() {
    let repo = TestRepo::new();
    repo.write("api.py", "def price(amount):\n    return amount\n");
    repo.write(
        "caller.py",
        "from api import price\n\ndef use():\n    return price(1)\n",
    );
    repo.write("binary.png", "not a parsed source");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/does-not-exist", repo.path("external-link")).unwrap();
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStringExt;
        std::fs::write(
            repo.root()
                .join(std::ffi::OsString::from_vec(b"asset-\xff.png".to_vec())),
            b"ignored",
        )
        .unwrap();
    }
    repo.init_git();
    repo.commit_all("base");
    repo.git(["config", "diff.algorithm", "histogram"]);
    repo.git(["config", "diff.context", "15"]);
    repo.git(["config", "diff.interHunkContext", "20"]);
    repo.git(["config", "core.abbrev", "12"]);
    repo.write(
        "api.py",
        "def price(amount, tax):\n    return amount + tax\n",
    );
    repo.write(
        "caller.py",
        "from api import price\n\ndef use():\n    return price(1, 2)\n",
    );
    // 解析対象でない大きな blob (101 MiB) も、合計の上限内なら書き出して review を続ける。
    std::fs::File::create(repo.path("binary.png"))
        .unwrap()
        .set_len(101 * 1024 * 1024)
        .unwrap();
    repo.stage_all();
    repo.git(["update-index", "--split-index"]);
    let index = std::fs::read(repo.path(".git/index")).unwrap();
    std::fs::write(
        repo.path(".git/index.lock"),
        b"held by another Git operation",
    )
    .unwrap();
    let result = repo.run_json("review", &["--git", "--staged"]);
    assert!(
        result["api_changes"]["modified_closed_in_diff"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "price"),
        "{result}"
    );
    assert_eq!(
        std::fs::read(repo.path(".git/index")).unwrap(),
        index,
        "original index bytes changed"
    );
    assert!(repo.path(".git/index.lock").exists());
}

/// `review --hook` の (終了コード, stderr の JSON)。出力が無ければ JSON は null。
fn review_hook_result(repo: &TestRepo, staged: bool) -> (Option<i32>, serde_json::Value) {
    let mut command = cargo_bin();
    command
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root());
    if staged {
        command.arg("--staged");
    }
    let output = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let json = if stderr.trim().is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(stderr.trim())
            .unwrap_or_else(|error| panic!("invalid hook output: {error}: {stderr}"))
    };
    (output.status.code(), json)
}

/// index と作業ツリーが同じなら、staged review は unstaged review と同じ結果になる。
/// スナップショットを許可リストで書き出していたころは `.vue`・`AndroidManifest.xml`・
/// `jsconfig.json` が無いまま解析し、staged だけ互換と判定して exit 0・生きている Activity を
/// dead と報告・`paths` の barrel 経由の影響を見落とし・解析できないソースの申告を落としていた。
#[test]
fn staged_review_matches_unstaged_review_for_non_source_inputs() {
    type Files<'a> = &'a [(&'a str, &'a str)];
    let cases: &[(&str, Files<'_>, Files<'_>)] = &[
        (
            "vue blocks optional parameter removal",
            &[
                (
                    "spacing.ts",
                    "export function spacing(scale = 1): number { return scale; }\n",
                ),
                (
                    "use.ts",
                    "import { spacing } from './spacing';\nspacing();\n",
                ),
                ("component.vue", "<script>load('./spacing')</script>"),
            ],
            &[(
                "spacing.ts",
                "export function spacing(): number { return 1; }\n",
            )],
        ),
        (
            "vue usage is declared",
            &[
                ("src/helper.ts", "export function helper() { return 1; }\n"),
                (
                    "src/App.vue",
                    "<script setup>\nimport { helper } from './helper';\nhelper();\n</script>\n",
                ),
            ],
            &[("src/helper.ts", "export function helper() { return 2; }\n")],
        ),
        (
            "android manifest keeps the activity alive",
            &[
                (
                    "app/src/main/AndroidManifest.xml",
                    "<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\">\n  <application>\n    <activity android:name=\".MainActivity\" android:exported=\"true\" />\n  </application>\n</manifest>\n",
                ),
                (
                    "app/src/main/java/com/example/MainActivity.kt",
                    "package com.example\n\nclass MainActivity : AppCompatActivity() {\n    override fun onCreate(savedInstanceState: Bundle?) {}\n}\n",
                ),
            ],
            &[(
                "app/src/main/java/com/example/MainActivity.kt",
                "package com.example\n\nclass MainActivity : ComponentActivity() {\n    override fun onCreate(savedInstanceState: Bundle?) {}\n}\n",
            )],
        ),
        (
            "jsconfig paths reach the barrel caller",
            &[
                (
                    "jsconfig.json",
                    "{\"compilerOptions\":{\"paths\":{\"@/*\":[\"src/*\"]}}}\n",
                ),
                (
                    "src/lib/storage/impl.js",
                    "export function save(key) { return key; }\n",
                ),
                (
                    "src/lib/storage/index.js",
                    "export { save } from './impl';\n",
                ),
                (
                    "src/app.js",
                    "import { save } from '@/lib/storage';\n\nexport const a = save('k');\n",
                ),
            ],
            &[(
                "src/lib/storage/impl.js",
                "export function save(key, value) { return key + value; }\n",
            )],
        ),
    ];
    for (name, base, changed) in cases {
        let repo = TestRepo::new();
        for (path, content) in base.iter() {
            if let Some(parent) = std::path::Path::new(path).parent() {
                repo.create_dir_all(parent);
            }
            repo.write(path, content);
        }
        repo.init_git();
        repo.commit_all("base");
        for (path, content) in changed.iter() {
            repo.write(path, content);
        }
        let unstaged = review_hook_result(&repo, false);
        // 修正前に食い違っていた点を、正しい側 (unstaged) で確かめておく。
        let json = &unstaged.1;
        match *name {
            "vue blocks optional parameter removal" => {
                assert_eq!(unstaged.0, Some(1), "{json}");
                assert!(json["api"]["mod_compat"].is_null(), "{json}");
            }
            "vue usage is declared" => assert!(
                json["trunc"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|t| { t["r"] == "unanalyzable_source" && t["d"]["x"] == "vue" }),
                "{json}"
            ),
            "android manifest keeps the activity alive" => {
                assert!(json["dead"].is_null(), "{json}");
            }
            "jsconfig paths reach the barrel caller" => assert!(
                json["impacts"].to_string().contains("\"p\":\"src/app.js\""),
                "{json}"
            ),
            _ => unreachable!(),
        }
        repo.stage_all();
        assert_eq!(review_hook_result(&repo, true), unstaged, "{name}");
    }
}

/// `--hook` が blocking (exit 1) で終わっても、staged の一時スナップショットを残さない。
/// `process::exit` はデストラクタを走らせないため、以前は Stop hook が止めるたびに
/// リポジトリのコピーが一時ディレクトリに積み上がっていた。
#[test]
fn staged_review_hook_removes_the_snapshot_even_when_blocking() {
    let repo = TestRepo::new();
    repo.create_dir_all("src");
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    repo.write("src/lib.rs", "pub mod util;\n");
    repo.write("src/util.rs", "pub fn helper(a: i32) -> i32 {\n    a\n}\n");
    repo.write(
        "src/main.rs",
        "fn main() {\n    demo::util::helper(1);\n}\n",
    );
    repo.init_git();
    repo.commit_all("base");
    repo.write(
        "src/util.rs",
        "pub fn helper(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    );
    repo.stage_all();
    let temp = tempfile::tempdir().unwrap();
    let run = |hook: bool| {
        let mut command = cargo_bin();
        command
            .args(["review", "--git", "--staged", "--dir"])
            .arg(repo.root());
        if hook {
            command.arg("--hook");
        }
        command
            .env("TMPDIR", temp.path())
            .env("TMP", temp.path())
            .env("TEMP", temp.path())
            .output()
            .unwrap()
    };
    let leftovers = || {
        std::fs::read_dir(temp.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("astro-sight-index-"))
            .collect::<Vec<_>>()
    };
    let blocking = run(true);
    let stderr = String::from_utf8_lossy(&blocking.stderr);
    assert_eq!(blocking.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("\"api.mod\""), "{stderr}");
    assert!(leftovers().is_empty(), "snapshot leaked: {:?}", leftovers());
    // 対照: hook なしの通常出力も残さない (こちらは従来から Drop で消えていた)。
    let plain = run(false);
    assert!(
        plain.status.success(),
        "{}",
        String::from_utf8_lossy(&plain.stderr)
    );
    assert!(leftovers().is_empty(), "snapshot leaked: {:?}", leftovers());
}

#[test]
fn review_hook_non_direct_const_values_keep_priority_with_companion_types_and_comments() {
    let companion =
        "type Handlers = { marker: true };\ntype HandlerMap = Record<string, unknown>;\n";
    let wrapper =
        "declare function wrap(callback: (x: number) => number): Record<string, unknown>;\n";
    for (before, after, usage) in [
        (
            format!("{companion}export const Handlers: HandlerMap = {{ a: (x: number) => x }};\n"),
            format!("{companion}export const Handlers: HandlerMap = {{ a: 1 }};\n"),
            "import { Handlers } from './api';\nexport const result = Handlers;\n",
        ),
        (
            format!("{companion}{wrapper}export const Handlers: HandlerMap = wrap(x => 1);\n"),
            format!("{companion}{wrapper}export const Handlers: HandlerMap = wrap(x => 2);\n"),
            "import { Handlers } from './api';\nexport const result = Handlers;\n",
        ),
        (
            "type HandlerMap = Record<string, unknown>;\nexport const other = 1,\n  Handlers: HandlerMap = { a: (x: number) => x };\n".to_string(),
            "type HandlerMap = Record<string, unknown>;\nexport const other = 1,\n  Handlers: HandlerMap = { a: 1 };\n".to_string(),
            "import { Handlers, other } from './api';\nexport const result = [Handlers, other];\n",
        ),
        (
            format!("{companion}{wrapper}export const Handlers: HandlerMap = wrap((x: number) => {{ return x; }}, 1);\n"),
            format!("{companion}{wrapper}export const Handlers: HandlerMap = wrap((x: number) => {{ return x; }}, 2);\n"),
            "import { Handlers } from './api';\nexport const result = Handlers;\n",
        ),
        (
            format!("{companion}export const Handlers: HandlerMap = {{ a(x: number) {{ return x; }}, b: 1 }};\n"),
            format!("{companion}export const Handlers: HandlerMap = {{ a(x: number) {{ return x; }}, b: 2 }};\n"),
            "import { Handlers } from './api';\nexport const result = Handlers.a(1);\n",
        ),
        (
            format!("{companion}export const Handlers: HandlerMap = {{ url: 'http://example.test/a//b', value: 1 }};\n"),
            format!("{companion}export const Handlers: HandlerMap = {{ url: 'http://example.test/a//b', value: 2 }};\n"),
            "import { Handlers } from './api';\nexport const result = Handlers;\n",
        ),
        (
            "type HandlerMap = { a: number; b: number };\nexport const Handlers: HandlerMap = {\n  a: 1, // ordinary comment\n  b: 2\n};\n".to_string(),
            "type HandlerMap = { a: number; b: number };\nexport const Handlers: HandlerMap = {\n  a: 3, // ordinary comment\n  b: 2\n};\n".to_string(),
            "import { Handlers } from './api';\nexport const result = Handlers;\n",
        ),
    ] {
        for file in ["api.ts", "api.tsx"] {
            let output = a3_review_hook(
                |root| std::fs::write(root.join(file), &after).unwrap(),
                &[(file, &before), ("use.ts", usage)],
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{file}: {before} -> {after}\n{stderr}");
            let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
            assert!(json["api"]["const_value"].as_array().unwrap().iter()
                .any(|change| change["n"] == "Handlers"), "{stderr}");
            assert!(!json["api"]["mod"].as_array().into_iter().flatten()
                .any(|change| change["n"] == "Handlers"), "{stderr}");
        }
    }
}

#[test]
fn review_hook_trailing_optional_params_allow_parameter_documentation() {
    let repo = TestRepo::new();
    let before = "export function send(\n    // Recipient\n    to: string, retries = 0,\n) { return `${to}:${retries}`; }\n";
    repo.write("mailer.ts", before);
    repo.write("greeter.ts", "import { send } from './mailer';\nexport const first = send('a');\nexport const second = send('b', 2);\n");
    repo.init_git();
    repo.commit_all("initial");
    repo.write("mailer.ts", "export function send(\n    to: string,\n    // Retry count\n    retries = 0,\n    /** Skip sending. */\n    quiet = false,\n) { return quiet ? '' : `${to}:${retries}`; }\n");
    for staged in [false, true] {
        if staged {
            repo.stage_all();
            repo.write("mailer.ts", before);
        }
        let (code, hook) = review_hook_result(&repo, staged);
        assert_eq!(code, Some(0), "{hook}");
        assert_eq!(
            hook["api"]["mod_compat"][0]["reason"], "trailing_optional_params",
            "{hook}"
        );
        assert!(hook["impacts"].is_null(), "{hook}");
        for line in [1, 2] {
            assert!(
                hook["impact_info"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|group| group["refs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|r| r["p"] == "greeter.ts" && r["ln"] == line)),
                "{hook}"
            );
        }
    }
}

#[test]
fn review_hook_direct_const_callables_accept_compatible_parameter_extensions() {
    for (before, after, usage, reason) in [
        (
            "export const f = (value: number): number => value;\n",
            "export const f = (value: number, factor?: number): number => value * (factor ?? 2);\n",
            "f(1)",
            "trailing_optional_params",
        ),
        (
            "export const f = function (value: number): number { return value; };\n",
            "export const f = function (value: number, factor = 2): number { return value * factor; };\n",
            "f(1)",
            "trailing_optional_params",
        ),
        (
            "export const f = function named(options: { size: number }): number { return options.size; };\n",
            "export const f = function named(options: { size: number; label?: string }): number { return options.size; };\n",
            "f({ size: 1 })",
            "optional_object_props",
        ),
        (
            "export const f = ((value:number):number => value);\n",
            "export const f = (( value : number, factor = 2 ): number => value * factor);\n",
            "f(1)",
            "trailing_optional_params",
        ),
        (
            "export const f = value => value;\n",
            "export const f = (value, factor = 2) => value * factor;\n",
            "f(1)",
            "trailing_optional_params",
        ),
        (
            "export const f = async value => value;\n",
            "export const f = async (value, extra?: number) => value;\n",
            "f(1)",
            "trailing_optional_params",
        ),
        (
            "export const f = (options: { size: number }, ...rest: number[]): number => options.size;\n",
            "export const f = (options: { size: number; label?: string }, ...rest: number[]): number => options.size;\n",
            "f({ size: 1 }, 2)",
            "optional_object_props",
        ),
        (
            "export function f(options: { size: number }, ...rest: number[]): number { return options.size; }\n",
            "export function f(options: { size: number; label?: string }, ...rest: number[]): number { return options.size; }\n",
            "f({ size: 1 }, 2)",
            "optional_object_props",
        ),
    ] {
        for file in ["api.ts", "api.tsx"] {
            let caller = format!("import {{ f }} from './api';\nexport const result = {usage};\n");
            let output = a3_review_hook(
                |root| std::fs::write(root.join(file), after).unwrap(),
                &[(file, before), ("use.ts", &caller)],
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success(),
                "{file}: {before} -> {after}\n{stderr}"
            );
            let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
            assert!(
                json["api"]["mod_compat"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|change| change["n"] == "f" && change["reason"] == reason),
                "{stderr}"
            );
            assert!(
                !json["api"]["mod"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|change| change["n"] == "f"),
                "{stderr}"
            );
            assert!(
                !json["impacts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|impact| impact["syms"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|symbol| symbol == "f")),
                "{stderr}"
            );
            assert!(
                json["blocking_categories"]
                    .as_array()
                    .is_none_or(|categories| categories.is_empty()),
                "{stderr}"
            );
        }
    }
}

#[test]
fn review_hook_ts_alias_leading_operators_only_change_formatting() {
    let before = "\
export type Result<T> =
  | { ok: true; data: T }
  | { ok: false; reason: string };
export type Options = | Map<string, number> | null;
export type Colors = | 'red' | 'blue';
export type List<T> = Array<| T | null>;
export type Rows<T> = (| T | null)[];
export type Both<T> = & T & { id: number };
export type RecordOf<T> = { values: | T | null };
export type Single = | { id: number; };
";
    let without_leading = "\
export type Result<T> =
  { ok: true; data: T }
  | { ok: false; reason: string };
export type Options = Map<string, number> | null;
export type Colors = 'red' | 'blue';
export type List<T> = Array<T | null>;
export type Rows<T> = (T | null)[];
export type Both<T> = T & { id: number };
export type RecordOf<T> = { values: T | null };
export type Single = { id: number; };
";
    let repo = TestRepo::new();
    repo.init_git();
    repo.write("types.ts", before);
    repo.write(
        "use.ts",
        "import type { Result, Options, Colors, List, Rows, Both, RecordOf, Single } from './types';\n\
         export type Used = [Result<number>, Options, Colors, List<string>, Rows<string>, Both<{}>, RecordOf<number>, Single];\n",
    );
    repo.commit_all("base");
    for source in [
        before.replace("  |", "    |"),
        without_leading.to_owned(),
        without_leading.replace("\n  ", " "),
    ] {
        repo.write("types.ts", source);
        let output = cargo_bin()
            .args(["review", "--git", "--hook", "--dir"])
            .arg(repo.root())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(stderr.is_empty(), "{stderr}");
    }
}

#[test]
fn review_hook_ts_alias_leading_operators_preserve_type_changes() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write("types.ts", "export type Choice<T = string> = | T | null;\n");
    repo.write(
        "use.ts",
        "import type { Choice } from './types';\nexport type Used = Choice;\n",
    );
    repo.commit_all("base");
    for alias in [
        "Choice<T = string> = T | null | number",
        "Choice<T = string> = T",
        "Choice<T = number> = T | null",
        "Choice<T = string> = T & null",
    ] {
        repo.write("types.ts", format!("export type {alias};\n"));
        let output = cargo_bin()
            .args(["review", "--git", "--hook", "--dir"])
            .arg(repo.root())
            .output()
            .unwrap();
        let hook: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{alias}: {hook}");
        assert_eq!(hook["api"]["mod"][0]["n"], "Choice", "{alias}: {hook}");
    }
}

#[test]
fn review_hook_optional_union_object_props_keep_reason_exit_and_caller_classification() {
    for (old_param, new_param, compatible) in [
        (
            "options: { mode: string }",
            "options: { mode: string; label?: string }",
            true,
        ),
        (
            "options?: { mode: string }",
            "options?: { mode: string; label?: string }",
            true,
        ),
        (
            "options: { mode: string } = { mode: 'fast' }",
            "options: { mode: string; label?: string } = { mode: 'fast' }",
            true,
        ),
        (
            "options: { mode: string } | undefined",
            "options: { mode: string; label?: string } | undefined",
            true,
        ),
        (
            "options: { mode: string } | null",
            "options: { mode: string; label?: string } | null",
            true,
        ),
        (
            "options: { mode: string } | undefined = undefined",
            "options: { mode: string; label?: string } | undefined = undefined",
            true,
        ),
        (
            "options?: { mode: string } | null",
            "options?: { mode: string; label?: string } | null",
            true,
        ),
        (
            "options: undefined | { mode: string } | null",
            "options:\n | undefined\n | { mode: string; label?: string }\n | null",
            true,
        ),
        (
            "options: { mode: string } | undefined",
            "options: { mode: string; label?: string } | null",
            false,
        ),
    ] {
        for file in ["api.ts", "api.tsx"] {
            let before = format!(
                "export function save(name: string, {old_param}): string {{ return name; }}\n"
            );
            let after = format!(
                "export function save(name: string, {new_param}): string {{ return name; }}\n"
            );
            let caller = "import { save } from './api';\nexport const saved = save('a', { mode: 'fast' });\n";
            let output = a3_review_hook(
                |root| std::fs::write(root.join(file), &after).unwrap(),
                &[(file, &before), ("use.ts", caller)],
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(
                output.status.code(),
                Some(if compatible { 0 } else { 1 }),
                "{file} {old_param}: {stderr}"
            );
            assert!(
                output.stdout.is_empty(),
                "error JSON: {}",
                String::from_utf8_lossy(&output.stdout)
            );
            let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
            let contains_save = |items: &serde_json::Value| {
                items
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|item| item["n"] == "save")
            };
            assert_eq!(
                contains_save(&json["api"]["mod_compat"]),
                compatible,
                "{stderr}"
            );
            assert_eq!(contains_save(&json["api"]["mod"]), !compatible, "{stderr}");
            if compatible {
                assert_eq!(
                    json["api"]["mod_compat"][0]["reason"], "optional_object_props",
                    "{stderr}"
                );
            }
            let caller_is_blocking =
                json["impacts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|impact| {
                        impact["syms"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|name| name == "save")
                    });
            assert_eq!(caller_is_blocking, !compatible, "{stderr}");
            assert_eq!(
                json["blocking_categories"].as_array().unwrap().is_empty(),
                compatible,
                "{stderr}"
            );
        }
    }
}

#[test]
fn review_hook_destructured_optional_props_preserve_reason_exit_and_callers() {
    for (old_param, new_param, compatible) in [
        (
            "{ label }: { label: string } | Base",
            "{ label }: { label: string; hint?: string } | Base",
            true,
        ),
        (
            "{ label }: { label: string } | Base",
            "{ label, hint }: { label: string; hint?: string } | Base",
            false,
        ),
        (
            "{ label }: { label: string }",
            "{ label, hint = '' }: { label: string; hint?: number }",
            false,
        ),
        (
            "{ label }: { label: string }",
            "{ label, hint = null }: { label: string; hint?: string }",
            false,
        ),
        (
            "{ label }: { label: string }",
            "{ label, hint = `x` }: { label: string; hint?: 'a' | 'b' }",
            false,
        ),
        (
            "{ label }: { label: string }",
            "{ label, hint = 1n }: { label: string; hint?: number }",
            false,
        ),
        (
            "{ label }: { label: string }",
            "{ label, hint = -1n }: { label: string; hint?: number }",
            false,
        ),
        (
            "{ label }: { label: string }",
            "{ label, hint = -1 }: { label: string; hint?: string | number | null }",
            true,
        ),
        (
            "{ label }: { label: string }",
            "{ label }: { label: string; hint?: string }",
            true,
        ),
        (
            "{ label }: { label: string }",
            "{ label, hint }: { label: string; hint?: string }",
            true,
        ),
        (
            "{ label }: { label: string }",
            "{ label, hint = '' }: { label: string; hint?: string }",
            true,
        ),
        (
            "{ label }: { label: string } | undefined = { label: '' }",
            "{ label, hint }: { label: string; hint?: string } | undefined = { label: '' }",
            true,
        ),
        (
            "{ label }: { label: string }",
            "{ label, hint }: { label: string; hint: string }",
            false,
        ),
    ] {
        for (file, caller) in [
            (
                "api.ts",
                "import { Field } from './api';\nexport const value = Field({ label: 'Name' });\n",
            ),
            (
                "api.tsx",
                "import { Field } from './api';\nexport function Page() { return <Field label='Name' />; }\n",
            ),
        ] {
            let before = format!(
                "type Base = {{ label: string; mode: string }};\nexport function Field({old_param}): string {{ return ''; }}\n"
            );
            let after = format!(
                "type Base = {{ label: string; mode: string }};\nexport function Field({new_param}): string {{ return ''; }}\n"
            );
            let output = a3_review_hook(
                |root| std::fs::write(root.join(file), &after).unwrap(),
                &[(file, &before), ("use.tsx", caller)],
            );
            assert!(output.stdout.is_empty(), "{output:?}");
            assert_eq!(
                output.status.code(),
                Some(if compatible { 0 } else { 1 }),
                "{new_param}: {output:?}"
            );
            let result: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
            let bucket = if compatible { "mod_compat" } else { "mod" };
            let item = result["api"][bucket]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["n"] == "Field")
                .unwrap();
            if compatible {
                assert_eq!(item["reason"], "optional_object_props");
            }
            assert_eq!(
                result["blocking_categories"].as_array().unwrap().is_empty(),
                compatible,
                "{result}"
            );
            assert_eq!(
                result["impacts"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty()),
                !compatible,
                "{result}"
            );
            assert!(
                result["impact_info"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty()),
                "{result}"
            );
        }
    }
}

#[test]
fn review_hook_destructured_optional_props_body_bindings_stay_blocking() {
    for file in ["api.ts", "api.tsx"] {
        for body in [
            "const hint = label; return hint;",
            "var hint = label; return hint;",
            "function hint() {} return label;",
            "if (label) { var hint = label; } return label;",
            "for (var hint in data) {} return label;",
        ] {
            let before = format!(
                "export function Field({{ label }}: {{ label: string }}): string {{ {body} }}\n"
            );
            let after = format!(
                "export function Field({{ label, hint }}: {{ label: string; hint?: string }}): string {{ {body} }}\n"
            );
            let caller =
                "import { Field } from './api';\nexport const value = Field({ label: 'Name' });\n";
            let output = a3_review_hook(
                |root| std::fs::write(root.join(file), &after).unwrap(),
                &[(file, &before), ("use.ts", caller)],
            );
            assert!(output.stdout.is_empty(), "{output:?}");
            assert_eq!(output.status.code(), Some(1), "{body}: {output:?}");
            let result: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
            assert!(
                result["api"]["mod"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["n"] == "Field"),
                "{result}"
            );
            assert!(
                result["api"]["mod_compat"]
                    .as_array()
                    .is_none_or(Vec::is_empty)
            );
            assert!(
                result["impacts"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty()),
                "{result}"
            );
        }
    }
}

#[test]
fn review_hook_direct_const_callable_contract_changes_remain_blocking() {
    let before = "export const f = (value: number): number => value;\n";
    for (before, after, usage) in [
        (
            before,
            "export const f = (value: number, extra: number): number => value;\n",
            "f(1)",
        ),
        (
            before,
            "export const f = (value: number, extra?: number): string => 'x';\n",
            "f(1)",
        ),
        (
            before,
            "export const f = async (value: number, extra?: number): number => value;\n",
            "f(1)",
        ),
        (
            before,
            "export const f = function (value: number, extra?: number): number { return value; };\n",
            "f(1)",
        ),
        (
            before,
            "export const f = ((value: number, extra?: number): number => value);\n",
            "f(1)",
        ),
        (
            "export const f = value => value;\n",
            "export const f = (value: number, extra = 1) => value;\n",
            "f('x')",
        ),
        (
            "export const f = value => value;\n",
            "export const f = (renamed?: number) => renamed;\n",
            "f('x')",
        ),
        (
            "export const f = wrap((value: number): number => value);\n",
            "export const f = wrap((value: number, extra?: number): number => value);\n",
            "f(1)",
        ),
        (
            "export const f = <T extends number>(value: T): T => value;\n",
            "export const f = <T extends string>(value: T, extra?: number): T => value;\n",
            "f(1)",
        ),
        (
            "export const f = (...rest: number[]): number => 1;\n",
            "export const f = (...rest: number[], extra?: number): number => 1;\n",
            "f(1)",
        ),
        (
            "const other = 1,\n  f = (value?: number): number => value ?? other;\nexport { f };\n",
            "const other = 1,\n  f = (value: number): number => value;\nexport { f };\n",
            "f()",
        ),
        (
            "const other = 1,\n  f: (value: 'a b') => string = value => value;\nexport { f };\n",
            "const other = 1,\n  f: (value: 'a  b') => string = (value, extra = 1) => value;\nexport { f };\n",
            "f('a b')",
        ),
        (
            "export const f: (value: number) => number = value => value;\n",
            "export const f: (value: string) => string = (value, extra = 1) => value;\n",
            "f(1)",
        ),
    ] {
        for file in ["api.ts", "api.tsx"] {
            let caller = format!("import {{ f }} from './api';\nexport const result = {usage};\n");
            let output = a3_review_hook(
                |root| std::fs::write(root.join(file), after).unwrap(),
                &[(file, before), ("use.ts", &caller)],
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{before} -> {after}\n{stderr}");
            let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
            assert!(
                json["api"]["mod"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|change| change["n"] == "f"),
                "{stderr}"
            );
            assert!(
                !json["api"]["mod_compat"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|change| change["n"] == "f"),
                "{stderr}"
            );
        }
    }
}

#[test]
fn review_hook_literal_type_whitespace_is_not_callable_compatibility() {
    for (old_params, new_params, tail, usage) in [
        (
            "value: 'a b'",
            "value: 'a  b', extra?: number",
            "number",
            "f('a b')",
        ),
        (
            "value: `a b${string}`",
            "value: `a  b${string}`, extra?: number",
            "number",
            "f('a bx')",
        ),
        (
            "options: { label: 'a b' }",
            "options: { label: 'a  b'; extra?: number }",
            "number",
            "f({ label: 'a b' })",
        ),
    ] {
        for is_const in [false, true] {
            let (before, after) = if is_const {
                (
                    format!("export const f = ({old_params}): {tail} => 1;\n"),
                    format!("export const f = ({new_params}): {tail} => 1;\n"),
                )
            } else {
                (
                    format!("export function f({old_params}): {tail} {{ return 1; }}\n"),
                    format!("export function f({new_params}): {tail} {{ return 1; }}\n"),
                )
            };
            let caller = format!("import {{ f }} from './api';\nexport const result = {usage};\n");
            let output = a3_review_hook(
                |root| std::fs::write(root.join("api.ts"), &after).unwrap(),
                &[("api.ts", &before), ("use.ts", &caller)],
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{before} -> {after}\n{stderr}");
            let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
            assert!(
                json["api"]["mod"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|change| change["n"] == "f"),
                "{stderr}"
            );
        }
    }
}

#[test]
fn review_hook_const_annotation_literal_changes_do_not_use_value_bucket() {
    for (old_type, new_type, expected) in [
        ("'a b'", "'a  b'", "mod"),
        ("`a b${string}`", "`a  b${string}`", "mod"),
        ("string", "string", "const_value"),
    ] {
        let before = format!("export const f: (value: {old_type}) => string = value => value;\n");
        // 空白の整形と初期化子変更だけなら既存 const_value の優先順位を維持する。
        let after = format!(
            "export const   f : ( value : {new_type} ) => string = (value, extra = 1) => value;\n"
        );
        let output = a3_review_hook(
            |root| std::fs::write(root.join("api.ts"), &after).unwrap(),
            &[
                ("api.ts", &before),
                (
                    "use.ts",
                    "import { f } from './api';\nexport const result = f('a b');\n",
                ),
            ],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.success(),
            expected == "const_value",
            "{stderr}"
        );
        let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
        assert!(
            json["api"][expected]
                .as_array()
                .unwrap()
                .iter()
                .any(|change| change["n"] == "f"),
            "{stderr}"
        );
        assert!(
            !json["api"]["mod_compat"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|change| change["n"] == "f"),
            "{stderr}"
        );
    }
}

#[test]
fn review_hook_barrel_reexports_do_not_count_as_unupdated_callers() {
    let before = "import { memo } from 'react';\nexport const Card = memo(function Card({ label }: { label: string }) {\n  return <span>{label}</span>;\n});\n";
    let after = "import { memo } from 'react';\nexport const Card = memo(function Card({ label, tone }: { label: string; tone: string }) {\n  return <span data-tone={tone}>{label}</span>;\n});\n";
    for (file, barrel, updated, closed) in [
        ("index.ts", "export { Card } from './Card';\n", true, true),
        (
            "index.tsx",
            "export {\n Card,\n} from './Card';\n",
            true,
            true,
        ),
        ("index.js", "export {Card} from './Card';\n", true, true),
        (
            "index.ts",
            "export { Card as Card } from './Card';\n",
            true,
            true,
        ),
        (
            "index.ts",
            "/* カード */ export { Card } from './Card';\n",
            true,
            true,
        ),
        ("index.ts", "export { Card } from './Card';\n", false, false),
        (
            "index.ts",
            "export { Card as LegacyCard } from './Card';\n",
            true,
            false,
        ),
        (
            "index.ts",
            "import { Card } from './Card';\nexport { Card };\n",
            true,
            false,
        ),
        (
            "index.ts",
            "import { Card } from './Card';\nexport default Card;\n",
            true,
            false,
        ),
        (
            "index.ts",
            "import { Card } from './Card';\nexport { Card } from './Card'; Card({ label: 'a' });\n",
            true,
            false,
        ),
        (
            "index.ts",
            "export { Card } from './Card';\nconst broken = ;\n",
            true,
            false,
        ),
    ] {
        // 改名ケースにも名前索引で見える実 caller を置き、空集合ガードだけでは
        // 改名の除外ミスを隠せない対照にする。
        let import = if barrel.contains("LegacyCard") {
            "import { Card } from './Card';"
        } else if barrel.contains("export default") {
            "import Card from './index';"
        } else {
            "import { Card } from './index';"
        };
        let old_usage =
            format!("{import}\nexport function List() {{\n  return <Card label=\"a\" />;\n}}\n");
        let new_usage = format!(
            "{import}\nexport function List() {{\n  return <Card label=\"a\" tone=\"x\" />;\n}}\n"
        );
        let output = a3_review_hook(
            |root| {
                std::fs::write(root.join("Card.tsx"), after).unwrap();
                if updated {
                    std::fs::write(root.join("List.tsx"), &new_usage).unwrap();
                }
            },
            &[
                ("Card.tsx", before),
                (file, barrel),
                ("List.tsx", &old_usage),
                // Card の判定を無関係な未使用 List の警告と混同しない。
                (
                    "entry.tsx",
                    "import { List } from './List';\nexport const page = <List />;\n",
                ),
            ],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.success(),
            closed,
            "{file}: {barrel}\n{stderr}"
        );
        let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
        let category = if closed { "mod_closed" } else { "mod" };
        let other = if closed { "mod" } else { "mod_closed" };
        assert!(
            json["api"][category]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["n"] == "Card"),
            "{stderr}"
        );
        assert!(
            !json["api"][other]
                .as_array()
                .into_iter()
                .flatten()
                .any(|s| s["n"] == "Card"),
            "{stderr}"
        );
    }
}

#[test]
fn review_hook_callback_header_changes_stay_blocking() {
    let before =
        "export const handle = wrap((req: Request): Response => { return 1; }, { retry: 1 });\n";
    for (before, after) in [
        (
            before,
            "export const handle = wrap((req: Request, ctx: unknown): Response => { return 2; }, { retry: 1 });\n",
        ),
        (
            before,
            "export const handle = wrap((req: Request): Other => { return 2; }, { retry: 1 });\n",
        ),
        (
            before,
            "export const handle = other((req: Request): Response => { return 2; }, { retry: 1 });\n",
        ),
        (
            before,
            "export const handle = wrap((req: Request): Response => { return 2; }, { retry: 2 });\n",
        ),
        (
            "export const handle = wrap(() => 1, 'a b');\n",
            "export const handle = wrap(() => 2, 'a  b');\n",
        ),
    ] {
        let output = a3_review_hook(
            |root| std::fs::write(root.join("api.ts"), after).unwrap(),
            &[
                ("api.ts", before),
                (
                    "use.ts",
                    "import { handle } from './api';\nexport function use() { return handle(request); }\n",
                ),
            ],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
        assert_eq!(json["api"]["mod"][0]["n"], "handle", "{stderr}");
        assert!(json["api"]["callback_body"].is_null(), "{stderr}");
    }
    for (before, after) in [
        (
            "export const handle = wrap(q`select ${name} from items`);\n",
            "export const handle = wrap(q`select ${other} from items`);\n",
        ),
        (
            "export const handle = wrap(q`select ${name} from items`);\n",
            "export const handle = wrap(q`select ${name}${other} from items`);\n",
        ),
        (
            "export const handle = wrap(q`select items`);\n",
            "export const handle = wrap(sql`select active_items`);\n",
        ),
        (
            "export const handle = wrap(q<A>`select items`);\n",
            "export const handle = wrap(q<B>`select active_items`);\n",
        ),
        (
            "export const handle = wrap(`select items`);\n",
            "export const handle = wrap(`select active_items`);\n",
        ),
        (
            "export const handle = wrap('select items');\n",
            "export const handle = wrap('select active_items');\n",
        ),
    ] {
        let output = a3_review_hook(
            |root| std::fs::write(root.join("api.ts"), after).unwrap(),
            &[
                ("api.ts", before),
                (
                    "use.ts",
                    "import { handle } from './api';\nexport const used = handle;\n",
                ),
            ],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{before} -> {after}: {stderr}");
        let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
        assert_eq!(json["api"]["mod"][0]["n"], "handle", "{stderr}");
        assert!(json["api"]["callback_body"].is_null(), "{stderr}");
    }
}

#[test]
fn review_hook_callback_body_edits_remain_visible() {
    for (file, before, after, usage) in [
        (
            "api.ts",
            "export const handle = wrap(async (req: Request) => { return req.old; });\n",
            "export const handle = wrap(async (req: Request) => { return req.new; });\n",
            "handle(request)",
        ),
        (
            "api.ts",
            "export const handle = create(set => ({ a: 1, b: 2 }));\n",
            "export const handle = create(set => ({ a: 1 }));\n",
            "handle.a",
        ),
        (
            "api.js",
            "export const handle = wrap(async req => { return req.old; });\n",
            "export const handle = wrap(async req => { return req.new; });\n",
            "handle(request)",
        ),
    ] {
        let use_source = format!(
            "import {{ handle }} from './api';\nexport function use() {{ return {usage}; }}\n"
        );
        let mut strict_output = None;
        let output = a3_review_hook(
            |root| {
                std::fs::write(root.join(file), after).unwrap();
                strict_output = Some(
                    cargo_bin()
                        .args([
                            "review",
                            "--dir",
                            root.to_str().unwrap(),
                            "--git",
                            "--hook",
                            "--strict-public-const-values",
                        ])
                        .output()
                        .unwrap(),
                );
            },
            &[(file, before), ("use.ts", &use_source)],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
        assert_eq!(json["blocking_categories"], serde_json::json!([]));
        assert_eq!(json["api"]["callback_body"][0]["n"], "handle");
        assert_eq!(
            json["api"]["callback_body"][0]["reason"],
            "callback_body_change"
        );
        assert!(json["api"]["mod"].is_null(), "{stderr}");
        assert!(json["api"]["mod_compat"].is_null(), "{stderr}");
        let strict = strict_output.unwrap();
        let stderr = String::from_utf8_lossy(&strict.stderr);
        assert!(!strict.status.success(), "{stderr}");
        let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
        assert_eq!(
            json["blocking_categories"],
            serde_json::json!(["impacts", "api.callback_body"]),
            "{stderr}"
        );
    }
}

#[test]
fn review_hook_tagged_template_text_is_informational() {
    let before = "export const handle = view('totals').as(q`select ${name} from items`);\n";
    let after = "export const handle = view('totals').as(q`select ${name} from active_items`);\n";
    let mut strict_output = None;
    let output = a3_review_hook(
        |root| {
            std::fs::write(root.join("api.ts"), after).unwrap();
            strict_output = Some(
                cargo_bin()
                    .args([
                        "review",
                        "--dir",
                        root.to_str().unwrap(),
                        "--git",
                        "--hook",
                        "--strict-public-const-values",
                    ])
                    .output()
                    .unwrap(),
            );
        },
        &[
            ("api.ts", before),
            (
                "use.ts",
                "import { handle } from './api';\nexport const used = handle;\n",
            ),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
    assert_eq!(json["blocking_categories"], serde_json::json!([]));
    assert_eq!(json["api"]["callback_body"][0]["n"], "handle");
    assert_eq!(
        json["api"]["callback_body"][0]["reason"],
        "callback_body_change"
    );
    assert!(json["api"]["mod"].is_null(), "{stderr}");
    assert!(json["impacts"].is_null(), "{stderr}");

    let strict = strict_output.unwrap();
    let stderr = String::from_utf8_lossy(&strict.stderr);
    assert!(!strict.status.success(), "{stderr}");
    let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
    assert_eq!(
        json["blocking_categories"],
        serde_json::json!(["impacts", "api.callback_body"]),
        "{stderr}"
    );
}

#[test]
fn review_hook_object_argument_callback_bodies_are_informational() {
    for (index, (before, after)) in [
        (
            "export const plugin = host.register<Settings>({ size: async ({}, done: (value: number) => Promise<void>) => { await done(1); } });\n",
            "export const plugin = host.register<Settings>({ size: async ({}, done: (value: number) => Promise<void>) => { await done(2); } });\n",
        ),
        (
            "export const plugin = host.register<Settings>({ setup() { return 1; } });\n",
            "export const plugin = host.register<Settings>({ setup() { return 2; } });\n",
        ),
        (
            "export const plugin = host.register<Settings>({ nested: { setup() { return 1; } } });\n",
            "export const plugin = host.register<Settings>({ nested: { setup() { return 2; } } });\n",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let use_source = match index {
            1 => "import { plugin } from './api';\nexport const used = plugin.setup();\n",
            2 => "import { plugin } from './api';\nexport const used = plugin.nested.setup();\n",
            _ => "import { plugin } from './api';\nexport const used = plugin;\n",
        };
        let mut strict_output = None;
        let output = a3_review_hook(
            |root| {
                std::fs::write(root.join("api.ts"), after).unwrap();
                if index == 0 {
                    strict_output = Some(
                        cargo_bin()
                            .args([
                                "review",
                                "--dir",
                                root.to_str().unwrap(),
                                "--git",
                                "--hook",
                                "--strict-public-const-values",
                            ])
                            .output()
                            .unwrap(),
                    );
                }
            },
            &[("api.ts", before), ("use.ts", use_source)],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
        assert_eq!(json["blocking_categories"], serde_json::json!([]));
        assert_eq!(json["api"]["callback_body"][0]["n"], "plugin");
        assert!(json["api"]["mod"].is_null(), "{stderr}");
        assert!(json["impacts"].is_null(), "{stderr}");
        if let Some(strict) = strict_output {
            let stderr = String::from_utf8_lossy(&strict.stderr);
            assert!(!strict.status.success(), "{stderr}");
            let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
            assert_eq!(
                json["blocking_categories"],
                serde_json::json!(["impacts", "api.callback_body"]),
                "{stderr}"
            );
        }
    }
}

#[test]
fn review_hook_object_argument_callback_contract_changes_stay_blocking() {
    for (before, after) in [
        (
            "export const plugin = wrap({ fn: () => 1 });\n",
            "export const plugin = wrap({ fn: () => 2, added: 1 });\n",
        ),
        (
            "export const plugin = wrap({ fn: (item: Item) => item.old });\n",
            "export const plugin = wrap({ fn: (item: Other) => item.new });\n",
        ),
        (
            "export const plugin = wrap({ fn: () => 1 });\n",
            "export const plugin = wrap({ fn: [() => 2] });\n",
        ),
        (
            "export const plugin = wrap<Settings>({ fn: () => 1 });\n",
            "export const plugin = wrap<Other>({ fn: () => 2 });\n",
        ),
    ] {
        let output = a3_review_hook(
            |root| std::fs::write(root.join("api.ts"), after).unwrap(),
            &[
                ("api.ts", before),
                (
                    "use.ts",
                    "import { plugin } from './api';\nexport const used = plugin;\n",
                ),
            ],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{before} -> {after}: {stderr}");
        let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
        assert_eq!(json["api"]["mod"][0]["n"], "plugin", "{stderr}");
        assert!(json["api"]["callback_body"].is_null(), "{stderr}");
    }
}

#[test]
fn review_hook_python_multiline_call_updates_require_valid_changed_calls() {
    let before = "def render(name, *, punctuation, **options):\n    return name + punctuation\n";
    let after = "def render(name, *, greeting, punctuation, **options):\n    return greeting + name + punctuation\n";
    for (label, import, old_call, new_call, closed) in [
        (
            "direct call",
            "from pkg.api import render",
            "render(\n    'world',\n    punctuation='!',\n)",
            "render(\n    'world',\n    greeting='Hello',\n    punctuation='!',\n)",
            true,
        ),
        (
            "module attribute call",
            "import pkg.api",
            "pkg.api.render(\n    'world',\n    punctuation='!',\n)",
            "pkg.api.render(\n    'world',\n    greeting='Hello',\n    punctuation='!',\n)",
            true,
        ),
        (
            "nested call",
            "from pkg.api import render",
            "print(render(\n    'world',\n    punctuation='!',\n))",
            "print(render(\n    'world',\n    greeting='Hello',\n    punctuation='!',\n))",
            true,
        ),
        (
            "missing required keyword",
            "from pkg.api import render",
            "render(\n    'world',\n    punctuation='!',\n)",
            "render(\n    'world',\n    punctuation='?',\n)",
            false,
        ),
        (
            "keyword-only supplied positionally",
            "from pkg.api import render",
            "render(\n    'world',\n    punctuation='!',\n)",
            "render(\n    'world',\n    'Hello',\n    punctuation='!',\n)",
            false,
        ),
        (
            "keyword expansion",
            "from pkg.api import render",
            "render(\n    'world',\n    punctuation='!',\n)",
            "render(\n    'world',\n    **options,\n    punctuation='!',\n)",
            false,
        ),
        (
            "function value in argument",
            "from pkg.api import render",
            "consume(\n    render,\n    'old',\n)",
            "consume(\n    render,\n    'new',\n)",
            false,
        ),
        (
            "receiver of another call",
            "from pkg.api import render",
            "render.invoke(\n    'old',\n)",
            "render.invoke(\n    'new',\n)",
            false,
        ),
        (
            "only outer call changed",
            "from pkg.api import render",
            "print(\n    render(\n        'world',\n        greeting='Hello',\n        punctuation='!',\n    ),\n    'old',\n)",
            "print(\n    render(\n        'world',\n        greeting='Hello',\n        punctuation='!',\n    ),\n    'new',\n)",
            false,
        ),
        (
            "only outside call changed",
            "from pkg.api import render",
            "render(\n    'world',\n    greeting='Hello',\n    punctuation='!',\n)\nmarker = 'old'",
            "render(\n    'world',\n    greeting='Hello',\n    punctuation='!',\n)\nmarker = 'new'",
            false,
        ),
        (
            "another caller is unchanged",
            "from pkg.api import render",
            "render(\n    'world',\n    punctuation='!',\n)\nrender('other', punctuation='!')",
            "render(\n    'world',\n    greeting='Hello',\n    punctuation='!',\n)\nrender('other', punctuation='!')",
            false,
        ),
        (
            "parse error",
            "from pkg.api import render",
            "render(\n    'world',\n    punctuation='!',\n)",
            "render(\n    'world',\n    greeting='Hello',\n    punctuation='!',\n)\ndef broken(",
            false,
        ),
    ] {
        let old_usage = format!("{import}\n\n{old_call}\n");
        let new_usage = format!("{import}\n\n{new_call}\n");
        let output = a3_review_hook(
            |root| {
                std::fs::write(root.join("pkg/api.py"), after).unwrap();
                std::fs::write(root.join("app.py"), &new_usage).unwrap();
            },
            &[
                ("pkg/__init__.py", ""),
                ("pkg/api.py", before),
                ("app.py", &old_usage),
            ],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(i32::from(!closed)),
            "{label}: {stderr}"
        );
        let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
        for (category, expected) in [("mod_closed", closed), ("mod", !closed)] {
            assert_eq!(
                json["api"][category]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|s| s["n"] == "render"),
                expected,
                "{label}: {stderr}",
            );
        }
    }
}

#[test]
fn review_hook_python_multiline_unchecked_class_call_stays_blocking() {
    let before = "class Base:\n    pass\n\nclass Service:\n    pass\n";
    let after = "class Base:\n    pass\n\nclass Service(Base):\n    pass\n";
    let old_usage = "from pkg.api import Service\n\nService(\n    # old\n)\n";
    let new_usage = "from pkg.api import Service\n\nService(\n    # new\n)\n";
    let output = a3_review_hook(
        |root| {
            std::fs::write(root.join("pkg/api.py"), after).unwrap();
            std::fs::write(root.join("app.py"), new_usage).unwrap();
        },
        &[
            ("pkg/__init__.py", ""),
            ("pkg/api.py", before),
            ("app.py", old_usage),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
    assert!(
        json["api"]["mod"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["n"] == "Service"),
        "{stderr}"
    );
}

/// Issue #251: 戻り値の注釈だけを変え、新しく足したテスト関数の呼び出し行が旧版の別の関数と
/// 同じ文字列だと、git diff はその行を context 行にする。結果の比較を新しい型に合わせて
/// 書き換えていれば `mod_closed` にして終了コードを 0 にし、旧契約の比較が残る対照は `mod`
/// のまま 1 で終える。staged では index のスナップショットを base の旧版と比べる。
#[test]
fn review_hook_python_return_annotation_change_follows_rewritten_result_comparisons() {
    let app_before = "def build():\n    return \"done\"\n\n\ndef entry():\n    return build()\n\n\nif __name__ == \"__main__\":\n    print(entry())\n";
    let app_after = "def build():\n    return \"done\"\n\n\ndef entry() -> int:\n    return 0 if build() else 1\n\n\nif __name__ == \"__main__\":\n    raise SystemExit(entry())\n";
    let test_before = "from app import entry\n\n\ndef test_entry_returns_text():\n    result = entry()\n    assert result == \"done\"\n";
    for (label, test_after, closed) in [
        (
            "new test function reuses the old call line",
            "from app import build, entry\n\n\ndef test_build_returns_text():\n    assert build() == \"done\"\n\n\ndef test_entry_returns_exit_code():\n    result = entry()\n    assert result == 0\n",
            true,
        ),
        (
            "old comparison is kept",
            "from app import entry\n\n\ndef test_entry_returns_text():\n    print(\"checking\")\n    result = entry()\n    assert result == \"done\"\n",
            false,
        ),
    ] {
        for staged in [false, true] {
            let repo = TestRepo::new();
            repo.write("app.py", app_before);
            repo.write("test_app.py", test_before);
            repo.init_git();
            repo.commit_all("base");
            repo.write("app.py", app_after);
            repo.write("test_app.py", test_after);
            let mut command = cargo_bin();
            command
                .args(["review", "--git", "--hook", "--dir"])
                .arg(repo.root());
            if staged {
                repo.stage_all();
                // 作業ツリーだけを旧版の呼び出し側に戻し、index の内容で判定することを確かめる。
                repo.write("test_app.py", test_before);
                command.arg("--staged");
            }
            let output = command.output().expect("run review");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(
                output.status.code(),
                Some(i32::from(!closed)),
                "{label} (staged={staged}): {stderr}"
            );
            let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
            for (category, expected) in [("mod_closed", closed), ("mod", !closed)] {
                assert_eq!(
                    json["api"][category]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|symbol| symbol["n"] == "entry"),
                    expected,
                    "{label} (staged={staged}): {stderr}"
                );
            }
        }
    }
}

#[test]
fn review_hook_multiline_jsx_checks_only_the_opening_tag() {
    let before = "import { memo } from 'react';\nexport const Card = memo(function Card({ label }: { label: string }) {\n  return <span>{label}</span>;\n});\n";
    let after = "import { memo } from 'react';\nexport const Card = memo(function Card({ label, tone }: { label: string; tone: string }) {\n  return <span data-tone={tone}>{label}</span>;\n});\n";
    for (import, name) in [
        ("import { Card } from './Card';", "Card"),
        ("import * as ns from './Card';", "ns.Card"),
    ] {
        for (old_tag, new_tag, closed) in [
            (
                format!("<{name}\n    label=\"a\"\n  />"),
                format!("<{name}\n    label=\"a\"\n    tone=\"x\"\n  />"),
                true,
            ),
            (
                format!("<{name}\n    label=\"a\"\n  >\n    old\n  </{name}>"),
                format!("<{name}\n    label=\"a\"\n    tone=\"x\"\n  >\n    old\n  </{name}>"),
                true,
            ),
            (
                format!("<{name}\n    label=\"a\"\n  >\n    old\n  </{name}>"),
                format!("<{name}\n    label=\"a\"\n  >\n    new\n  </{name}>"),
                false,
            ),
        ] {
            let old_usage =
                format!("{import}\nexport function List() {{\n  return {old_tag};\n}}\n");
            let new_usage =
                format!("{import}\nexport function List() {{\n  return {new_tag};\n}}\n");
            let output = a3_review_hook(
                |root| {
                    std::fs::write(root.join("Card.tsx"), after).unwrap();
                    std::fs::write(root.join("List.tsx"), &new_usage).unwrap();
                },
                &[("Card.tsx", before), ("List.tsx", &old_usage)],
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.success(), closed, "{new_usage}\n{stderr}");
            let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
            let category = if closed { "mod_closed" } else { "mod" };
            let other = if closed { "mod" } else { "mod_closed" };
            assert!(
                !json["api"][other]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|s| s["n"] == "Card"),
                "{stderr}",
            );
            assert!(
                json["api"][category]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| s["n"] == "Card"),
                "{stderr}"
            );
        }
    }
}

#[test]
fn review_hook_attributes_removed_generated_method_to_surviving_source_class() {
    let source_class =
        "export class Formatter { formatItem(value: number): string { return String(value); } }\n";
    let generated_class =
        "export class Formatter { formatItem(value) { return String(value); } }\n";
    let source_call =
        "import { Formatter } from './util.ts';\nconsole.log(new Formatter().formatItem(1));\n";
    let generated_call = "import { Formatter as OldFormatter } from '../dist/util.js';\nconsole.log(new OldFormatter().formatItem(1));\n";
    for (legacy, should_block) in [(None, false), (Some(generated_call), true)] {
        let mut files = vec![
            (
                "package.json",
                "{\"name\":\"example\",\"private\":true,\"type\":\"module\"}\n",
            ),
            ("src/util.ts", source_class),
            ("src/main.ts", source_call),
            ("dist/util.js", generated_class),
            (
                "dist/util.d.ts",
                "export declare class Formatter { formatItem(value: number): string; }\n",
            ),
            (
                "dist/main.js",
                "import { Formatter } from './util.js';\nnew Formatter().formatItem(1);\n",
            ),
        ];
        if let Some(legacy) = legacy {
            files.push(("src/legacy.ts", legacy));
        }
        let output = a3_review_hook(
            |root| {
                std::fs::remove_file(root.join("dist/util.js")).unwrap();
                std::fs::remove_file(root.join("dist/util.d.ts")).unwrap();
                std::fs::remove_file(root.join("dist/main.js")).unwrap();
            },
            &files,
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(!output.status.success(), should_block, "{stderr}");
        if should_block {
            assert!(stderr.contains("\"rm\""), "{stderr}");
        } else {
            assert!(stderr.contains("\"rm_dead\""), "{stderr}");
            assert!(!stderr.contains("\"rm\""), "{stderr}");
        }
    }
}

#[test]
fn review_hook_keeps_removed_method_when_survivor_owner_is_unproven() {
    let generated = "export class Formatter { formatItem(value) { return String(value); } }\n";
    let source =
        "export class Formatter { formatItem(value: number): string { return String(value); } }\n";
    let cases = [
        (
            source,
            "import { Formatter } from './util.ts';\nfunction run(Formatter: any) { new Formatter().formatItem(1); }\nrun(null);\n",
            None,
        ),
        (
            "export class Formatter {}\n",
            "import { Formatter } from './util.ts';\nnew Formatter().formatItem(1);\n",
            Some("export class Other { formatItem() { return 'x'; } }\n"),
        ),
        (
            "import { Formatter as OldFormatter } from '../dist/util.js';\nexport class Formatter { formatItem() { return new OldFormatter().formatItem(1); } }\n",
            "import { Formatter } from './util.ts';\nnew Formatter().formatItem(1);\n",
            None,
        ),
        (
            "export class Formatter { constructor() { return replacement; } formatItem() { return 'x'; } }\n",
            "import { Formatter } from './util.ts';\nnew Formatter().formatItem(1);\n",
            None,
        ),
        (
            source,
            "import type { Formatter } from './util.ts';\nnew Formatter().formatItem(1);\n",
            None,
        ),
        (
            source,
            "import { type Formatter } from './util.ts';\nnew Formatter().formatItem(1);\n",
            None,
        ),
    ];
    for (util, main, other) in cases {
        let mut files = vec![
            (
                "package.json",
                "{\"name\":\"example\",\"private\":true,\"type\":\"module\"}\n",
            ),
            ("src/util.ts", util),
            ("src/main.ts", main),
            ("dist/util.js", generated),
        ];
        if let Some(other) = other {
            files.push(("src/other.ts", other));
        }
        let output = a3_review_hook(
            |root| std::fs::remove_file(root.join("dist/util.js")).unwrap(),
            &files,
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{main}\n{stderr}");
        assert!(stderr.contains("\"rm\""), "{main}\n{stderr}");
    }

    let output = a3_review_hook(
        |root| std::fs::remove_file(root.join("src/util.js")).unwrap(),
        &[
            ("src/util.ts", source),
            ("src/util.js", generated),
            (
                "src/main.ts",
                "import { Formatter } from './util';\nnew Formatter().formatItem(1);\n",
            ),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("\"rm\""), "{stderr}");
}

#[test]
fn review_hook_distinguishes_independent_names_from_removed_function_calls() {
    let before =
        "def abort(message):\n    raise SystemExit(message)\ndef version():\n    return '1.0'\n";
    let after = "def version():\n    return '1.0'\n";
    for (source, notify, informational) in [
        (
            "def abort(message):\n    print(message)\n",
            "def abort(message):\n    print(message)\n",
            true,
        ),
        (
            "def abort(message):\n    print(message)\nabort('failed')\n",
            "",
            true,
        ),
        ("from tools.util import abort\nabort('failed')\n", "", false),
    ] {
        let output = a3_review_hook(
            |root| std::fs::write(root.join("tools/util.py"), after).unwrap(),
            &[
                ("tools/util.py", before),
                ("tools/report.py", source),
                ("tools/notify.py", notify),
            ],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), informational, "{source}\n{stderr}");
        assert_eq!(stderr.contains("\"rm\""), !informational, "{stderr}");
    }
    let before = "pub fn total(x: u32) -> u32 { x }\npub fn keep() -> u32 { 1 }\n";
    let after = "pub fn keep() -> u32 { 1 }\n";
    for (source, informational) in [
        ("pub fn run() -> u32 { let total = 3; total }\n", true),
        (
            "use crate::a::total;\npub fn run() -> u32 { total(3) }\n",
            false,
        ),
    ] {
        let output = a3_review_hook(
            |root| std::fs::write(root.join("src/a.rs"), after).unwrap(),
            &[
                ("src/lib.rs", "pub mod a;\npub mod b;\n"),
                ("src/a.rs", before),
                ("src/b.rs", source),
            ],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), informational, "{source}\n{stderr}");
        assert_eq!(stderr.contains("\"rm\""), !informational, "{stderr}");
    }
}

#[test]
fn review_hook_same_name_added_does_not_hide_modified_impact() {
    let before = format!(
        "pub mod consumer;\npub struct A;\nimpl A {{\n    pub fn new(value: u8) -> Self {{ Self }}\n}}\n{}pub struct B;\n{}",
        "\n".repeat(12),
        "\n".repeat(12)
    );
    let after = format!(
        "{}impl B {{\n    pub fn new() -> Self {{ Self }}\n}}\n",
        before.replacen("new(value: u8)", "new(value: u8, extra: u8)", 1)
    );
    let output = a3_review_hook(
        |root| std::fs::write(root.join("src/lib.rs"), &after).unwrap(),
        &[
            ("src/lib.rs", &before),
            (
                "src/consumer.rs",
                "use crate::A;\npub fn run() { let _ = A::new(1); }\n",
            ),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
    assert!(
        json["impacts"].as_array().is_some_and(|impacts| {
            impacts
                .iter()
                .any(|impact| impact["syms"] == serde_json::json!(["new"]))
        }),
        "後続の同名 added が modified の caller を消してはならない: {stderr}"
    );
    assert!(
        json["api"]["mod"]
            .as_array()
            .is_some_and(|mods| mods.iter().any(|change| change["n"] == "A.new")),
        "対照として破壊的な契約変更も残す: {stderr}"
    );
}

#[test]
fn review_hook_ignores_rust_cfg_keys_when_public_method_is_removed() {
    let manifest = "[package]\nname = \"cfg-key-test\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"src/lib.rs\"\n";
    let before = "pub struct Lang;\nimpl Lang { pub fn feature(&self) -> bool { true } }\n";
    let after = "pub struct Lang;\n";
    let flags = "#[cfg(feature = \"extra\")]\npub fn optional() {}\npub fn check() -> bool { cfg!(feature = \"extra\") }\n";

    let cfg_only = a3_review_hook(
        |root| std::fs::write(root.join("src/lib.rs"), after).unwrap(),
        &[
            ("Cargo.toml", manifest),
            ("src/lib.rs", before),
            ("src/flags.rs", flags),
        ],
    );
    assert!(
        cfg_only.status.success(),
        "cfg 条件のキーだけでは削除を blocking にしない: {}",
        String::from_utf8_lossy(&cfg_only.stderr)
    );

    let real_call = a3_review_hook(
        |root| std::fs::write(root.join("src/lib.rs"), after).unwrap(),
        &[
            ("Cargo.toml", manifest),
            ("src/lib.rs", before),
            ("src/flags.rs", flags),
            (
                "src/consumer.rs",
                "use crate::Lang;\npub fn consume(lang: &Lang) { lang.feature(); }\n",
            ),
        ],
    );
    assert!(
        !real_call.status.success(),
        "実際の呼び出しが残る場合は blocking にする: {}",
        String::from_utf8_lossy(&real_call.stderr)
    );
}

#[test]
fn review_python_signature_reformat_preserves_real_contract_changes() {
    let before = "def run(\n    value: str = \"x  y\",\n    timeout: int = 15,\n) -> str:\n    return value\n";
    for (after, compatible) in [
        (
            "def run(value: str = \"x  y\", timeout: int = 15) -> str:\n    return value\n",
            true,
        ),
        (
            "def run( value : str = \"x  y\", # ordinary comment\n timeout : int = 15 , ) -> str:\n    return value\n",
            true,
        ),
        (
            "def run(value: str = \"x y\", timeout: int = 15) -> str:\n    return value\n",
            false,
        ),
        (
            "def run(value: str = \"x  y\", timeout: int = 16) -> str:\n    return value\n",
            false,
        ),
        (
            "def run(value: str = \"x  y\", /, timeout: int = 15) -> str:\n    return value\n",
            false,
        ),
        (
            "def run(*, value: str = \"x  y\", timeout: int = 15) -> str:\n    return value\n",
            false,
        ),
        (
            "def run(value: str = \"x  y\", timeout: int = 15) -> int:\n    return value\n",
            false,
        ),
    ] {
        let output = a3_review_hook(
            |root| std::fs::write(root.join("pkg/api.py"), after).unwrap(),
            &[
                ("pkg/__init__.py", ""),
                ("pkg/api.py", before),
                (
                    "consumer.py",
                    "from pkg.api import run\nprint(run(value=\"a\"))\n",
                ),
            ],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), compatible, "{after}\n{stderr}");
        if compatible {
            assert!(!stderr.contains("\"mod\""), "{stderr}");
            assert!(!stderr.contains("\"impacts\""), "{stderr}");
        } else {
            assert!(stderr.contains("\"mod\""), "{stderr}");
        }
    }
}

#[test]
fn review_python_optional_addition_does_not_hide_changed_literal() {
    let before = "def run(value: str = 'a  b') -> str:\n    return value\n";
    for (literal, compatible) in [("'a  b'", true), ("'a b'", false)] {
        let after = format!(
            "def run(\n value: str = {literal},\n timeout: int = 15,\n) -> str:\n    return value\n"
        );
        let output = a3_review_hook(
            |root| std::fs::write(root.join("pkg/api.py"), &after).unwrap(),
            &[
                ("pkg/__init__.py", ""),
                ("pkg/api.py", before),
                ("consumer.py", "from pkg.api import run\nprint(run())\n"),
            ],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), compatible, "{after}\n{stderr}");
        assert_eq!(stderr.contains("\"mod_compat\""), compatible, "{stderr}");
        assert_eq!(stderr.contains("\"mod\""), !compatible, "{stderr}");
    }
}

#[test]
fn review_python_root_script_move_no_api_rm() {
    // Issue 2026-06-14-python-script-move-api-rm: root-level の単体スクリプトを package へ移設
    // すると旧スクリプトの top-level helper が api.rm (blocking) で hook を止める FP。
    // script-local として api.rm から除外され hook が clean になることを検証する。
    let script = "def helper():\n    return 1\n\ndef cmd_run(cfg):\n    return helper()\n\ndef main():\n    cmd_run({})\n\nif __name__ == '__main__':\n    main()\n";
    let pyproject = "[project]\nname = \"tool\"\nversion = \"0.1.0\"\n";
    let output = a3_review_hook(
        |root| {
            // build_font.py 削除 + package 化 (untracked), cmd_run の sig 変更
            Command::new("git")
                .args(["rm", "-q", "script.py"])
                .current_dir(root)
                .status()
                .expect("git rm");
            std::fs::create_dir_all(root.join("src/pkg")).unwrap();
            std::fs::write(root.join("src/pkg/__init__.py"), "").unwrap();
            std::fs::write(
                root.join("src/pkg/__main__.py"),
                "from pkg.main import main\nmain()\n",
            )
            .unwrap();
            std::fs::write(
                root.join("src/pkg/main.py"),
                "def helper():\n    return 1\n\ndef cmd_run(ctx):\n    return helper()\n\ndef main():\n    cmd_run(object())\n",
            )
            .unwrap();
        },
        &[("script.py", script), ("pyproject.toml", pyproject)],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    // hook は blocking なし → exit 0 (clean)
    assert!(
        output.status.success(),
        "root script move は hook blocking しないべき (exit 0): {stderr}"
    );
    assert!(
        !stderr.contains("\"rm\""),
        "root script の helper は script-local で api.rm にしないべき: {stderr}"
    );
}

#[test]
fn review_python_package_module_removal_keeps_api_rm() {
    // 安全性: package module (サブディレクトリ配下) の関数削除は従来どおり api.rm として残す
    // (A3 が real api.rm を隠さない false negative 回避)。
    let output = a3_review_hook(
        |root| {
            Command::new("git")
                .args(["rm", "-q", "pkg/lib.py"])
                .current_dir(root)
                .status()
                .expect("git rm");
        },
        &[
            ("pkg/__init__.py", ""),
            ("pkg/lib.py", "def public_api(x):\n    return x + 1\n"),
            (
                "app.py",
                "from pkg.lib import public_api\nprint(public_api(1))\n",
            ),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    // api.rm は blocking → exit 1
    assert!(
        !output.status.success(),
        "package module の api.rm は hook を blocking すべき (exit 1): {stderr}"
    );
    assert!(
        stderr.contains("public_api"),
        "package module の削除は api.rm に残すべき: {stderr}"
    );
}

#[test]
fn review_python_imported_root_module_keeps_api_rm() {
    // 安全性: root-level でも他ファイルから import されているモジュールの削除は api.rm として残す。
    let output = a3_review_hook(
        |root| {
            Command::new("git")
                .args(["rm", "-q", "util.py"])
                .current_dir(root)
                .status()
                .expect("git rm");
        },
        &[
            ("util.py", "def helper(x):\n    return x * 2\n"),
            ("app.py", "import util\nprint(util.helper(3))\n"),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "import される root module の api.rm は hook を blocking すべき (exit 1): {stderr}"
    );
    assert!(
        stderr.contains("helper"),
        "import される root module の削除は api.rm に残すべき: {stderr}"
    );
}

#[test]
fn review_python_poetry_script_entry_not_excluded() {
    // 安全性 (codex 指摘): Poetry `[tool.poetry.scripts]` の entrypoint が指す root script を
    // 削除しても script-local として完全除外せず、公開 CLI 面として扱う (api.rm/rm_dead に残す)。
    let pyproject = "[tool.poetry]\nname = \"tool\"\nversion = \"0.1.0\"\n\n[tool.poetry.scripts]\nmytool = \"cli:run\"\n";
    let output = a3_review_hook(
        |root| {
            Command::new("git")
                .args(["rm", "-q", "cli.py"])
                .current_dir(root)
                .status()
                .expect("git rm");
        },
        &[
            ("cli.py", "def run():\n    print(\"hi\")\n"),
            ("pyproject.toml", pyproject),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    // Poetry entrypoint の関数は完全除外されず出力に残る (rm or rm_dead)
    assert!(
        stderr.contains("run"),
        "Poetry script entry の削除は完全除外せず出力に残すべき: {stderr}"
    );
}

#[test]
fn review_python_malformed_pyproject_scripts_fails_closed() {
    // 安全性 (codex 指摘): scripts セクションが存在するが table でない schema 不正な pyproject では
    // 解析不能として fail-closed (script-local 判定を止め、削除を完全除外しない)。
    let pyproject = "[project]\nname = \"tool\"\nscripts = \"cli:run\"\n";
    let output = a3_review_hook(
        |root| {
            Command::new("git")
                .args(["rm", "-q", "cli.py"])
                .current_dir(root)
                .status()
                .expect("git rm");
        },
        &[
            ("cli.py", "def run():\n    print(\"hi\")\n"),
            ("pyproject.toml", pyproject),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("run"),
        "schema 不正な pyproject は fail-closed で完全除外しないべき: {stderr}"
    );
}

// ---- review サブコマンドテスト ----

#[test]
fn review_on_clean_repo() {
    // クリーンな状態では変更なしの結果を返すべき
    let output = cargo_bin()
        .args(["review", "--dir", "."])
        .output()
        .expect("failed to run");
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    // review は JSON 出力を返すこと
    assert!(json.is_object(), "review は JSON オブジェクトを返すべき");
}

#[test]
fn review_xojo_only_diff_returns_empty_result() {
    // lexer-only 言語の review は cross-file 解析も dead-code も skip し、hook の
    // 汎用名ノイズを出さない。Xojo は symbols/dead-code 単体では動くが review では空結果。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    let diff = make_new_file_diff(
        "Main.xojo_code",
        "Class App\nEnd Class\n\nClass Orphan\nEnd Class\n",
    );
    let diff_path = root.join("changes.patch");
    std::fs::write(&diff_path, diff).unwrap();

    let output = cargo_bin()
        .args([
            "review",
            "--dir",
            root.to_str().unwrap(),
            "--diff-file",
            diff_path.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    assert!(
        json["impact"]["changes"].as_array().unwrap().is_empty(),
        "Xojo-only review は impact を空にするべき: {json}"
    );
    assert!(
        json["api_changes"]["added"].as_array().unwrap().is_empty()
            && json["api_changes"]["removed"]
                .as_array()
                .unwrap()
                .is_empty()
            && json["api_changes"]["modified"]
                .as_array()
                .unwrap()
                .is_empty(),
        "Xojo-only review は API 差分を空にするべき: {json}"
    );
    assert!(
        json["dead_symbols"].as_array().unwrap().is_empty(),
        "Xojo-only review は dead_symbols を返すべきでない: {json}"
    );
}

#[test]
fn review_respects_framework_laravel_preset() {
    // review が dead-code と同じ `--framework laravel` プリセットを尊重し、
    // app/Http/Controllers 等を dead_symbols から除外することを検証する。
    // 対象プロジェクトのコードは引用せず、Laravel-ish な最小フィクスチャを一次創作する。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();

    std::fs::create_dir_all(root.join("app/Http/Controllers")).unwrap();
    std::fs::create_dir_all(root.join("app/Services")).unwrap();

    let controller_src =
        "<?php\nclass SampleController {\n    public function index() { return 'x'; }\n}\n";
    let service_src =
        "<?php\nclass SampleService {\n    public function loadProfile() { return []; }\n}\n";

    std::fs::write(
        root.join("app/Http/Controllers/SampleController.php"),
        controller_src,
    )
    .unwrap();
    std::fs::write(root.join("app/Services/SampleService.php"), service_src).unwrap();

    let mut diff = String::new();
    diff.push_str(&make_new_file_diff(
        "app/Http/Controllers/SampleController.php",
        controller_src,
    ));
    diff.push_str(&make_new_file_diff(
        "app/Services/SampleService.php",
        service_src,
    ));
    let diff_path = root.join("changes.patch");
    std::fs::write(&diff_path, &diff).unwrap();

    // --framework laravel なし: Controllers/SampleController も dead に出る (回帰担保)
    let output = cargo_bin()
        .args([
            "review",
            "--dir",
            root.to_str().unwrap(),
            "--diff-file",
            diff_path.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead_without: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        dead_without.iter().any(|n| n.contains("SampleController")),
        "preset なしでは app/Http/Controllers 配下が dead_symbols に残るべき: {dead_without:?}"
    );

    // --framework laravel あり: Controllers/SampleController は除外、Services/SampleService は残る
    let output = cargo_bin()
        .args([
            "review",
            "--dir",
            root.to_str().unwrap(),
            "--diff-file",
            diff_path.to_str().unwrap(),
            "--framework",
            "laravel",
        ])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead_with: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        !dead_with.iter().any(|n| n.contains("SampleController")),
        "Laravel preset で app/Http/Controllers 配下は dead_symbols から除外されるべき: {dead_with:?}"
    );
    assert!(
        dead_with
            .iter()
            .any(|n| n.contains("SampleService") || n.contains("loadProfile")),
        "app/Services/ は Laravel preset 対象外のため dead 判定が残るべき: {dead_with:?}"
    );
}

#[test]
fn review_hook_suppresses_wip_added_dead_by_default() {
    // `review --hook` の既定: 同一 diff で新規 export されたシンボル (api.added に挙がる)
    // は WIP の純粋ヘルパー追加とみなして dead 警告から除外する
    // (Issue 2026-06-25-wip-dead-symbol-during-incremental-impl)。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    let src = "export function matchAssigneeName(input: string) {\n    return input;\n}\n";
    std::fs::write(root.join("notes.ts"), src).unwrap();
    let diff = make_new_file_diff("notes.ts", src);
    let diff_path = root.join("changes.patch");
    std::fs::write(&diff_path, diff).unwrap();

    // --hook + default (=include_wip_dead 無効): hook exit 0、stdout 無出力
    let output = cargo_bin()
        .args([
            "review",
            "--dir",
            root.to_str().unwrap(),
            "--diff-file",
            diff_path.to_str().unwrap(),
            "--hook",
        ])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "hook の dead 抑止が効いていれば stdout は空 (= blocking 無し): {}",
        String::from_utf8_lossy(&output.stdout)
    );

    // --hook --include-wip-dead: 抑止解除 ― WIP 新規追加も dead として出る。
    // hook は dead を blocking とみなし stderr に JSON を出して exit != 0 を返す
    // (= caller (Stop hook) に WIP dead を通知)。
    let output = cargo_bin()
        .args([
            "review",
            "--dir",
            root.to_str().unwrap(),
            "--diff-file",
            diff_path.to_str().unwrap(),
            "--hook",
            "--include-wip-dead",
        ])
        .output()
        .expect("failed to run");
    assert!(
        !output.status.success(),
        "--include-wip-dead で WIP dead が残れば hook は blocking 検出として exit != 0 を返す"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("matchAssigneeName") && stderr.contains("\"dead\""),
        "--include-wip-dead で抑止を外せば dead が hook の blocking 出力 (stderr) に現れる: {stderr}"
    );
}

#[test]
fn review_without_hook_keeps_wip_added_dead() {
    // `review` 単体 (非 hook): WIP dead 抑止は適用しない。レビュアーが api.added と
    // dead の両者を見て総合判断するため、自動抑止は --hook 経路に限定する設計。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    let src = "export function matchAssigneeName(input: string) {\n    return input;\n}\n";
    std::fs::write(root.join("notes.ts"), src).unwrap();
    let diff = make_new_file_diff("notes.ts", src);
    let diff_path = root.join("changes.patch");
    std::fs::write(&diff_path, diff).unwrap();

    let output = cargo_bin()
        .args([
            "review",
            "--dir",
            root.to_str().unwrap(),
            "--diff-file",
            diff_path.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let dead: Vec<String> = json["dead_symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        dead.iter().any(|n| n == "matchAssigneeName"),
        "非 hook の通常 review は WIP dead を抑止せず従来通り全 dead を返す: {dead:?}"
    );
}

#[test]
fn review_framework_unknown_errors() {
    // 未知の framework 値は cmd_dead_code と同じエラー形式で拒否されること。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("dummy.patch"),
        "diff --git a/dummy.php b/dummy.php\nnew file mode 100644\n--- /dev/null\n+++ b/dummy.php\n@@ -0,0 +1,1 @@\n+<?php\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args([
            "review",
            "--dir",
            root.to_str().unwrap(),
            "--diff-file",
            root.join("dummy.patch").to_str().unwrap(),
            "--framework",
            "djangular",
        ])
        .output()
        .expect("failed to run");
    assert!(
        !output.status.success(),
        "未知の framework 名はエラー (exit != 0)"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.contains("Unknown framework preset") || combined.contains("INVALID_REQUEST"),
        "エラーメッセージに framework 未対応が示される: {combined}"
    );
}

/// GitLab issue #24 (codex 指摘 1): review --git の API 変更検出 (`api_changes.added`)
/// でも Flyway migration クラスとそのメソッドは出さない。dead-code 経路と整合し、Stop
/// hook が migration 追加のたびに blocking 化しないようにする。
#[test]
fn review_excludes_flyway_java_migration_from_api_added() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("db/migration")).unwrap();
    let migration_src = "package db.migration;\n\
                         import org.flywaydb.core.api.migration.BaseJavaMigration;\n\
                         import org.flywaydb.core.api.migration.Context;\n\
                         public class V1__Init extends BaseJavaMigration {\n\
                             public void migrate(Context context) throws Exception {}\n\
                         }\n";
    std::fs::write(root.join("db/migration/V1__Init.java"), migration_src).unwrap();
    let diff = make_new_file_diff("db/migration/V1__Init.java", migration_src);
    let diff_path = root.join("changes.patch");
    std::fs::write(&diff_path, diff).unwrap();

    let output = cargo_bin()
        .args([
            "review",
            "--dir",
            root.to_str().unwrap(),
            "--diff-file",
            diff_path.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let added_names: Vec<String> = json["api_changes"]["added"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        !added_names.iter().any(|n| n.contains("V1__Init")),
        "Flyway migration クラスとそのメソッドは API 変更検出にも出さない: {added_names:?}"
    );
}

/// ローカル Issue 2026-06-04-api-rm-false-positive-on-reexport の回帰テスト:
/// ローカル定義を re-export (`export { foo } from "..."`) に置き換えても、利用者から
/// 見た export 面は維持されるため api.rm に出さない。move (同一 diff 内の add) でない
/// 純粋な forwarding でも抑制されることを確認する (b.ts を作らないため reconcile_with_moves
/// では相殺されず、re-export 抑制ロジックが独立して効くことを保証)。
#[test]
fn api_rm_suppressed_for_ts_named_reexport() {
    use std::process::Command;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path();
    let path_str = path.to_str().expect("utf-8");

    let git = |args: &[&str]| {
        let ok = Command::new("git")
            .args(args)
            .current_dir(path)
            .status()
            .expect("git")
            .success();
        assert!(ok, "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.com"]);
    git(&["config", "user.name", "t"]);
    std::fs::write(
        path.join("a.ts"),
        "export function foo() {}\nexport function bar() {}\n",
    )
    .unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "base"]);
    // foo を外部モジュールからの re-export に置換 (b.ts を作らない = move でない)。bar は不変。
    std::fs::write(
        path.join("a.ts"),
        "export { foo } from \"./vendor\";\nexport function bar() {}\n",
    )
    .unwrap();
    git(&["add", "-A"]);

    let output = cargo_bin()
        .args(["review", "--dir", path_str, "--git"])
        .output()
        .expect("run review");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("valid JSON");
    let api_rm: Vec<&str> = json["api"]["rm"]
        .as_array()
        .map(|a| a.iter().filter_map(|s| s["n"].as_str()).collect())
        .unwrap_or_default();
    assert!(
        !api_rm.contains(&"foo"),
        "foo は re-export で forwarding されており api.rm に出すべきでない: api.rm={api_rm:?}"
    );
}

/// ローカル Issue 2026-08-05-moved-name-only-match-and-path-mismatch (パターン B) の回帰テスト:
/// `--dir` がリポジトリルートのサブディレクトリ (2 プロジェクト構成の backend 側など) のとき、
/// `api.moved` の `from` (削除側 = git diff 由来) と `to` (追加側 = 未追跡合成由来) が
/// 別々の基準ディレクトリになり、`to` がリポジトリルートから見て実在しないパスになっていた。
///
/// 不変条件: 同一レコードの `from` / `to` は同じ基準 (`--dir` 相対) で、いずれも `--dir` 配下に
/// 実在すること (`to` は移動先なので working tree に、`from` は base 側に存在する)。
#[test]
fn moved_paths_share_workspace_basis_from_subdirectory() {
    use std::process::Command;
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    // ルート直下にも src/ を持つ 2 プロジェクト構成 (frontend + backend/)。
    let app = root.join("backend");
    std::fs::create_dir_all(app.join("src/old_mod")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();

    let git = |args: &[&str]| {
        let ok = Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .expect("git")
            .success();
        assert!(ok, "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.com"]);
    git(&["config", "user.name", "t"]);
    std::fs::write(root.join("src/frontend.ts"), "export const ui = 1;\n").unwrap();
    std::fs::write(
        app.join("Cargo.toml"),
        "[package]\nname = \"backend\"\n\n[lib]\nname = \"backend\"\npath = \"src/lib.rs\"\n",
    )
    .unwrap();
    std::fs::write(app.join("src/lib.rs"), "pub mod old_mod;\n").unwrap();
    std::fs::write(app.join("src/old_mod/mod.rs"), "pub mod cache;\n").unwrap();
    std::fs::write(
        app.join("src/old_mod/cache.rs"),
        "pub const DEFAULT_TTL_SECS: u64 = 30;\n\npub fn ttl_for(n: u64) -> u64 {\n    n * DEFAULT_TTL_SECS\n}\n",
    )
    .unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "base"]);

    // 旧モジュールを削除し、同名・同シグネチャのシンボルを持つ新モジュールを未追跡で追加する。
    // 新側にだけ `extra_helper` を足して exported symbol 集合をずらすのは、集合が完全一致すると
    // `pair_untracked_renames` が high-confidence rename として先に相殺してしまい
    // `reconcile_with_moves` (= 本テストの対象) まで届かないため。
    std::fs::remove_dir_all(app.join("src/old_mod")).unwrap();
    std::fs::create_dir_all(app.join("src/new_mod")).unwrap();
    std::fs::write(app.join("src/new_mod/mod.rs"), "pub mod store;\n").unwrap();
    std::fs::write(
        app.join("src/new_mod/store.rs"),
        "pub const DEFAULT_TTL_SECS: u64 = 30;\n\npub fn ttl_for(n: u64) -> u64 {\n    n * DEFAULT_TTL_SECS\n}\n\npub fn extra_helper() -> bool {\n    true\n}\n",
    )
    .unwrap();
    std::fs::write(app.join("src/lib.rs"), "pub mod new_mod;\n").unwrap();

    let app_str = app.to_str().expect("utf-8");
    let output = cargo_bin()
        .args(["review", "--dir", app_str, "--git"])
        .output()
        .expect("run review");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("valid JSON");
    let moved = json["api_changes"]["moved"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !moved.is_empty(),
        "同名・同シグネチャのモジュール移動は moved として検出されるべき: {json}"
    );
    for m in &moved {
        let from = m["from"].as_str().expect("from");
        let to = m["to"].as_str().expect("to");
        // 同一基準であること = どちらも --dir 配下の相対パスとして解決できること。
        assert!(
            !from.starts_with("backend/") && !to.starts_with("backend/"),
            "from/to は --dir 相対であるべき (リポジトリルート相対が混ざっている): from={from} to={to}"
        );
        assert!(
            app.join(to).exists(),
            "to は --dir 基準で実在するパスであるべき: to={to}"
        );
        assert!(
            from == "src/old_mod/cache.rs" && to == "src/new_mod/store.rs",
            "from/to は移動元・移動先を指すべき: from={from} to={to}"
        );
    }
    let moved_names: Vec<&str> = moved.iter().filter_map(|m| m["name"].as_str()).collect();
    assert!(
        moved_names.contains(&"DEFAULT_TTL_SECS") && moved_names.contains(&"ttl_for"),
        "同名・同シグネチャのシンボルは moved に集約されるべき: {moved_names:?}"
    );
    // ワークスペース外 (リポジトリルート直下の frontend) は解析対象に含めない。
    assert!(
        !output.stdout.windows(8).any(|w| w == b"frontend"),
        "--dir 配下外のファイルは出力に現れないべき: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

/// ローカル Issue 2026-06-30-teamspirit-message-map-api-triage の回帰テスト:
/// ローカル型定義を別ファイルへ移動し、元ファイルには from 句なしの
/// `import type { X } ...; export type { X };` を残すリファクタでも、利用者から見た
/// export 面 (import path から取れる名前) は維持されるため api.rm に出さない。
/// 新定義は `keyof MessageMap` で旧定義 (union literal) と signature が異なるため
/// reconcile_with_moves (name+kind+signature 一致) では相殺されず、from 句なし
/// export clause の抑制ロジックが独立して効くことを保証する。
#[test]
fn api_rm_suppressed_for_ts_from_less_type_reexport() {
    use std::process::Command;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path();
    let path_str = path.to_str().expect("utf-8");

    let git = |args: &[&str]| {
        let ok = Command::new("git")
            .args(args)
            .current_dir(path)
            .status()
            .expect("git")
            .success();
        assert!(ok, "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.com"]);
    git(&["config", "user.name", "t"]);
    std::fs::write(
        path.join("messaging.ts"),
        "export type MessageName = \"openTab\" | \"checkTabUrl\";\n\
export function send(name: MessageName) {}\n",
    )
    .unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "base"]);
    // 定義を messages.ts へ移動 (keyof 派生に変更 = 旧 signature と不一致で move 相殺不可)。
    // messaging.ts は import + from 句なし re-export で同名を公開し続ける。
    std::fs::write(
        path.join("messages.ts"),
        "export interface MessageMap {\n\
\topenTab: { body: string };\n\
\tcheckTabUrl: { body: undefined };\n\
}\n\
export type MessageName = keyof MessageMap;\n",
    )
    .unwrap();
    std::fs::write(
        path.join("messaging.ts"),
        "import type { MessageName } from \"./messages\";\n\
\n\
export type { MessageName };\n\
\n\
export function send(name: MessageName) {}\n",
    )
    .unwrap();
    git(&["add", "-A"]);

    let output = cargo_bin()
        .args(["review", "--dir", path_str, "--git"])
        .output()
        .expect("run review");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("valid JSON");
    let api_rm: Vec<&str> = json["api"]["rm"]
        .as_array()
        .map(|a| a.iter().filter_map(|s| s["n"].as_str()).collect())
        .unwrap_or_default();
    assert!(
        !api_rm.contains(&"MessageName"),
        "MessageName は from 句なし export clause で公開が継続しており api.rm に出すべきでない: api.rm={api_rm:?}"
    );
}

#[test]
fn api_changes_rust_module_reexport_detects_modified_signature() {
    // Issue 2026-07-10-rust-module-reexport-api-suppression:
    // private module 内の pub mod を `pub use internal::wifi as wifi_api;` で
    // 再エクスポートしている (valid な) 構成で、公開 pub fn のシグネチャ変更が
    // api.modified (blocking) に出る。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/internal")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"reexport-test\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"src/lib.rs\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "mod internal;\npub use internal::wifi as wifi_api;\n",
    )
    .unwrap();
    std::fs::write(root.join("src/internal.rs"), "pub mod wifi;\n").unwrap();
    std::fs::write(
        root.join("src/internal/wifi.rs"),
        "pub fn found() -> bool {\n    true\n}\n",
    )
    .unwrap();

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .expect("failed to run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "astro-sight@example.com"]);
    git(&["config", "user.name", "astro-sight"]);
    git(&["add", "."]);
    git(&["commit", "-m", "initial", "-q"]);

    std::fs::write(
        root.join("src/internal/wifi.rs"),
        "pub fn found(strict: bool) -> bool {\n    strict\n}\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["review", "--dir", root.to_str().unwrap(), "--git"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let modified: Vec<&str> = json["api_changes"]["modified"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(
        modified.contains(&"found"),
        "module 再エクスポート経由の公開 API シグネチャ変更は api.modified に出るべき: {json}"
    );
}

#[test]
fn api_changes_rust_file_style_module_hierarchy_reexport_detected() {
    // file-style module (`internal.rs`) 内の `pub mod api;` は `internal/api.rs` に
    // 解決される (Rust 2018+)。この階層 (`internal/api.rs` 内の `pub mod v1;` →
    // `internal/api/v1.rs`) を経由した公開 API の変更も検出する
    // (子 module 解決を parent dir 固定にしていた旧実装は取りこぼす)。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/internal/api")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"hier-test\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"src/lib.rs\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "mod internal;\npub use internal::api;\n",
    )
    .unwrap();
    std::fs::write(root.join("src/internal.rs"), "pub mod api;\n").unwrap();
    std::fs::write(root.join("src/internal/api.rs"), "pub mod v1;\n").unwrap();
    std::fs::write(
        root.join("src/internal/api/v1.rs"),
        "pub fn f() -> bool {\n    true\n}\n",
    )
    .unwrap();

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .expect("failed to run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "astro-sight@example.com"]);
    git(&["config", "user.name", "astro-sight"]);
    git(&["add", "."]);
    git(&["commit", "-m", "initial", "-q"]);

    std::fs::write(
        root.join("src/internal/api/v1.rs"),
        "pub fn f(strict: bool) -> bool {\n    strict\n}\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["review", "--dir", root.to_str().unwrap(), "--git"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let modified: Vec<&str> = json["api_changes"]["modified"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(
        modified.contains(&"f"),
        "file-style module 階層経由の公開 API 変更も api.modified に出るべき: {json}"
    );
}

#[test]
fn api_changes_rust_private_module_reexport_is_not_public_surface() {
    // `mod wifi;` (private) を `pub use self::wifi as api;` する構成は rustc では
    // E0365 で無効。API 面として扱わない (親の pub_children 条件で弾く)。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"e0365-test\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"src/lib.rs\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "mod wifi;\npub use self::wifi as wifi_api;\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/wifi.rs"),
        "pub fn found() -> bool {\n    true\n}\n",
    )
    .unwrap();

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .expect("failed to run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "astro-sight@example.com"]);
    git(&["config", "user.name", "astro-sight"]);
    git(&["add", "."]);
    git(&["commit", "-m", "initial", "-q"]);

    std::fs::write(
        root.join("src/wifi.rs"),
        "pub fn found(strict: bool) -> bool {\n    strict\n}\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["review", "--dir", root.to_str().unwrap(), "--git"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let modified = json["api_changes"]["modified"].as_array().unwrap();
    assert!(
        modified.is_empty(),
        "E0365 相当の private module 再エクスポートは公開 API 面にしない: {json}"
    );
}

#[test]
fn api_changes_rust_private_module_without_reexport_stays_suppressed() {
    // 対照: 再エクスポートの無い private module の pub fn は API 面でない (回帰確認)。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"noexport-test\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"src/lib.rs\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "mod hidden;\npub fn public_entry() {}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/hidden.rs"),
        "pub fn secret() -> bool {\n    true\n}\n",
    )
    .unwrap();

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .expect("failed to run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "astro-sight@example.com"]);
    git(&["config", "user.name", "astro-sight"]);
    git(&["add", "."]);
    git(&["commit", "-m", "initial", "-q"]);

    std::fs::write(
        root.join("src/hidden.rs"),
        "pub fn secret(strict: bool) -> bool {\n    strict\n}\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["review", "--dir", root.to_str().unwrap(), "--git"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let modified = json["api_changes"]["modified"].as_array().unwrap();
    assert!(
        modified.is_empty(),
        "再エクスポートの無い private module の pub fn は api.modified に出ない: {json}"
    );
}

#[test]
fn api_changes_rust_inline_module_hierarchy_reexport_detected() {
    // codex 再レビュー指摘 (重大2): inline module 配下の外部 mod 宣言
    // (`mod internal { pub mod api; }` の api) は `internal/api.rs` に解決される。
    // 基準 dir を inline 階層に追随させないと `api.rs` を誤探索し、
    // その先の公開階層の破壊的 API 変更を取りこぼす。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/internal")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"inlinemod-test\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"src/lib.rs\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "mod internal {\n    pub mod api;\n}\npub use internal::api;\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/internal/api.rs"),
        "pub fn f() -> bool {\n    true\n}\n",
    )
    .unwrap();

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .expect("failed to run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "astro-sight@example.com"]);
    git(&["config", "user.name", "astro-sight"]);
    git(&["add", "."]);
    git(&["commit", "-m", "initial", "-q"]);

    std::fs::write(
        root.join("src/internal/api.rs"),
        "pub fn f(strict: bool) -> bool {\n    strict\n}\n",
    )
    .unwrap();

    let output = cargo_bin()
        .args(["review", "--dir", root.to_str().unwrap(), "--git"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let modified: Vec<&str> = json["api_changes"]["modified"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(
        modified.contains(&"f"),
        "inline module 配下の外部 mod 経由の公開 API 変更も api.modified に出るべき: {json}"
    );
}

#[test]
fn review_hook_ts_shadowed_local_fn_closed_in_diff_exits_zero() {
    // Issue 2026-07-12-api-mod-same-diff-informational の E2E:
    // export 関数のシグネチャ変更 + 対象 caller (複数行呼び出しの引数内のみ変更) 追随済み +
    // 別ファイルに同名ローカル関数、の構成で Stop hook が exit 0 (informational) になる。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/lib")).unwrap();
    std::fs::write(
        root.join("src/lib/capture.ts"),
        "export function startRecording(options: {\n    fps: number;\n    audio: boolean;\n}): string {\n    return `rec:${options.fps}`;\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/tap.ts"),
        "function startRecording(p: number): number {\n    return p * 2;\n}\nwindow.addEventListener(\"message\", () => {\n    const res = startRecording(1);\n    console.log(res);\n});\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/content.ts"),
        "import { startRecording } from \"./lib/capture\";\n\nexport function onStart() {\n    return startRecording({\n        fps: 30,\n        audio: true,\n    });\n}\n",
    )
    .unwrap();

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .expect("failed to run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "astro-sight@example.com"]);
    git(&["config", "user.name", "astro-sight"]);
    git(&["add", "."]);
    git(&["commit", "-m", "initial", "-q"]);

    std::fs::write(
        root.join("src/lib/capture.ts"),
        "export function startRecording(options: {\n    fps: number;\n    audio: boolean;\n    cursor: boolean;\n}): string {\n    return `rec:${options.fps}:${options.cursor}`;\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/content.ts"),
        "import { startRecording } from \"./lib/capture\";\n\nexport function onStart() {\n    return startRecording({\n        fps: 30,\n        audio: true,\n        cursor: true,\n    });\n}\n",
    )
    .unwrap();

    // JSON 出力でバケットを確認
    let output = cargo_bin()
        .args(["review", "--dir", root.to_str().unwrap(), "--git"])
        .output()
        .expect("failed to run");
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("invalid JSON");
    let closed: Vec<&str> = json["api_changes"]["modified_closed_in_diff"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(
        closed.contains(&"startRecording"),
        "closed-in-diff に降格されるべき: {json}"
    );

    // hook は informational のみなので exit 0
    let hook = cargo_bin()
        .args(["review", "--dir", root.to_str().unwrap(), "--git", "--hook"])
        .output()
        .expect("failed to run");
    assert!(
        hook.status.success(),
        "closed-in-diff のみの diff は hook exit 0: stderr={}",
        String::from_utf8_lossy(&hook.stderr)
    );
}

#[test]
fn review_hook_ts_shadowed_local_fn_unupdated_caller_exits_nonzero() {
    // 対照: 同名ローカル関数があっても、対象 caller が未更新 (diff 外) なら blocking (exit 1)。
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/lib")).unwrap();
    std::fs::write(
        root.join("src/lib/capture.ts"),
        "export function startRecording(options: {\n    fps: number;\n}): string {\n    return `rec:${options.fps}`;\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/tap.ts"),
        "function startRecording(p: number): number {\n    return p * 2;\n}\nwindow.addEventListener(\"message\", () => {\n    const res = startRecording(1);\n    console.log(res);\n});\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/content.ts"),
        "import { startRecording } from \"./lib/capture\";\n\nexport function onStart() {\n    return startRecording({ fps: 30 });\n}\n",
    )
    .unwrap();

    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .expect("failed to run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "astro-sight@example.com"]);
    git(&["config", "user.name", "astro-sight"]);
    git(&["add", "."]);
    git(&["commit", "-m", "initial", "-q"]);

    std::fs::write(
        root.join("src/lib/capture.ts"),
        "export function startRecording(options: {\n    fps: number;\n    cursor: boolean;\n}): string {\n    return `rec:${options.fps}:${options.cursor}`;\n}\n",
    )
    .unwrap();

    let hook = cargo_bin()
        .args(["review", "--dir", root.to_str().unwrap(), "--git", "--hook"])
        .output()
        .expect("failed to run");
    assert!(
        !hook.status.success(),
        "対象 caller 未更新なら blocking (exit 1) のまま"
    );
}

/// Issue 2026-08-18-cochange-lockfile-without-new-import: 依存追加を繰り返した履歴を持つ
/// リポジトリで、import を 1 行も増減させない本体変更に対して manifest / lock の共変更を
/// 要求しないことを CLI 全体 (通常 JSON 出力) で固定する。
///
/// 修正前は `uv.lock` が engine の候補除外 glob に無く (Cargo.lock 等だけが列挙されていた)、
/// `pyproject.toml` も条件付き相関のまま出ていたため、confidence 100% の警告 2 件が出ていた。
#[test]
fn review_cochange_omits_dependency_manifest_without_import_change() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?} failed");
    };
    let manifest_of = |deps: &str| format!("[project]\nname = \"demo\"\ndependencies = [{deps}]\n");
    let lock_of = |n: usize| format!("# lock revision {n}\n");
    let app_of = |imports: &str, body: &str| format!("{imports}\n\ndef run():\n{body}\n");
    let helper_of = |n: usize| format!("def helper():\n    return {n}\n");

    let write = |rel: &str, content: &str| {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, content).unwrap();
    };

    write("pyproject.toml", &manifest_of(""));
    write("uv.lock", &lock_of(0));
    write("pkg/app.py", &app_of("", "    return 1"));
    write("pkg/helper.py", &helper_of(0));
    git(&["init", "-q"]);
    git(&["config", "user.email", "a@b.c"]);
    git(&["config", "user.name", "t"]);
    git(&["add", "."]);
    git(&["commit", "-m", "init", "-q"]);

    // 依存追加を 3 回。manifest / lock / app / helper が毎回一緒に変わる履歴を作る。
    let deps = [
        "\"alpha\"",
        "\"alpha\", \"beta\"",
        "\"alpha\", \"beta\", \"gamma\"",
    ];
    let imports = [
        "import alpha",
        "import alpha\nimport beta",
        "import alpha\nimport beta\nimport gamma",
    ];
    for i in 0..3 {
        write("pyproject.toml", &manifest_of(deps[i]));
        write("uv.lock", &lock_of(i + 1));
        write("pkg/app.py", &app_of(imports[i], "    return 1"));
        write("pkg/helper.py", &helper_of(i + 1));
        git(&["add", "."]);
        git(&["commit", "-m", &format!("feat: dep {i}"), "-q"]);
    }

    // 未コミット: app.py の関数本体だけ変更 (import 行の増減なし)。
    write(
        "pkg/app.py",
        &app_of(
            imports[2],
            "    total = 0\n    for i in range(10):\n        total += i\n    return total",
        ),
    );

    let output = cargo_bin()
        .args(["review", "--dir", root.to_str().unwrap(), "--git"])
        .output()
        .expect("run review");
    assert!(output.status.success(), "review should exit 0");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).expect("review JSON");
    let missing = json["missing_cochanges"]
        .as_array()
        .expect("missing_cochanges array");
    let files: Vec<&str> = missing
        .iter()
        .map(|m| m["file"].as_str().unwrap_or_default())
        .collect();
    assert!(
        !files.contains(&"pyproject.toml"),
        "import 増減の無い本体変更で pyproject.toml を要求してはならない。got: {files:?}"
    );
    assert!(
        !files.contains(&"uv.lock"),
        "import 増減の無い本体変更で uv.lock を要求してはならない。got: {files:?}"
    );
    // 対照: ソース同士の共変更は引き続き出る (除外が広すぎないことの確認)
    assert!(
        files.contains(&"pkg/helper.py"),
        "ソース同士の共変更は検出されるべき。got: {files:?}"
    );
}

/// `review --git --hook` が打ち切り (truncations) を申告すること。
///
/// 未追跡の巨大ファイルは合成 diff に取り込まれない (`MAX_UNTRACKED_FILE_LINES` 超過)。
/// その結果 diff が空になり `emit_review_short_circuit` へ落ちるが、旧実装は
/// `if hook { return Ok(()); }` で truncations ごと捨てていた。**doc コメントの目的と
/// 正反対**で、同じ入力に対し `impact --hook` は `note:` 行で申告するので非対称でもあった。
/// truncation 機能が防ぐはずだった「全部見た」と読める沈黙が hook 経路で再現していた。
///
/// 既存の単体テストは `build_review_hook_json` を直接叩くため `cmd_review` の短絡に
/// 到達せず、この乖離を検出できていなかった。
#[test]
fn review_git_hook_reports_truncations_on_empty_diff() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write("seed.ts", "export const seed = 1;\n");
    repo.commit_all("init");

    // 未追跡かつ行数上限 (5,000) 超過 → 合成 diff から除外され truncation が立つ。
    // 他に変更が無いので diff は空になり、短絡経路へ落ちる。
    let huge: String = (0..5_001)
        .map(|i| format!("export const generated{i} = {i};\n"))
        .collect();
    repo.write("generated.ts", huge);

    let output = cargo_bin()
        .args(["review", "--dir"])
        .arg(repo.root())
        .args(["--git", "--hook"])
        .output()
        .expect("failed to run review --git --hook");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "打ち切りの申告は informational なので exit 0 のままであること: {stderr}"
    );
    assert!(
        output.stdout.is_empty(),
        "--hook は stdout を使わない: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains("\"trunc\""),
        "解析対象から外したファイルを hook 出力で申告すること: {stderr}"
    );
    assert!(
        stderr.contains("untracked_file_too_large"),
        "打ち切り理由を添えること: {stderr}"
    );
    assert!(
        stderr.contains("generated.ts"),
        "打ち切ったファイル名を添えること: {stderr}"
    );
    // 対照: 打ち切りは blocking な検出ではないので api / dead は出ない。
    assert!(
        !stderr.contains("\"dead\"") && !stderr.contains("\"api\""),
        "打ち切りの申告だけで blocking 検出を作らないこと: {stderr}"
    );
}

/// 対照: 打ち切りが無い空 diff では `--hook` は従来どおり完全 silent。
///
/// `trunc` を出すようにした副作用で、git 管理外や「変更なし」のたびに hook が
/// 出力してしまう退行を防ぐ。
#[test]
fn review_git_hook_stays_silent_without_truncations() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write("seed.ts", "export const seed = 1;\n");
    repo.commit_all("init");

    let output = cargo_bin()
        .args(["review", "--dir"])
        .arg(repo.root())
        .args(["--git", "--hook"])
        .output()
        .expect("failed to run review --git --hook");

    assert!(output.status.success());
    assert!(
        output.stdout.is_empty() && output.stderr.is_empty(),
        "打ち切りが無ければ完全 silent: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Issue 2026-08-19-snapshot-directional-cochange: snapshot の期待値だけを更新した差分に対して
/// 生成元テストの変更を要求しないことを CLI 全体 (通常 JSON 出力) で固定する。
///
/// snapshot は被テスト対象の出力が変わったときにも更新されるので、テストと snapshot の履歴相関は
/// 双方向ではない。テストを変えたら snapshot も更新するが、逆は成り立たない。
///
/// 対照を同じ履歴に内蔵する — 実装ファイルは候補に残ること (抑制が広すぎない)、
/// `--include-generated` では従来どおり出ること (解除手段がある) を同時に確認する。
#[test]
fn review_cochange_omits_source_test_for_snapshot_only_update() {
    let repo = TestRepo::new();
    repo.init_git();

    const SNAPSHOT_HEADER: &str = "// Vitest Snapshot v1, https://vitest.dev/guide/snapshot.html";
    let widget_of = |n: usize| format!("export function Widget() {{\n  return {n};\n}}\n");
    let test_of = |n: usize| {
        format!("test('widget {n}', () => {{\n  expect(Widget()).toMatchSnapshot();\n}});\n")
    };
    let snap_of = |n: usize| format!("{SNAPSHOT_HEADER}\n\nexports[`widget {n} 1`] = `{n}`;\n");

    repo.create_dir_all("ui");
    repo.create_dir_all("tests/__snapshots__");

    // 実装・テスト・snapshot が毎回一緒に変わる履歴。
    for i in 0..4 {
        repo.write("ui/widget.tsx", widget_of(i));
        repo.write("tests/widget.test.tsx", test_of(i));
        repo.write("tests/__snapshots__/widget.test.tsx.snap", snap_of(i));
        repo.commit_all(&format!("feat: widget {i}"));
    }

    // 未コミット: snapshot の期待値だけを更新する。
    repo.write("tests/__snapshots__/widget.test.tsx.snap", snap_of(99));

    let root = repo.root().to_str().expect("utf-8 path").to_string();
    let files_from = |extra: &[&str]| -> Vec<String> {
        let mut args = vec!["review", "--dir", root.as_str(), "--git"];
        args.extend_from_slice(extra);
        let output = cargo_bin().args(&args).output().expect("run review");
        assert!(output.status.success(), "review should exit 0");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let json: serde_json::Value = serde_json::from_str(stdout.trim()).expect("review JSON");
        json["missing_cochanges"]
            .as_array()
            .expect("missing_cochanges array")
            .iter()
            .map(|m| m["file"].as_str().unwrap_or_default().to_string())
            .collect()
    };

    let files = files_from(&[]);
    assert!(
        !files.iter().any(|f| f == "tests/widget.test.tsx"),
        "snapshot の更新だけで生成元テストの変更を要求してはならない。got: {files:?}"
    );
    // 対照: 同じ起点でも実装ファイルは候補に残る (抑制が広すぎないことの確認)
    assert!(
        files.iter().any(|f| f == "ui/widget.tsx"),
        "実装ファイルとの共変更は引き続き検出されるべき。got: {files:?}"
    );

    // 対照: 明示的な解除では従来どおり生成元テストも出る
    let inclusive = files_from(&["--include-generated"]);
    assert!(
        inclusive.iter().any(|f| f == "tests/widget.test.tsx"),
        "--include-generated では方向付けを無効化する。got: {inclusive:?}"
    );
}

/// 対応言語でないファイルへの `git mv` (`api.ts` → `api.ts.bak`) は、`review --git --hook` で
/// 旧 API の削除として blocking に報告する。
///
/// 内容同一の rename は hunk を持たないため `parse_unified_diff` に現れず、旧実装は API 差分に
/// 何も渡らないまま exit 0 で通っていた (同じファイルを `git rm` すれば api.rm で止まる)。
/// 対応言語への `git mv` は従来どおり何も報告しない (対照)。
#[test]
fn review_git_hook_reports_rename_to_unsupported_extension_as_removal() {
    let run = |target: &str| {
        let repo = TestRepo::new();
        repo.init_git();
        repo.create_dir_all("src");
        repo.write(
            "src/api.ts",
            "export function fetchUser(id: string): string {\n  return id;\n}\n",
        );
        repo.write(
            "src/app.ts",
            "import { fetchUser } from \"./api\";\n\nexport function main(): string {\n  return fetchUser(\"1\");\n}\n",
        );
        repo.commit_all("init");
        repo.git(["mv", "src/api.ts", target]);
        if target.ends_with(".ts") {
            repo.write(
                "src/app.ts",
                "import { fetchUser } from \"./client\";\n\nexport function main(): string {\n  return fetchUser(\"1\");\n}\n",
            );
        }
        cargo_bin()
            .args(["review", "--dir"])
            .arg(repo.root())
            .args(["--git", "--hook"])
            .output()
            .expect("failed to run review --git --hook")
    };

    let output = run("src/api.ts.bak");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "blocking にすべき: {stderr}");
    assert!(
        stderr.contains(r#""rm":[{"f":"src/api.ts","n":"fetchUser","stale_imports":"#),
        "旧ファイルの API 削除を報告すべき: {stderr}"
    );

    // 対照: 対応言語への rename は、import も直してあれば、内容が同じなら API を変えない。
    let output = run("src/client.ts");
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "対応言語への rename では何も報告しない: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// zsh の代替解析で宣言を失っても、削除の断定と解析範囲の申告を混同しない。
#[test]
fn zsh_parse_errors_are_visible_in_review_refs_and_diagnostics() {
    let repo = TestRepo::new();
    repo.init_git();
    let before = include_str!("../fixtures/bash_parse_recovery/before.zsh");
    let after = include_str!("../fixtures/bash_parse_recovery/after.zsh");
    repo.write("sample.zsh", before);
    repo.write(
        "consumer.zsh",
        "source ./sample.zsh\ncheck_revision 9.5\nload_record\ngone\n",
    );
    repo.commit_all("base");
    repo.write("sample.zsh", after);

    let review = repo.run_json("review", &["--git"]);
    assert_eq!(review["api_changes"]["removed"], serde_json::json!([]));
    assert_eq!(
        review["api_changes"]["uncertain_removals"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(review["truncations"][0]["reason"], "parse_error_region");
    assert!(
        review["truncations"][0]["message"]
            .as_str()
            .unwrap()
            .contains("zsh parsed with Bash grammar")
    );
    let hook = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );
    let hook: serde_json::Value = serde_json::from_slice(&hook.stderr).unwrap();
    assert_eq!(hook["api"]["rm_unverified"].as_array().unwrap().len(), 2);
    assert!(hook["api"].get("rm").is_none() && hook["api"].get("rm_dead").is_none());
    assert_eq!(hook["trunc"][0]["r"], "parse_error_region");

    let refs = repo.run_json(
        "refs",
        &[
            "--name",
            "load_record",
            "--max-results",
            "unlimited",
            "--token-budget",
            "unlimited",
        ],
    );
    let refs = refs["refs"].as_array().unwrap();
    assert!(
        refs.iter()
            .any(|r| r["path"] == "sample.zsh" && r["kind"] == "unknown")
    );
    assert!(
        refs.iter()
            .any(|r| r["path"] == "consumer.zsh" && r["kind"] == "ref")
    );
    // 打ち切り集計にも unknown が残る。
    let limited = repo.run_json("refs", &["--name", "load_record", "--max-results", "1"]);
    assert_eq!(limited["result_summary"]["by_kind"]["unknown"], 1);
    for command in ["symbols", "ast"] {
        for file in ["sample.zsh", "runner"] {
            repo.write(file, after);
            let result = cargo_bin()
                .args([command, "--path"])
                .arg(repo.path(file))
                .output()
                .unwrap();
            assert!(result.status.success());
            let result: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
            assert!(
                result["diagnostics"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|d| d["message"]
                        .as_str()
                        .unwrap()
                        .contains("zsh parsed with Bash grammar")),
                "{result}"
            );
        }
    }
    repo.remove_file("runner");
    // ERROR と同居する実削除は hook を引き続き失敗させる。
    repo.write("sample.zsh", format!("{before}function gone() {{ :; }}\n"));
    repo.commit_all("add removable function");
    repo.write("sample.zsh", after);
    let hook = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    assert_eq!(hook.status.code(), Some(1));
    let hook: serde_json::Value = serde_json::from_slice(&hook.stderr).unwrap();
    assert!(
        hook["api"]["rm"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["n"] == "gone"),
        "{hook}"
    );
}

/// 解析エラー内の別スコープに同名ヘッダが残っていても、実削除は exit 1 を維持する。
#[test]
fn zsh_parse_errors_keep_real_deletions_blocking_with_nested_lookalikes() {
    let after = include_str!("../fixtures/bash_parse_recovery/after.zsh");
    for opener in [
        "x=$(\n",
        "cat <(\n",
        "cat >(\n",
        "outer() {\n",
        "(\n",
        "$((\n",
        "((\n",
        "[[\n",
        "x=$[\n",
        "echo $'\n",
    ] {
        let source = format!("{opener}{}", after.replace("load_record", "gone"));
        let hook = a3_review_hook(
            |root| std::fs::write(root.join("sample.zsh"), &source).unwrap(),
            &[
                ("sample.zsh", "function gone() { :; }\n"),
                ("consumer.zsh", "source ./sample.zsh\ngone\n"),
            ],
        );
        assert_eq!(
            hook.status.code(),
            Some(1),
            "{opener:?}: {}",
            String::from_utf8_lossy(&hook.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&hook.stderr).unwrap();
        assert!(
            json["api"]["rm"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["n"] == "gone"),
            "{json}"
        );
        assert!(json["api"].get("rm_unverified").is_none(), "{json}");
    }
}

/// 別言語の API をシェルへ置き換えた削除は、同名ヘッダが残っても未確認へ降格しない。
#[test]
fn zsh_parse_errors_keep_cross_language_removals_blocking() {
    let shell_before = include_str!("../fixtures/bash_parse_recovery/before.zsh");
    let after = include_str!("../fixtures/bash_parse_recovery/after.zsh");
    for (old_path, new_path, before, is_shell) in [
        (
            "sample.ts",
            "sample.zsh",
            "export function load_record() { return 1; }\n",
            false,
        ),
        (
            "runner",
            "runner",
            "#!/usr/bin/env python3\ndef load_record():\n    return 1\n",
            false,
        ),
        ("runner", "runner", shell_before, true),
    ] {
        let repo = TestRepo::new();
        repo.init_git();
        repo.write(old_path, before);
        if old_path.ends_with(".ts") {
            repo.write(
                "consumer.ts",
                "import { load_record } from './sample';\nload_record();\n",
            );
        } else if is_shell {
            repo.write("consumer.zsh", "load_record\n");
        } else {
            repo.write(
                "consumer.py",
                "from runner import load_record\nload_record()\n",
            );
        }
        repo.commit_all("base");
        if old_path != new_path {
            repo.remove_file(old_path);
        }
        repo.write(new_path, after);
        let diff = format!(
            "diff --git a/{old_path} b/{new_path}\n--- a/{old_path}\n+++ b/{new_path}\n@@ -1,{} +1,{} @@\n{}{}",
            before.lines().count(),
            after.lines().count(),
            before
                .lines()
                .map(|s| format!("-{s}\n"))
                .collect::<String>(),
            after.lines().map(|s| format!("+{s}\n")).collect::<String>(),
        );
        repo.write("change.diff", diff);
        let hook = cargo_bin()
            .args(["review", "--dir"])
            .arg(repo.root())
            .args(["--diff-file"])
            .arg(repo.path("change.diff"))
            .args(["--base", "HEAD", "--hook"])
            .output()
            .unwrap();
        assert_eq!(
            hook.status.code(),
            Some(if is_shell { 0 } else { 1 }),
            "{old_path} shell={is_shell}: {}",
            String::from_utf8_lossy(&hook.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&hook.stderr).unwrap();
        if is_shell {
            // 拡張子なしでも、旧 shebang が zsh なら同じ解析不能を未確認として示す。
            assert_eq!(json["api"]["rm_unverified"].as_array().unwrap().len(), 2);
            assert!(json["api"].get("rm").is_none(), "{json}");
        } else {
            assert!(
                json["api"]["rm"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| s["n"] == "load_record"),
                "{json}"
            );
            assert!(json["api"].get("rm_unverified").is_none(), "{json}");
        }
    }
}
#[test]
fn review_hook_explains_blocking_categories_without_promoting_information() {
    let repo = TestRepo::new();
    repo.write("api.ts", "export function convert(value: string): string { return value; }\nexport const LABEL: string = 'before';\nexport type Old = number;\n");
    repo.write(
        "caller.ts",
        "import { convert, LABEL } from './api';\nconsole.log(convert('a'), LABEL);\n",
    );
    repo.init_git();
    repo.commit_all("base");
    repo.write("api.ts", "export function convert(value: string, mode: string): string { return value; }\nexport const LABEL: string = 'after';\n");
    for (strict, expected) in [
        (false, vec!["impacts", "api.mod"]),
        (true, vec!["impacts", "api.mod", "api.const_value"]),
    ] {
        let mut command = cargo_bin();
        command
            .args(["review", "--dir"])
            .arg(repo.root())
            .args(["--git", "--hook"]);
        if strict {
            command.arg("--strict-public-const-values");
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let value: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(
            value["blocking_categories"],
            serde_json::json!(expected),
            "{value}"
        );
        assert!(
            value["api"].get("const_value").is_some() && value["api"].get("rm_dead").is_some(),
            "{value}"
        );
        assert!(
            value.get("dead").is_none(),
            "使用中の公開名は dead にしない: {value}"
        );
    }
}

/// test-only の候補がある走査では、hook にも未解析言語の全件数と代表パスを残す。
#[test]
fn review_hook_reports_structured_unanalyzable_source_summary() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write(
        "api.ts",
        "export function greet(): string { return 'before'; }\n",
    );
    repo.write(
        "api.test.ts",
        "import { greet } from './api'; console.log(greet());\n",
    );
    for (extension, count) in [("vue", 12), ("svelte", 2)] {
        // 逆順の作成でも、代表パスは辞書順で固定する。
        for index in (0..count).rev() {
            repo.write(
                format!("{index:02}.{extension}"),
                "<script>greet()</script>\n",
            );
        }
    }
    repo.commit_all("init");
    repo.write(
        "api.ts",
        "export function greet(): string { return 'after'; }\n",
    );
    repo.write(
        "api.test.ts",
        "import { greet } from './api'; console.log('result', greet());\n",
    );
    let output = cargo_bin()
        .args(["review", "--dir"])
        .arg(repo.root())
        .args(["--git", "--hook"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(output.stdout.is_empty());
    let value: serde_json::Value = serde_json::from_str(&stderr).unwrap();
    assert_eq!(value["blocking_categories"], serde_json::json!([]));
    assert_eq!(
        value["trunc"],
        serde_json::json!([
            {"r":"unanalyzable_source", "d":{"x":"vue", "n":12, "e":["00.vue", "01.vue", "02.vue"]}},
            {"r":"unanalyzable_source", "d":{"x":"svelte", "n":2, "e":["00.svelte", "01.svelte"]}},
        ])
    );
    assert!(value.get("api").is_none() && value.get("dead").is_none());
    // 通常出力も同じ情報源を使い、件数とメッセージを維持する。
    let normal = repo.run_json("review", &["--git"]);
    assert_eq!(normal["truncations"][0]["detail"]["count"], 12);
    assert_eq!(
        normal["truncations"][0]["detail"]["examples"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert!(
        normal["truncations"][0]["message"]
            .as_str()
            .unwrap()
            .starts_with("12 \".vue\" file(s)")
    );
}

/// const の宣言が消えても同名の export 句だけで値変更を相殺しない。
#[test]
fn review_hook_keeps_forwarded_public_value_changes_blocking() {
    for forwarding in [
        "export { LIMIT } from './next';",
        "import { LIMIT } from './next'; export { LIMIT };",
    ] {
        let repo = TestRepo::new();
        repo.init_git();
        repo.write("api.ts", "export const LIMIT: number = 2;\n");
        repo.write(
            "caller.ts",
            "import { LIMIT } from './api'; console.log(LIMIT);\n",
        );
        repo.commit_all("init");
        repo.write("api.ts", forwarding);
        repo.write("next.ts", "export const LIMIT: number = 5;\n");
        let normal = repo.run_json("review", &["--git"]);
        let changed = normal["api_changes"]["modified"].as_array().unwrap();
        assert_eq!(changed.len(), 1, "{normal}");
        assert_eq!(changed[0]["name"], "LIMIT");
        assert_eq!(changed[0]["file"], "api.ts");
        assert!(normal["api_changes"].get("const_value_changes").is_none());
        assert!(
            normal["api_changes"]["removed"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let output = cargo_bin()
            .args(["review", "--dir"])
            .arg(repo.root())
            .args(["--git", "--hook"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(output.stdout.is_empty());
        let value: serde_json::Value = serde_json::from_str(&stderr).unwrap();
        assert!(
            value["blocking_categories"]
                .as_array()
                .unwrap()
                .iter()
                .any(|x| x == "api.mod")
        );
        assert_eq!(value["api"]["mod"][0]["n"], "LIMIT");
        assert!(value["api"].get("const_value").is_none());
    }
}

#[test]
fn review_hook_accepts_forwarded_literal_with_unchanged_callers() {
    let repo = TestRepo::new();
    repo.init_git();
    let describe = "export function message(open: boolean) { return open ? 'open' : NOTICE; }\n";
    repo.write(
        "api.ts",
        format!("export const NOTICE = 'closed';\n{describe}"),
    );
    repo.write("page.ts", "import { NOTICE, message } from './api.js';\nexport function page() { return message(false) + NOTICE; }\n");
    repo.commit_all("base");
    repo.write("api.ts", format!("import {{ NOTICE }} from './text.js';\nexport {{ NOTICE }} from './text.js';\n{describe}"));
    repo.write("text.ts", "export const NOTICE = 'closed';\n");
    for staged in [false, true] {
        let mut cmd = cargo_bin();
        cmd.args(["review", "--git", "--hook", "--dir"])
            .arg(repo.root());
        if staged {
            repo.stage_all();
            cmd.arg("--staged");
        }
        let output = cmd.output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "staged={staged}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// 明示 diff (`--diff` / `--diff-file`) の review も、recent 注釈は解決済みの base で評価する。
/// 以前は `HEAD` という名前のまま渡り、OID でないというだけで理由が必ず invalid_metadata になった。
#[test]
fn review_explicit_diff_resolves_the_recent_cochange_base() {
    let repo = TestRepo::new();
    repo.init_git();
    for version in 0..5 {
        repo.write("spec.md", format!("Specification version {version}\n"));
        repo.write("detail.md", format!("Detail version {version}\n"));
        repo.commit_all(&format!("document {version}"));
    }
    repo.write("spec.md", "Specification version 6\n");
    let diff = std::process::Command::new("git")
        .args(["diff", "HEAD"])
        .current_dir(repo.root())
        .output()
        .unwrap();
    assert!(diff.status.success());
    let diff = String::from_utf8(diff.stdout).unwrap();
    let interpretation = |result: &serde_json::Value| {
        let entries = result["missing_cochanges"].as_array().unwrap();
        assert_eq!(entries.len(), 1, "{result}");
        assert_eq!(entries[0]["file"], "detail.md");
        entries[0]["interpretation"].clone()
    };
    let git = interpretation(&repo.run_json("review", &["--git"]));
    let explicit = interpretation(&repo.run_json("review", &["--diff", &diff]));
    assert_eq!(explicit["recent"]["reason"], "no_upstream", "{explicit}");
    assert_eq!(explicit, git);
}

/// 高い履歴頻度でも、今回の変更必要性や対応完了の証明にはしない。
#[test]
fn review_cochange_history_candidates_explain_unassessed_actionability_and_ranking() {
    let repo = TestRepo::new();
    repo.init_git();
    for version in 0..5 {
        repo.write("spec.md", format!("Specification version {version}\n"));
        repo.write("detail.md", format!("Detail version {version}\n"));
        repo.commit_all(&format!("document {version}"));
    }
    repo.write("spec.md", "Specification version 6\n");
    let normal = repo.run_json("review", &["--git"]);
    let entries = normal["missing_cochanges"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{normal}");
    let entry = &entries[0];
    assert_eq!(entry["file"], "detail.md");
    assert_eq!(entry["expected_with"], "spec.md");
    assert_eq!(entry["confidence"], 1.0);
    assert_eq!(entry["co_changes"], 5);
    assert_eq!(entry["denominator"], 5);
    assert_eq!(entry["evidence"], "history");
    let base = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo.root())
        .output()
        .unwrap();
    assert!(base.status.success());
    let base = String::from_utf8(base.stdout).unwrap();
    let interpretation = serde_json::json!({
        "relation": "historical_cochange",
        "actionability": "history_only",
        "resolution": "not_assessed",
        "recent": {
            "base": base.trim(),
            "checked_commits": 0,
            "window_seconds": 1800,
            "reason": "no_upstream"
        }
    });
    assert_eq!(entry["interpretation"], interpretation);
    // 単純な頻度式から作り直さず、既存エンジンの重み付き順位をそのまま保持する。
    let standalone = repo.run_json("cochange", &["--paths", "spec.md"]);
    let pair = standalone["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pair| {
            (pair["file_a"] == "spec.md" && pair["file_b"] == "detail.md")
                || (pair["file_b"] == "spec.md" && pair["file_a"] == "detail.md")
        })
        .unwrap();
    assert_eq!(entry["ranking_score"], pair["score"], "{standalone}");
    assert!(entry["ranking_score"].is_number());
    let hook = cargo_bin()
        .args(["review", "--dir"])
        .arg(repo.root())
        .args(["--git", "--hook"])
        .output()
        .unwrap();
    assert!(
        hook.status.success(),
        "{}",
        String::from_utf8_lossy(&hook.stderr)
    );
    assert!(hook.stdout.is_empty());
    let compact: serde_json::Value = serde_json::from_slice(&hook.stderr).unwrap();
    assert_eq!(compact["blocking_categories"], serde_json::json!([]));
    assert_eq!(compact["cochange"][0]["i"], entry["interpretation"]);
    assert_eq!(compact["cochange"][0]["s"], entry["ranking_score"]);
    assert_eq!(compact["cochange"][0]["c"], 100);
}

const PY_PROTOCOL_OLD: &str = "from typing import Protocol\n\nclass Poster(Protocol):\n    def post(self, text: str) -> None: ...\n\ndef run(poster: Poster | None) -> None:\n    if poster is not None:\n        poster.post('hello')\n";
const PY_PROTOCOL_NEW: &str = "from typing import Protocol\n\nclass Poster(Protocol):\n    def post(self, text: str) -> None: ...\n\nclass Reader(Protocol):\n    def read(self) -> list[str]: ...\n\nclass Port(Poster, Reader, Protocol):\n    \"\"\"Both contracts.\"\"\"\n\ndef run(poster: Port | None) -> None:\n    if poster is not None:\n        poster.post('hello')\n";
const PY_PROTOCOL_CLIENT_OLD: &str =
    "class Client:\n    def post(self, text: str) -> None:\n        print(text)\n";
const PY_PROTOCOL_CLIENT_NEW: &str = "class Client:\n    def post(self, text: str) -> None:\n        print(text)\n\n    def read(self) -> list[str]:\n        return []\n";
const PY_PROTOCOL_CALLER: &str = "from app.client import Client\nfrom app.notify import run\n\ndef main() -> None:\n    client: Client | None = Client()\n    run(client)\n";

fn python_protocol_hook(new_api: &str, new_client: &str, caller: &str) -> std::process::Output {
    a3_review_hook(
        |root| {
            std::fs::write(root.join("app/notify.py"), new_api).unwrap();
            std::fs::write(root.join("app/client.py"), new_client).unwrap();
        },
        &[
            ("app/__init__.py", ""),
            ("app/notify.py", PY_PROTOCOL_OLD),
            ("app/client.py", PY_PROTOCOL_CLIENT_OLD),
            ("app/main.py", caller),
        ],
    )
}

#[test]
fn review_hook_python_protocol_argument_tracks_unchanged_caller() {
    for caller in [
        PY_PROTOCOL_CALLER.to_owned(),
        PY_PROTOCOL_CALLER.replace("Client | None =", "Client ="),
        PY_PROTOCOL_CALLER.replace("run(client)", "run(client)\n    return run(client)"),
    ] {
        let output = python_protocol_hook(PY_PROTOCOL_NEW, PY_PROTOCOL_CLIENT_NEW, &caller);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
        assert!(
            json["api"]["mod_closed"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["n"] == "run"),
            "{stderr}"
        );
        assert!(
            !json["impacts"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|impact| impact["syms"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| s == "run")),
            "{stderr}"
        );
    }
}

#[test]
fn review_hook_python_protocol_argument_keeps_unproven_callers_blocking() {
    let cases = [
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_OLD.to_owned(),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.replace("read(self)", "read(self, count: int)"),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.replace("list[str]", "list[int]"),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.replace("text: str", "text: int"),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.replace("run(client)", "run(Client())"),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.replace("client: Client | None", "client"),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.replace("run(client)", "client = object()\n    run(client)"),
        ),
        (
            PY_PROTOCOL_NEW.replace("poster: Port | None", "poster: Port | None, count: int"),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.replace("run(poster: Port", "run(port: Port"),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.replace("poster: Port | None", "poster: Port"),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            format!("{PY_PROTOCOL_CLIENT_NEW}\nclass Client:\n    pass\n"),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            format!("{PY_PROTOCOL_CALLER}\nrun(object())\n"),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.replace("run(client)", "callback = run\n    callback(client)"),
        ),
    ];
    let extra_cases = [
        (
            PY_PROTOCOL_NEW.replace("Port(Poster, Reader, Protocol)", "Port(Poster, Reader)"),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.replace("from typing import Protocol", "from custom import Protocol"),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.replace("    def read(self)", "    value: int\n    def read(self)"),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.replace("def run(", "async def run("),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.replace(
                "def run(poster: Port | None) -> None",
                "def run(poster: Port | None) -> int",
            ),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            format!("str = bytes\n{PY_PROTOCOL_CLIENT_NEW}"),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            format!("{PY_PROTOCOL_CLIENT_NEW}\nClient.read = None\n"),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.replace(
                "class Client:",
                "class Client:\n    def __init__(self):\n        self.read = None",
            ),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.replace("class Client:", "class Client:\n    list = tuple"),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.replace("def read(self)", "async def read(self)"),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW
                .replace("    def read(self)", "    @property\n    def read(self)"),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.replace("text: str", "message: str"),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.replace("class Client:", "@decorate\nclass Client:"),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.replace("class Client:", "class Client(Base):"),
            PY_PROTOCOL_CALLER.to_owned(),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.replace("= Client()", "= factory()"),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.replace(
                "run(client)",
                "other((client := object()))\n    run(client)",
            ),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.replace("run(client)", "run(poster=client)"),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.replace("def main()", "def main(run=None)"),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.replace("run(client)", "run(client)\n    client = object()"),
        ),
        (
            PY_PROTOCOL_NEW.to_owned(),
            PY_PROTOCOL_CLIENT_NEW.to_owned(),
            PY_PROTOCOL_CALLER.replace(
                "run(client)",
                "setattr(client, 'read', None)\n    run(client)",
            ),
        ),
    ];
    for (api, client, caller) in cases.into_iter().chain(extra_cases) {
        let output = python_protocol_hook(&api, &client, &caller);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{api}\n{client}\n{caller}\n{stderr}"
        );
        let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
        assert!(
            json["api"]["mod"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["n"] == "run"),
            "{stderr}"
        );
    }
}

#[test]
fn review_hook_python_protocol_argument_rejects_hidden_imports_and_stubs() {
    for (file, contents) in [
        (
            "app/hidden.py",
            "from app.notify import run as go\ngo(object())\n",
        ),
        ("app/client.pyi", "class Client: ...\n"),
        ("app/notify.pyi", "def run(poster: int) -> None: ...\n"),
        ("app/client/__init__.py", "class Client: ...\n"),
    ] {
        let output = a3_review_hook(
            |root| {
                std::fs::write(root.join("app/notify.py"), PY_PROTOCOL_NEW).unwrap();
                std::fs::write(root.join("app/client.py"), PY_PROTOCOL_CLIENT_NEW).unwrap();
            },
            &[
                ("app/__init__.py", ""),
                ("app/notify.py", PY_PROTOCOL_OLD),
                ("app/client.py", PY_PROTOCOL_CLIENT_OLD),
                ("app/main.py", PY_PROTOCOL_CALLER),
                (file, contents),
            ],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{file}: {stderr}");
        let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
        assert!(
            json["api"]["mod"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["n"] == "run"),
            "{file}: {stderr}"
        );
    }
}

#[test]
fn review_hook_python_protocol_argument_accepts_already_conforming_classes() {
    for (api, caller) in [
        (PY_PROTOCOL_NEW.to_owned(), PY_PROTOCOL_CALLER.to_owned()),
        (
            PY_PROTOCOL_NEW.replace("poster: Port | None", "poster: Port"),
            PY_PROTOCOL_CALLER.replace("Client | None =", "Client ="),
        ),
    ] {
        let output = a3_review_hook(
            |root| std::fs::write(root.join("app/notify.py"), &api).unwrap(),
            &[
                ("app/__init__.py", ""),
                ("app/notify.py", PY_PROTOCOL_OLD),
                ("app/client.py", PY_PROTOCOL_CLIENT_NEW),
                ("app/main.py", &caller),
            ],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
        assert!(
            json["api"]["mod_closed"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["n"] == "run"),
            "{stderr}"
        );
    }
}

#[test]
fn review_hook_python_protocol_argument_combines_proof_with_changed_calls() {
    let second_old = "from app.client import Client\nfrom app.notify import run\ndef other() -> None:\n    run(None)\n";
    let output = a3_review_hook(
        |root| {
            std::fs::write(root.join("app/notify.py"), PY_PROTOCOL_NEW).unwrap();
            std::fs::write(root.join("app/client.py"), PY_PROTOCOL_CLIENT_NEW).unwrap();
            std::fs::write(
                root.join("app/second.py"),
                second_old.replace("run(None)", "run(Client())"),
            )
            .unwrap();
        },
        &[
            ("app/__init__.py", ""),
            ("app/notify.py", PY_PROTOCOL_OLD),
            ("app/client.py", PY_PROTOCOL_CLIENT_OLD),
            ("app/main.py", PY_PROTOCOL_CALLER),
            ("app/second.py", second_old),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
    assert!(
        json["api"]["mod_closed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["n"] == "run"),
        "{stderr}"
    );
}

#[test]
fn review_hook_python_protocol_argument_cache_keeps_requirements_per_function() {
    let old_api =
        format!("{PY_PROTOCOL_OLD}\ndef run2(poster: Poster | None) -> None:\n    pass\n");
    let new_api = format!(
        "{PY_PROTOCOL_NEW}\nclass Scanner(Protocol):\n    def scan(self) -> bytes: ...\nclass ScanPort(Poster, Scanner, Protocol):\n    pass\ndef run2(poster: ScanPort | None) -> None:\n    pass\n"
    );
    for calls in [
        "run(client)\n    run2(client)",
        "run2(client)\n    run(client)",
    ] {
        let caller = PY_PROTOCOL_CALLER
            .replace("import run", "import run, run2")
            .replace("run(client)", calls);
        let output = a3_review_hook(
            |root| {
                std::fs::write(root.join("app/notify.py"), &new_api).unwrap();
                std::fs::write(root.join("app/client.py"), PY_PROTOCOL_CLIENT_NEW).unwrap();
            },
            &[
                ("app/__init__.py", ""),
                ("app/notify.py", &old_api),
                ("app/client.py", PY_PROTOCOL_CLIENT_OLD),
                ("app/main.py", &caller),
            ],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
        assert!(
            json["api"]["mod_closed"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["n"] == "run"),
            "{stderr}"
        );
        assert!(
            json["api"]["mod"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["n"] == "run2"),
            "{stderr}"
        );
    }
}

#[test]
fn review_hook_python_protocol_argument_rejects_ambiguous_local_bindings() {
    for caller in [
        PY_PROTOCOL_CALLER.replace("run(client)", "other = client = object()\n    run(client)"),
        PY_PROTOCOL_CALLER.replace("def main()", "def main[Client]()"),
        PY_PROTOCOL_CALLER.replace("def main()", "def main[run]()"),
        PY_PROTOCOL_CALLER.replace(
            "    client: Client | None = Client()",
            "    run(client)\n    client: Client | None = Client()",
        ),
    ] {
        let output = python_protocol_hook(PY_PROTOCOL_NEW, PY_PROTOCOL_CLIENT_NEW, &caller);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{caller}\n{stderr}");
        let json: serde_json::Value = serde_json::from_str(stderr.trim()).unwrap();
        assert!(
            json["api"]["mod"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["n"] == "run"),
            "{caller}\n{stderr}"
        );
    }
}

#[test]
fn review_hook_python_protocol_argument_ignores_call_argument_comments() {
    let old = PY_PROTOCOL_OLD.replace(
        "poster: Poster | None",
        "first: object, poster: Poster | None, extra: int = 0",
    );
    let new = PY_PROTOCOL_NEW.replace(
        "poster: Port | None",
        "first: object, poster: Port | None, extra: int = 0",
    );
    for (call, expected) in [
        ("run(client, 42)", 1),
        ("run(  # note\n        client,\n        42,\n    )", 1),
        ("run(  # note\n        42,\n        client,\n    )", 0),
        ("run(x for x in values)", 1),
    ] {
        let caller = PY_PROTOCOL_CALLER.replace("run(client)", call);
        let output = a3_review_hook(
            |root| {
                std::fs::write(root.join("app/notify.py"), &new).unwrap();
                std::fs::write(root.join("app/client.py"), PY_PROTOCOL_CLIENT_NEW).unwrap();
            },
            &[
                ("app/__init__.py", ""),
                ("app/notify.py", &old),
                ("app/client.py", PY_PROTOCOL_CLIENT_OLD),
                ("app/main.py", &caller),
            ],
        );
        assert_eq!(
            output.status.code(),
            Some(expected),
            "{call}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn review_hook_python_protocol_argument_cache_keeps_requirements_per_parameter() {
    let old = PY_PROTOCOL_OLD.replace(
        "poster: Poster | None",
        "poster: Poster | None, scanner: Poster | None",
    );
    for params in [
        "poster: Port | None, scanner: ScanPort | None",
        "poster: ScanPort | None, scanner: Port | None",
    ] {
        let new = format!(
            "{}\nclass Scanner(Protocol):\n    def scan(self) -> bytes: ...\nclass ScanPort(Poster, Scanner, Protocol):\n    pass\n",
            PY_PROTOCOL_NEW.replace("poster: Port | None", params),
        );
        let caller = PY_PROTOCOL_CALLER.replace("run(client)", "run(client, client)");
        let output = a3_review_hook(
            |root| {
                std::fs::write(root.join("app/notify.py"), &new).unwrap();
                std::fs::write(root.join("app/client.py"), PY_PROTOCOL_CLIENT_NEW).unwrap();
            },
            &[
                ("app/__init__.py", ""),
                ("app/notify.py", &old),
                ("app/client.py", PY_PROTOCOL_CLIENT_OLD),
                ("app/main.py", &caller),
            ],
        );
        assert_eq!(
            output.status.code(),
            Some(1),
            "{params}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn review_hook_python_protocol_argument_rejects_contract_mutation_and_builtin_shadow() {
    for client in [
        format!("from compat import str\n{PY_PROTOCOL_CLIENT_NEW}"),
        format!("class list:\n    pass\n{PY_PROTOCOL_CLIENT_NEW}"),
        format!("{PY_PROTOCOL_CLIENT_NEW}\ndef patch() -> None:\n    Client.read = None\n"),
        format!("{PY_PROTOCOL_CLIENT_NEW}\ndef patch() -> None:\n    del Client.read\n"),
    ] {
        let output = python_protocol_hook(PY_PROTOCOL_NEW, &client, PY_PROTOCOL_CALLER);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{client}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// 最初の diff を取得した直後に別プロセスがコミットする。後続の API / cochange が
/// 新しい HEAD を再解決すると、削除された公開関数や履歴の相関を見失う。
#[cfg(unix)]
#[test]
fn review_git_uses_one_base_when_head_advances_after_diff() {
    for staged in [false, true] {
        review_git_head_advance_case(staged);
    }
}

#[cfg(unix)]
fn review_git_head_advance_case(staged: bool) {
    use std::os::unix::fs::PermissionsExt;

    let repo = TestRepo::new();
    repo.init_git();
    repo.create_dir_all("src");
    for i in 0..4 {
        repo.write("src/a.rs", format!("pub fn old() -> i32 {{ {i} }}\n"));
        repo.write("src/b.rs", format!("pub fn paired() -> i32 {{ {i} }}\n"));
        repo.commit_all(&format!("pair {i}"));
    }
    repo.write("src/a.rs", "pub fn replacement() -> i32 { 4 }\n");
    if staged {
        repo.stage_all();
    }

    let wrapper_dir = tempfile::tempdir().expect("wrapper tempdir");
    let trigger = wrapper_dir.path().join("commit-on-first-diff");
    std::fs::write(&trigger, "ready").expect("trigger");
    let wrapper = wrapper_dir.path().join("git");
    std::fs::write(
        &wrapper,
        "#!/bin/sh\n\"$ASTRO_TEST_REAL_GIT\" \"$@\"\nresult=$?\nif [ \"$result\" -eq 0 ] && [ -f \"$ASTRO_TEST_TRIGGER\" ]; then\n  for arg in \"$@\"; do\n    if [ \"$arg\" = diff ]; then\n      rm \"$ASTRO_TEST_TRIGGER\"\n      GIT_INDEX_FILE=\"$ASTRO_TEST_INDEX\" \"$ASTRO_TEST_REAL_GIT\" read-tree HEAD || exit 1\n      GIT_INDEX_FILE=\"$ASTRO_TEST_INDEX\" \"$ASTRO_TEST_REAL_GIT\" add src/a.rs || exit 1\n      GIT_INDEX_FILE=\"$ASTRO_TEST_INDEX\" \"$ASTRO_TEST_REAL_GIT\" rm --cached -q src/b.rs || exit 1\n      tree=$(GIT_INDEX_FILE=\"$ASTRO_TEST_INDEX\" \"$ASTRO_TEST_REAL_GIT\" write-tree) || exit 1\n      next=$(printf 'advanced\\n' | \"$ASTRO_TEST_REAL_GIT\" commit-tree \"$tree\" -p HEAD) || exit 1\n      \"$ASTRO_TEST_REAL_GIT\" update-ref HEAD \"$next\" || exit 1\n      break\n    fi\n  done\nfi\nexit \"$result\"\n",
    )
    .expect("wrapper");
    let mut permissions = std::fs::metadata(&wrapper).expect("metadata").permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&wrapper, permissions).expect("chmod");

    let host_path = std::env::var_os("PATH").expect("PATH");
    let real_git = std::env::split_paths(&host_path)
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .expect("git executable");
    let mut paths = vec![wrapper_dir.path().to_path_buf()];
    paths.extend(std::env::split_paths(&host_path));
    let wrapped_path = std::env::join_paths(paths).expect("wrapped PATH");

    let mut command = cargo_bin();
    command
        .args(["review", "--dir"])
        .arg(repo.root())
        .arg("--git");
    if staged {
        command.arg("--staged");
    }
    let output = command
        .env("PATH", wrapped_path)
        .env("ASTRO_TEST_REAL_GIT", real_git)
        .env("ASTRO_TEST_TRIGGER", &trigger)
        .env(
            "ASTRO_TEST_INDEX",
            wrapper_dir.path().join("alternate-index"),
        )
        .output()
        .expect("review");
    assert!(
        output.status.success(),
        "staged={staged}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!trigger.exists(), "the test must move HEAD during review");
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).expect("review JSON");
    assert!(
        ["removed", "removed_dead"].iter().any(|bucket| {
            result["api_changes"][bucket]
                .as_array()
                .expect("removed bucket")
                .iter()
                .any(|item| item["name"] == "old")
        }),
        "API phase must read the pinned old blob: {result}"
    );
    assert!(
        result["missing_cochanges"]
            .as_array()
            .expect("missing cochanges")
            .iter()
            .any(|item| item["file"] == "src/b.rs"),
        "cochange phase must read history from the pinned base: {result}"
    );
}

#[test]
fn review_detects_signature_changes_in_paths_with_leading_hyphens() {
    let repo = TestRepo::new();
    repo.init_git();
    let paths = ["normal.py", "--api.py"];
    for path in paths {
        repo.write(path, "def public_api(x): return x\n");
    }
    repo.commit_all("base");
    for path in paths {
        repo.write(path, "def public_api(x, y): return x + y\n");
    }
    repo.stage_all();
    for args in [&["--git"][..], &["--git", "--staged"][..]] {
        let review = repo.run_json("review", args);
        let modified = review["api_changes"]["modified"].as_array().unwrap();
        for path in paths {
            assert!(
                modified
                    .iter()
                    .any(|change| change["file"] == path && change["name"] == "public_api"),
                "{args:?} {path}: {review}"
            );
        }
        assert!(
            review.get("rename_candidate_diagnostics").is_none(),
            "{args:?}: {review}"
        );
    }
}

/// 通常の `review --git` も、Pydantic の `@model_validator` で登録したメソッドを
/// dead_symbols に含めない (Issue #85 の再現手順)。除外は dead-code の判定だけで、
/// API 差分の追加には従来どおり載る。本当に未使用の関数は報告し続ける。
#[test]
fn review_git_does_not_report_pydantic_model_validator_as_dead() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.git(["commit", "--allow-empty", "-q", "-m", "init"]);
    repo.write(
        "record.py",
        "from pydantic import BaseModel, model_validator\n\n\nclass ReadingPacket(BaseModel):\n    level: int\n\n    @model_validator(mode=\"after\")\n    def enforce_floor(self):\n        if self.level < 0:\n            raise ValueError(\"negative level\")\n        return self\n\n\nReadingPacket.model_validate({\"level\": 2})\n\n\ndef unused_helper():\n    return 1\n",
    );
    let json = repo.run_json("review", &["--git"]);
    let dead: Vec<&str> = json["dead_symbols"]
        .as_array()
        .expect("dead_symbols")
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert_eq!(dead, vec!["unused_helper"], "{json}");
    let added: Vec<&str> = json["api_changes"]["added"]
        .as_array()
        .expect("api_changes.added")
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(
        added.contains(&"ReadingPacket.enforce_floor"),
        "API 差分では除外しない: {json}"
    );
}
