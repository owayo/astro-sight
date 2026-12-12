//! ディレクトリへの相対の import を、TypeScript はそのディレクトリの package.json の入口で解く。
//! 入口が値を作る箇所や対象のモジュールを指し得るときは、互換と証明しない (Issue #733)。

use super::support::{TestRepo, cargo_bin};

const MODEL: &str = "export interface Entry { name: string }\n";
const MODEL_AFTER: &str = "export interface Entry { name: string; label?: string }\n";
const READER: &str =
    "import type { Entry } from \"./model\";\nexport const one: Entry = { name: \"a\" };\n";
/// 名前を書かずに、読んだモジュールの値の型のキー集合を観測する。
const OBSERVE: &str = "type Row = (typeof M)[keyof typeof M];\nexport const keys: Record<keyof Row, 0> = { name: 0 };\n";
const MANIFEST: &str = "{ \"private\": true, \"types\": \"../reader.ts\" }\n";

fn tsconfig(resolution: &str) -> String {
    let module = if resolution == "node10" {
        "commonjs"
    } else {
        "esnext"
    };
    format!(
        "{{ \"compilerOptions\": {{ \"strict\": true, \"noEmit\": true, \"module\": \"{module}\", \"moduleResolution\": \"{resolution}\" }} }}\n"
    )
}

fn observer(specifier: &str) -> String {
    format!("import * as M from \"{specifier}\";\n{OBSERVE}")
}

fn write_all(repo: &TestRepo, files: &[(&str, &str)]) {
    for (path, content) in files {
        if let Some(parent) = std::path::Path::new(path).parent() {
            repo.create_dir_all(parent);
        }
        repo.write(path, content);
    }
}

/// `files` をコミットしてから、`model.ts` の `Entry` に省略可能なプロパティを足したリポジトリ。
fn optional_member_repo(files: &[(&str, &str)]) -> TestRepo {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write("tsconfig.json", tsconfig("bundler"));
    repo.write("model.ts", MODEL);
    repo.write("reader.ts", READER);
    write_all(&repo, files);
    repo.commit_all("initial");
    repo.write("model.ts", MODEL_AFTER);
    repo
}

fn hook(repo: &TestRepo, staged: bool) -> (Option<i32>, serde_json::Value) {
    let mut command = cargo_bin();
    command
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root());
    if staged {
        command.arg("--staged");
    }
    let output = command.output().unwrap();
    let json = serde_json::from_slice(&output.stderr).unwrap_or_else(|error| {
        panic!(
            "invalid hook output: {error}: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output.status.code(), json)
}

fn listed(json: &serde_json::Value, bucket: &str, name: &str) -> bool {
    json["api"][bucket]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["n"] == name))
}

/// 終了コード 1 で `name` を `api.mod` に残し、`api.mod_compat`・`api.mod_closed` には出さない。
fn assert_blocking(repo: &TestRepo, staged: bool, name: &str, case: &str) {
    let (code, json) = hook(repo, staged);
    assert_eq!(code, Some(1), "{case} staged={staged}: {json}");
    assert!(listed(&json, "mod", name), "{case} staged={staged}: {json}");
    for bucket in ["mod_compat", "mod_closed"] {
        assert!(
            !listed(&json, bucket, name),
            "{case} staged={staged}: {json}"
        );
    }
}

/// 終了コード 0 で `name` を `api.mod_compat` に `reason` で出す。
fn assert_compatible(repo: &TestRepo, staged: bool, name: &str, reason: &str, case: &str) {
    let (code, json) = hook(repo, staged);
    assert_eq!(code, Some(0), "{case} staged={staged}: {json}");
    assert!(
        json["api"]["mod_compat"]
            .as_array()
            .is_some_and(|items| items
                .iter()
                .any(|item| item["n"] == name && item["reason"] == reason)),
        "{case} staged={staged}: {json}"
    );
}

#[test]
fn optional_type_members_keep_directory_manifest_entries_blocking() {
    for entry in [
        "\"types\": \"../reader.ts\"",
        "\"typings\": \"../reader.ts\"",
        "\"main\": \"../reader.ts\"",
        "\"typesVersions\": { \"*\": { \"*\": [\"../reader.ts\"] } }",
    ] {
        let manifest = format!("{{ \"private\": true, {entry} }}\n");
        let repo = optional_member_repo(&[
            ("proxy/package.json", &manifest),
            ("proxy/index.ts", "export {};\n"),
            ("observer.ts", &observer("./proxy")),
        ]);
        assert_blocking(&repo, false, "Entry", entry);
    }
}

#[test]
fn optional_type_members_keep_directory_specifier_forms_blocking() {
    for (path, specifier) in [
        ("proxy/observer.ts", "."),
        ("proxy/inner/observer.ts", ".."),
        ("observer.ts", "./proxy/"),
        ("observer.ts", "./proxy/."),
    ] {
        let repo = optional_member_repo(&[
            ("proxy/package.json", MANIFEST),
            ("proxy/index.ts", "export {};\n"),
            (path, &observer(specifier)),
        ]);
        assert_blocking(&repo, false, "Entry", &format!("{path}: {specifier}"));
    }
}

#[test]
fn optional_type_members_keep_root_directory_specifiers_blocking() {
    // 正規化すると解析するディレクトリ自身になる指定子は、直下の package.json の入口で解かれる。
    for (path, specifier) in [("view/observer.ts", ".."), ("observer.ts", "./proxy/..")] {
        let repo = optional_member_repo(&[
            (
                "package.json",
                "{ \"private\": true, \"types\": \"./reader.ts\" }\n",
            ),
            ("index.ts", "export {};\n"),
            ("proxy/index.ts", "export {};\n"),
            (path, &observer(specifier)),
        ]);
        assert_blocking(&repo, false, "Entry", &format!("{path}: {specifier}"));
    }
}

#[test]
fn optional_type_members_select_ignored_observers_of_manifest_directories() {
    let ignored = observer("./proxy");
    let repo = optional_member_repo(&[
        (".gitignore", "observer.ts\n"),
        ("proxy/package.json", MANIFEST),
        ("proxy/index.ts", "export {};\n"),
        ("observer.ts", &ignored),
    ]);
    assert_blocking(&repo, false, "Entry", "ignored observer");
    // node10 は同名の `proxy.js` よりディレクトリの入口を選ぶ。同名のファイルがあっても、在庫の外の
    // observer を選択から落とさない。
    let node10 = tsconfig("node10");
    for ignore in ["observer.ts\n", ""] {
        let repo = optional_member_repo(&[
            ("tsconfig.json", &node10),
            (".gitignore", ignore),
            ("proxy.js", "module.exports = {};\n"),
            ("proxy/package.json", MANIFEST),
            ("proxy/index.ts", "export {};\n"),
            ("observer.ts", &ignored),
        ]);
        assert_blocking(&repo, false, "Entry", &format!("node10 ignore={ignore:?}"));
    }
}

#[test]
fn optional_type_members_keep_plain_directory_imports_compatible() {
    // package.json の無いディレクトリは、従来どおり index に解く。
    let repo = optional_member_repo(&[
        ("proxy/index.ts", "export {};\n"),
        ("observer.ts", &observer("./proxy")),
    ]);
    assert_compatible(
        &repo,
        false,
        "Entry",
        "optional_type_members",
        "no manifest",
    );
    // 入口を持つディレクトリでも、ファイルを明示した指定子は入口を使わない。
    let repo = optional_member_repo(&[
        ("proxy/package.json", MANIFEST),
        ("proxy/index.ts", "export const other = { name: 1 };\n"),
        ("observer.ts", &observer("./proxy/index.js")),
    ]);
    assert_compatible(
        &repo,
        false,
        "Entry",
        "optional_type_members",
        "explicit index",
    );
}

#[test]
fn optional_type_members_accept_entryless_manifests_from_the_selected_tree() {
    let repo = optional_member_repo(&[
        ("proxy/package.json", "{}"),
        ("proxy/index.ts", "export const two = { name: 1 };\n"),
        ("observer.ts", &observer("./proxy")),
    ]);
    repo.stage_all();
    repo.write("proxy/package.json", MANIFEST);
    assert_blocking(&repo, false, "Entry", "worktree redirect");
    assert_compatible(
        &repo,
        true,
        "Entry",
        "optional_type_members",
        "staged empty manifest",
    );

    repo.stage_all();
    repo.write(
        "proxy/package.json",
        r#"{ "private": true, "description": "no entry" }"#,
    );
    assert_blocking(&repo, true, "Entry", "staged redirect");
    assert_compatible(
        &repo,
        false,
        "Entry",
        "optional_type_members",
        "worktree metadata",
    );
}

#[test]
fn optional_type_members_keep_classic_ancestor_imports_blocking() {
    let outer = tempfile::tempdir().unwrap();
    for (config, classic) in [
        (tsconfig("classic"), true),
        (
            r#"{"compilerOptions":{"module":"ESNext","strict":true}}"#.to_owned(),
            true,
        ),
        (tsconfig("bundler"), false),
    ] {
        let repo = TestRepo::new_in(outer.path());
        let directory = repo.root().file_name().unwrap().to_str().unwrap();
        let helper = format!(
            "{}export const value = 0;\n",
            observer(&format!("./{directory}/reader"))
        );
        std::fs::write(outer.path().join("helper.ts"), helper).unwrap();
        repo.init_git();
        write_all(
            &repo,
            &[
                ("tsconfig.json", &config),
                ("package.json", r#"{"dependencies":{"helper":"1.0.0"}}"#),
                ("model.ts", MODEL),
                ("reader.ts", READER),
                (
                    "use.ts",
                    "import { value } from 'helper';\nexport const n = value;\n",
                ),
            ],
        );
        repo.commit_all("initial");
        repo.write("model.ts", MODEL_AFTER);
        repo.stage_all();
        for staged in [false, true] {
            if classic {
                assert_blocking(&repo, staged, "Entry", &config);
            } else {
                assert_compatible(&repo, staged, "Entry", "optional_type_members", &config);
            }
        }
    }
}

fn remove_scale(repo: &TestRepo, files: &[(&str, &str)]) {
    repo.init_git();
    repo.write(
        "lib.ts",
        "export function spacing(size: number, scale = 1): number { return size; }\n",
    );
    repo.write(
        "use.ts",
        "import { spacing } from './lib';\nexport const gap = spacing(1);\n",
    );
    write_all(repo, files);
    repo.commit_all("initial");
    repo.write(
        "lib.ts",
        "export function spacing(size: number): number { return size; }\n",
    );
}

#[test]
fn optional_parameter_removal_reads_inherited_relative_import_settings() {
    let parent = "node_modules/@tsconfig/project/tsconfig.json";
    let safe = r#"{ "compilerOptions": { "strict": true } }"#;
    let redirected = r#"{ "compilerOptions": { "rootDirs": ["src", "generated"] } }"#;
    let repo = TestRepo::new();
    remove_scale(
        &repo,
        &[
            ("tsconfig.json", r#"{ "extends": "@tsconfig/project" }"#),
            (parent, safe),
            (".pnpmfile.cjs", "module.exports = {};\n"),
        ],
    );
    assert_compatible(
        &repo,
        false,
        "spacing",
        "trailing_optional_params_removed",
        "plain inherited settings",
    );
    repo.git(["add", "-f", parent]);
    repo.stage_all();
    repo.write(parent, redirected);
    assert_compatible(
        &repo,
        true,
        "spacing",
        "trailing_optional_params_removed",
        "plain index settings",
    );
    assert_blocking(&repo, false, "spacing", "inherited rootDirs");
    repo.stage_all();
    repo.write(parent, safe);
    assert_blocking(&repo, true, "spacing", "inherited rootDirs in index");
}

#[test]
fn optional_parameter_removal_checks_ignored_js_with_inherited_allow_js() {
    let parent = "node_modules/@tsconfig/project/tsconfig.json";
    let repo = TestRepo::new();
    remove_scale(
        &repo,
        &[
            (".gitignore", "observer.js\n"),
            (
                "observer.js",
                "import * as M from './lib';\n/** @type {Parameters<(typeof M)[keyof typeof M]>} */ export const args = [1, 2];\n",
            ),
            ("tsconfig.json", r#"{ "extends": "@tsconfig/project" }"#),
            (parent, r#"{ "compilerOptions": { "checkJs": true } }"#),
        ],
    );
    assert_blocking(
        &repo,
        false,
        "spacing",
        "ignored JS in the inherited program",
    );
    repo.write(parent, r#"{ "compilerOptions": { "allowJs": false } }"#);
    assert_compatible(
        &repo,
        false,
        "spacing",
        "trailing_optional_params_removed",
        "ignored JS outside the program",
    );
}

#[test]
fn optional_parameter_removal_checks_ancestor_configs_of_the_staged_checkout() {
    let outer = tempfile::tempdir().unwrap();
    std::fs::write(
        outer.path().join("tsconfig.json"),
        r#"{"compilerOptions":{"moduleSuffixes":[".native",""]}}"#,
    )
    .unwrap();
    let repo = TestRepo::new_in(outer.path());
    remove_scale(&repo, &[]);
    repo.stage_all();
    assert_blocking(
        &repo,
        true,
        "spacing",
        "outside project at the original checkout",
    );
    let local = TestRepo::new_in(outer.path());
    remove_scale(&local, &[("tsconfig.json", "{}")]);
    local.stage_all();
    assert_compatible(
        &local,
        true,
        "spacing",
        "trailing_optional_params_removed",
        "local project in the index",
    );
}

#[test]
fn optional_type_members_read_staged_manifests_and_observers_from_the_index() {
    let observed = observer("./proxy");
    // 危険な package.json を index に入れ、作業ツリーからは消す。
    let repo = optional_member_repo(&[
        ("proxy/index.ts", "export {};\n"),
        ("observer.ts", &observed),
    ]);
    repo.write("proxy/package.json", MANIFEST);
    repo.stage_all();
    repo.remove_file("proxy/package.json");
    assert_blocking(&repo, true, "Entry", "staged manifest");
    // 危険な observer を index に入れ、作業ツリーだけ安全な版に戻す。
    let repo = optional_member_repo(&[
        ("proxy/package.json", MANIFEST),
        ("proxy/index.ts", "export {};\n"),
        ("observer.ts", "export {};\n"),
    ]);
    repo.write("observer.ts", &observed);
    repo.stage_all();
    repo.write("observer.ts", "export {};\n");
    assert_blocking(&repo, true, "Entry", "staged observer");
}

#[test]
fn optional_type_members_read_staged_ignored_and_linked_entries_from_the_index() {
    let observed = observer("./proxy");
    // ignore した observer も、追跡していれば index の写しに入る。
    let repo = optional_member_repo(&[
        (".gitignore", "observer.ts\n"),
        ("proxy/package.json", MANIFEST),
        ("proxy/index.ts", "export {};\n"),
    ]);
    repo.write("observer.ts", &observed);
    repo.stage_all();
    repo.git(["add", "-f", "observer.ts"]);
    repo.remove_file("observer.ts");
    assert_blocking(&repo, true, "Entry", "staged ignored observer");
    // index の写しが書き出さない symlink の package.json も、入口で解決先を変え得る。
    let repo = optional_member_repo(&[
        ("manifest.json", MANIFEST),
        ("proxy/index.ts", "export {};\n"),
        ("observer.ts", &observed),
    ]);
    repo.stage_all();
    add_symlink_to_index(&repo, "proxy/package.json", "../manifest.json");
    assert_blocking(&repo, true, "Entry", "staged symlinked manifest");
}

/// `target` を指す symlink (mode 120000) を、作業ツリーに作らずに index へ入れる。
fn add_symlink_to_index(repo: &TestRepo, path: &str, target: &str) {
    let mut child = std::process::Command::new("git")
        .args(["hash-object", "-w", "--stdin"])
        .current_dir(repo.root())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("failed to run git hash-object");
    std::io::Write::write_all(
        &mut child.stdin.take().expect("missing git stdin"),
        target.as_bytes(),
    )
    .expect("failed to write symlink target");
    let output = child
        .wait_with_output()
        .expect("failed to wait for git hash-object");
    assert!(output.status.success(), "git hash-object failed");
    let blob = String::from_utf8(output.stdout).unwrap();
    repo.git([
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("120000,{},{path}", blob.trim()),
    ]);
}

#[test]
fn optional_type_members_staged_review_ignores_worktree_only_manifests() {
    let repo = optional_member_repo(&[
        ("proxy/index.ts", "export {};\n"),
        ("observer.ts", &observer("./proxy")),
    ]);
    repo.stage_all();
    repo.write("proxy/package.json", MANIFEST);
    assert_compatible(
        &repo,
        true,
        "Entry",
        "optional_type_members",
        "worktree-only manifest",
    );
    assert_blocking(&repo, false, "Entry", "worktree manifest");
}

/// `files` をコミットしてから `target` を `after` にしたリポジトリ。
fn changed_repo(files: &[(&str, &str)], target: &str, after: &str) -> TestRepo {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write("tsconfig.json", tsconfig("bundler"));
    write_all(&repo, files);
    repo.commit_all("initial");
    repo.write(target, after);
    repo
}

#[test]
fn optional_parameter_removal_keeps_manifest_directory_namespaces_blocking() {
    let before = "export function spacing(size: number, scale = 1): number { return size; }\n";
    let after = "export function spacing(size: number): number { return size; }\n";
    let observer = "import * as P from \"./proxy\";\ntype Old = Parameters<(typeof P)[keyof typeof P]>;\nexport const args: Old = [1, 2];\n";
    let call = "import { spacing } from \"./lib\";\nexport const gap = spacing(1);\n";
    // package.json の入口が対象のモジュールを指し、名前空間から旧引数の個数を要求する。
    let repo = changed_repo(
        &[
            ("lib.ts", before),
            ("use.ts", call),
            (
                "proxy/package.json",
                "{ \"private\": true, \"types\": \"../lib.ts\" }\n",
            ),
            ("proxy/index.ts", "export {};\n"),
            ("observer.ts", observer),
        ],
        "lib.ts",
        after,
    );
    assert_blocking(&repo, false, "spacing", "types entry");
    // 入口の無い manifest でも、その index が変更した関数自身なら名前空間越しの観測を残す。
    let repo = changed_repo(
        &[
            ("proxy/index.ts", before),
            ("proxy/package.json", "{}\n"),
            (
                "use.ts",
                "import { spacing } from \"./proxy/index\";\nexport const gap = spacing(1);\n",
            ),
            ("observer.ts", observer),
        ],
        "proxy/index.ts",
        after,
    );
    assert_blocking(&repo, false, "spacing", "empty manifest");
    // package.json の無いディレクトリの無関係な関数は、従来どおり対象と別のモジュールに解く。
    let repo = changed_repo(
        &[
            ("lib.ts", before),
            ("use.ts", call),
            (
                "proxy/index.ts",
                "export function other(a: number, b: number): number { return a + b; }\n",
            ),
            ("observer.ts", observer),
        ],
        "lib.ts",
        after,
    );
    assert_compatible(
        &repo,
        false,
        "spacing",
        "trailing_optional_params_removed",
        "no manifest",
    );
}

#[test]
fn nullable_widening_keeps_expected_errors_behind_manifest_directories() {
    let before = "export function word(text: string): string { return String(text); }\n";
    let after = "export function word(text: string | null): string { return String(text); }\n";
    // 呼び出し行も同じ差分で変えた `@ts-expect-error` は、解決先を確かめられない指定子越しでも残す。
    let prefix = "import { word } from \"./proxy\";\n// @ts-expect-error null was rejected\n";
    let repo = changed_repo(
        &[
            ("proxy/index.ts", before),
            ("proxy/package.json", "{}\n"),
            ("use.ts", &format!("{prefix}word(null);\n")),
        ],
        "proxy/index.ts",
        after,
    );
    repo.write(
        "use.ts",
        format!("{prefix}export const result = word(null);\n"),
    );
    assert_blocking(&repo, false, "word", "expected error");
    let repo = changed_repo(
        &[
            ("proxy/index.ts", before),
            (
                "use.ts",
                "import { word } from \"./proxy\";\nexport const result = word(\"a\");\n",
            ),
        ],
        "proxy/index.ts",
        after,
    );
    assert_compatible(
        &repo,
        false,
        "word",
        "nullable_input_widening",
        "no manifest",
    );
}

const WORD: &str = "export function word(text: string): string { return String(text); }\n";
const WORD_NULLABLE: &str =
    "export function word(text: string | null): string { return String(text); }\n";

/// `1` を `depth` 段の括弧で囲んだ式 (構文木の深さの上限 128 を超えさせる)。
fn deep_expression(depth: usize) -> String {
    format!("{}1{}", "(".repeat(depth), ")".repeat(depth))
}

#[test]
fn nullable_widening_blocks_when_selected_outside_files_cannot_be_read() {
    // package.json のあるディレクトリを読む ignore した `hidden.ts` を在庫に選ぶが、深さの上限で
    // 解析できない。在庫を作れなくても、期待エラーの指示を確かめられないものとして blocking に残す。
    let prefix = "import { word } from \"./render\";\n// @ts-expect-error null was rejected\n";
    let hidden = format!(
        "import \"./noise\";\nexport const deep = {};\n",
        deep_expression(130)
    );
    let repo = changed_repo(
        &[
            ("render.ts", WORD),
            ("use.ts", &format!("{prefix}word(null);\n")),
            ("noise.ts", "export {};\n"),
            ("noise/package.json", r#"{"types":"../render.ts"}"#),
            (".gitignore", "hidden.ts\n"),
            ("hidden.ts", &hidden),
        ],
        "render.ts",
        WORD_NULLABLE,
    );
    repo.write(
        "use.ts",
        format!("{prefix}export const result = word(null);\n"),
    );
    assert_blocking(&repo, false, "word", "unreadable outside file");
}

#[test]
fn optional_type_members_do_not_resolve_imports_through_newly_selected_outside_files() {
    // ignore した `hidden.ts` は package.json のあるディレクトリを reference するので確かめるが、
    // 追跡中の `use.ts` の `./hidden` の解決先には使わない (従来どおり解決できない)。
    let repo = optional_member_repo(&[
        ("use.ts", "import \"./hidden\";\nexport {};\n"),
        (".gitignore", "hidden.ts\n"),
        (
            "hidden.ts",
            "/// <reference types=\"./proxy\" />\nexport {};\n",
        ),
        ("proxy.d.ts", "export {};\n"),
        ("proxy/package.json", r#"{"types":"../reader.ts"}"#),
    ]);
    assert_blocking(&repo, false, "Entry", "import of a newly selected file");
}

#[test]
fn optional_type_members_count_full_name_candidates_of_javascript_specifiers() {
    // node10 は `./proxy.js` を、`.js` を除いた名前で見つからなければ `proxy.js.ts` として読む。
    let node10 = tsconfig("node10");
    let full_name =
        "import type { Entry } from \"./model\";\nexport const two: Entry = { name: \"b\" };\n";
    let repo = optional_member_repo(&[
        ("tsconfig.json", &node10),
        ("proxy.js", "module.exports = {};\n"),
        ("proxy.js.ts", full_name),
        ("observer.ts", &observer("./proxy.js")),
    ]);
    assert_blocking(&repo, false, "Entry", "proxy.js.ts");
    // 対照: `proxy.js.ts` が無ければ、従来どおり `proxy.js` に解く。
    let repo = optional_member_repo(&[
        ("tsconfig.json", &node10),
        ("proxy.js", "module.exports = {};\n"),
        ("observer.ts", &observer("./proxy.js")),
    ]);
    assert_compatible(
        &repo,
        false,
        "Entry",
        "optional_type_members",
        "proxy.js only",
    );
}

#[test]
fn optional_type_members_check_ignored_javascript_namespace_imports() {
    // allowJs と `// @ts-check` の JS は、JSDoc に import が無くても通常の namespace import から
    // キー集合を観測できる。allowJs の無い構成では TypeScript のプログラムに入らない。
    let script = "// @ts-check\nimport * as M from \"./proxy\";\n/** @type {Record<keyof (typeof M)[keyof typeof M], 0>} */\nexport const keys = { name: 0 };\n";
    let allow_js = "{ \"compilerOptions\": { \"strict\": true, \"noEmit\": true, \"module\": \"esnext\", \"moduleResolution\": \"bundler\", \"allowJs\": true } }\n";
    for (config, blocking) in [(allow_js.to_owned(), true), (tsconfig("bundler"), false)] {
        let repo = optional_member_repo(&[
            ("tsconfig.json", &config),
            (".gitignore", "observer.js\n"),
            ("proxy/package.json", MANIFEST),
            ("proxy/index.ts", "export {};\n"),
            ("observer.js", script),
        ]);
        if blocking {
            assert_blocking(&repo, false, "Entry", "allowJs");
        } else {
            assert_compatible(
                &repo,
                false,
                "Entry",
                "optional_type_members",
                "without allowJs",
            );
        }
    }
}

#[test]
fn optional_type_members_compare_specifiers_with_targets_ignoring_case() {
    // 大文字小文字を区別しないファイルシステムでは、`./READER` が `reader.ts` を読む。
    let config = "{ \"compilerOptions\": { \"strict\": true, \"noEmit\": true, \"module\": \"esnext\", \"moduleResolution\": \"bundler\" }, \"files\": [\"observer.ts\"] }\n";
    let repo = optional_member_repo(&[
        ("tsconfig.json", config),
        (".gitignore", "observer.ts\n"),
        ("observer.ts", &observer("./READER")),
    ]);
    assert_blocking(&repo, false, "Entry", "./READER");
    // 対照: ファイル名の語を大文字小文字だけ違えて書いたファイルは、確かめるだけで止めない。
    let repo = optional_member_repo(&[
        (".gitignore", "notes.ts\n"),
        ("notes.ts", "export const Reader = 1;\n"),
    ]);
    assert_compatible(
        &repo,
        false,
        "Entry",
        "optional_type_members",
        "case-only word",
    );
}

#[test]
fn optional_parameter_removal_keeps_relative_imports_unverified_under_resolution_settings() {
    let before = "export function spacing(size: number, scale = 1): number { return size; }\n";
    let after = "export function spacing(size: number): number { return size; }\n";
    let observer = "import * as P from \"./proxy\";\ntype Old = Parameters<(typeof P)[keyof typeof P]>;\nexport const args: Old = [1, 2];\n";
    let config = |option: &str| {
        format!(
            "{{ \"compilerOptions\": {{ \"strict\": true, \"noEmit\": true, \"module\": \"esnext\", \"moduleResolution\": \"bundler\", {option} }} }}\n"
        )
    };
    // rootDirs: `src/observer.ts` の `./proxy` を、TypeScript は `gen/proxy.ts` に解く。
    let repo = changed_repo(
        &[
            ("tsconfig.json", &config("\"rootDirs\": [\"src\", \"gen\"]")),
            ("src/proxy.mts", "export {};\n"),
            ("gen/proxy.ts", before),
            (
                "src/use.ts",
                "import { spacing } from \"../gen/proxy\";\nexport const gap = spacing(1);\n",
            ),
            ("src/observer.ts", observer),
        ],
        "gen/proxy.ts",
        after,
    );
    assert_blocking(&repo, false, "spacing", "rootDirs");
    // moduleSuffixes: `./proxy` を `proxy.native.ts` に解く。
    let repo = changed_repo(
        &[
            (
                "tsconfig.json",
                &config("\"moduleSuffixes\": [\".native\", \"\"]"),
            ),
            ("proxy.ts", "export {};\n"),
            ("proxy.native.ts", before),
            (
                "use.ts",
                "import { spacing } from \"./proxy.native\";\nexport const gap = spacing(1);\n",
            ),
            ("observer.ts", observer),
        ],
        "proxy.native.ts",
        after,
    );
    assert_blocking(&repo, false, "spacing", "moduleSuffixes");
}

#[test]
fn nullable_widening_keeps_expected_errors_behind_import_require() {
    let prefix = "import M = require(\"./render\");\n// @ts-expect-error null was rejected\n";
    let repo = changed_repo(
        &[
            (
                "tsconfig.json",
                "{ \"compilerOptions\": { \"strict\": true, \"noEmit\": true, \"module\": \"commonjs\" } }\n",
            ),
            ("render.ts", WORD),
            ("use.ts", &format!("{prefix}M.word(null);\n")),
        ],
        "render.ts",
        WORD_NULLABLE,
    );
    repo.write(
        "use.ts",
        format!("{prefix}export const result = M.word(null);\n"),
    );
    assert_blocking(&repo, false, "word", "import require");
}

const OLD_PRODUCER: &str = "export function cloneText(name: string): void { console.log(name); }\n";
const NEW_PRODUCER: &str =
    "export function cloneText(name: string): string[] { console.log(name); return [name]; }\n";
const OLD_HANDLERS: &str = "export interface Handlers { clone: (name: string) => void; }\nexport function execute(handlers: Handlers): number {\n  handlers.clone(\"x\"); return 0;\n}\n";
const NEW_HANDLERS: &str = "export interface Handlers { clone: (name: string) => readonly string[]; }\nexport function execute(handlers: Handlers): number {\n  return handlers.clone(\"x\").length;\n}\n";

#[test]
fn function_value_handoff_keeps_manifest_directory_imports_blocking() {
    // `wiring.ts` の `./proxy` を、TypeScript は package.json の `types` で旧版の `real.ts` に解く。
    let wiring = "import { cloneText } from './proxy';\nimport { execute } from './handlers';\nexport function main(): number { return execute({ clone: cloneText }); }\n";
    for manifest in [true, false] {
        let repo = TestRepo::new();
        repo.init_git();
        let mut files = vec![
            ("proxy/index.ts", OLD_PRODUCER),
            ("handlers.ts", OLD_HANDLERS),
            ("wiring.ts", wiring),
        ];
        if manifest {
            files.extend([
                ("proxy/package.json", "{ \"types\": \"../real.ts\" }\n"),
                (".gitignore", "real.ts\n"),
                ("real.ts", OLD_PRODUCER),
            ]);
        }
        write_all(&repo, &files);
        repo.commit_all("initial");
        repo.write("proxy/index.ts", NEW_PRODUCER);
        repo.write("handlers.ts", NEW_HANDLERS);
        let (code, json) = hook(&repo, false);
        let closed = ["cloneText", "Handlers"]
            .iter()
            .all(|name| listed(&json, "mod_closed", name));
        if manifest {
            assert_eq!(code, Some(1), "manifest: {json}");
            assert!(
                ["cloneText", "Handlers"]
                    .iter()
                    .all(|name| !listed(&json, "mod_closed", name)),
                "{json}"
            );
            assert!(listed(&json, "mod", "cloneText"), "{json}");
        } else {
            assert_eq!(code, Some(0), "no manifest: {json}");
            assert!(closed, "{json}");
        }
    }
}

const PANEL_OLD: &str = "interface CleanupScope { release(action: () => void): void; }\ninterface PanelContract { activate(scope: CleanupScope): void; }\nfunction installPanel(spec: PanelContract): PanelContract { return spec; }\nexport default installPanel({\n  activate() { console.log('ready'); },\n});\n";
const PANEL_NEW: &str = "interface CleanupScope { release(action: () => void): void; }\ninterface PanelContract { activate(scope: CleanupScope): void; }\nfunction installPanel(spec: PanelContract): PanelContract { return spec; }\nexport default installPanel({\n  activate(scope) { scope.release(() => console.log('closed')); },\n});\n";

#[test]
fn fixed_callback_contract_keeps_manifest_directory_imports_blocking() {
    let runtime =
        "import panel from './panel';\npanel.activate({ release(action) { void action; } });\n";
    for manifest in [true, false] {
        let repo = TestRepo::new();
        repo.init_git();
        let mut files = vec![("panel/index.ts", PANEL_OLD), ("runtime.ts", runtime)];
        if manifest {
            files.push(("panel/package.json", r#"{"types":"../other.ts"}"#));
        }
        write_all(&repo, &files);
        repo.commit_all("initial");
        repo.write("panel/index.ts", PANEL_NEW);
        if manifest {
            assert_blocking(&repo, false, "activate", "manifest");
        } else {
            assert_compatible(
                &repo,
                false,
                "activate",
                "fixed_callback_contract",
                "no manifest",
            );
        }
    }
}
