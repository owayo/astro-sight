//! TypeScript / TSX の API 差分検出テスト。

#[allow(unused_imports)]
use crate::commands::tests::common::*;
#[allow(unused_imports)]
use crate::commands::*;
#[allow(unused_imports)]
use crate::models::review::{
    ApiChanges, ApiSymbol, ApiSymbolChange, CompatibleApiModification, MissingCochange,
    MovedSymbol, PropertyToFieldChange, ReviewResult,
};
#[allow(unused_imports)]
use std::collections::HashSet;
#[allow(unused_imports)]
use std::fs;
#[allow(unused_imports)]
use std::io::Cursor;
#[allow(unused_imports)]
use std::process::Command;

#[test]
fn detect_api_changes_ts_namespace_collision_keeps_root_contract_changes() {
    for (label, before, after, nested, use_before, use_after, closed) in [
        (
            "function",
            "export function run(value: string): void {}\n",
            "export function run(value: string, required: boolean): void {}\n",
            "namespace N { export function run(value: number): void {} }\n",
            "import { run } from './model';\nexport function main(): void { run('x'); }\nmain();\n",
            "import { run } from './model';\nexport function main(): void { run( 'x' ); }\nmain();\n",
            false,
        ),
        (
            "interface",
            "export interface Row { id: string }\n",
            "export interface Row { id: string; note: string }\n",
            "namespace N { export interface Row { other: number } }\n",
            "import type { Row } from './model';\nexport const row: Row = { id: 'x' };\n",
            "import type { Row } from './model';\nexport const row: Row = { id: 'x' }; // touched\n",
            false,
        ),
        (
            "type alias",
            "export type Row = { id: string };\n",
            "export type Row = { id: string; note: string };\n",
            "namespace N { export type Row = { other: number }; }\n",
            "import type { Row } from './model';\nexport const row: Row = { id: 'x' };\n",
            "import type { Row } from './model';\nexport const row: Row = { id: 'x' }; // touched\n",
            false,
        ),
        (
            "variable",
            "export const LIMIT: number = 1;\n",
            "export const LIMIT: string = 'x';\n",
            "namespace N { export const LIMIT: boolean = true; }\n",
            "import { LIMIT } from './model';\nexport const doubled = LIMIT * 2;\n",
            "import { LIMIT } from './model';\nexport const doubled = LIMIT  * 2;\n",
            true,
        ),
    ] {
        for with_namespace in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path();
            init_git_repo_for_test(repo);
            let nested = if with_namespace { nested } else { "" };
            git_commit_files(
                repo,
                &[
                    ("src/model.ts", &format!("{before}{nested}")),
                    ("src/use.ts", use_before),
                ],
                "initial",
            );
            fs::write(repo.join("src/model.ts"), format!("{after}{nested}")).unwrap();
            fs::write(repo.join("src/use.ts"), use_after).unwrap();
            let changes = detect_api_changes_from_worktree(repo);
            let name = if label == "function" {
                "run"
            } else if label == "variable" {
                "LIMIT"
            } else {
                "Row"
            };
            // 同名の定義が同ファイルに複数あるときの既存の閉包ガードは維持する。
            let closed = closed && !with_namespace;
            assert_eq!(
                changes.modified.iter().filter(|c| c.name == name).count(),
                usize::from(!closed),
                "{label}, namespace={with_namespace}: {changes:?}"
            );
            assert_eq!(
                changes
                    .modified_closed_in_diff
                    .iter()
                    .filter(|c| c.name == name)
                    .count(),
                usize::from(closed),
                "{label}, namespace={with_namespace}: {changes:?}"
            );
        }
    }
}

#[test]
fn detect_api_changes_ts_namespace_collision_indexes_last_wins_hidden_change() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    init_git_repo_for_test(repo);
    let before = "export function run(value: string): void {}\nnamespace N { export function run(value: string, required: boolean): void {} }\nexport function local(): void { run('local'); }\n";
    git_commit_files(
        repo,
        &[
            ("src/model.ts", before),
            (
                "src/use.ts",
                "import { run } from './model';\nexport function main(): void { run('x'); }\nmain();\n",
            ),
        ],
        "initial",
    );
    fs::write(
        repo.join("src/model.ts"),
        before
            .replace(
                "run(value: string):",
                "run(value: string, required: boolean):",
            )
            .replace("run('local')", "run( 'local' )"),
    )
    .unwrap();
    fs::write(
        repo.join("src/use.ts"),
        "import { run } from './model';\nexport function main(): void { run( 'x' ); }\nmain();\n",
    )
    .unwrap();
    let changes = detect_api_changes_from_worktree(repo);
    assert_eq!(
        changes
            .modified
            .iter()
            .filter(|change| change.name == "run")
            .count(),
        1,
        "{changes:?}"
    );
    assert!(
        !changes
            .modified_closed_in_diff
            .iter()
            .any(|change| change.name == "run"),
        "{changes:?}"
    );
}

#[test]
fn detect_api_changes_ts_namespace_only_change_does_not_change_root_signature() {
    for (before, after) in [
        (
            "export function run(value: number): void {}",
            "export function run(value: number, extra: boolean): void {}",
        ),
        (
            "export interface run { value: number }",
            "export interface run { value: string }",
        ),
        (
            "export type run = { value: number };",
            "export type run = { value: string };",
        ),
        ("export const run = 1;", "export const run = 'nested';"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        init_git_repo_for_test(repo);
        let root = "export function run(value: string): void {}\n";
        git_commit_files(
            repo,
            &[
                (
                    "src/model.ts",
                    &format!("{root}namespace N {{ {before} }}\n"),
                ),
                ("src/use.ts", "import { run } from './model';\nrun('x');\n"),
            ],
            "initial",
        );
        fs::write(
            repo.join("src/model.ts"),
            format!("{root}namespace N {{ {after} }}\n"),
        )
        .unwrap();
        let changes = detect_api_changes_from_worktree(repo);
        assert!(
            !changes.modified.iter().any(|change| change.name == "run"),
            "{changes:?}"
        );
        assert!(
            !changes
                .modified_closed_in_diff
                .iter()
                .any(|change| change.name == "run"),
            "{changes:?}"
        );
    }
}

fn type_member_diff_files(repo: &std::path::Path) -> Vec<crate::models::impact::DiffFile> {
    let output = Command::new("git")
        .args(["diff", "--unified=0", "HEAD", "--", "src/model.ts"])
        .current_dir(repo)
        .output()
        .expect("git diff");
    assert!(output.status.success());
    crate::engine::diff::parse_unified_diff(
        std::str::from_utf8(&output.stdout).expect("utf-8 diff"),
    )
}

#[test]
fn detect_api_changes_ts_type_members_ignore_layout_and_classify_optional_additions() {
    let cases = [
        (
            "inline alias optional",
            "export type Shape = { theme: string };\n",
            "export type Shape = { theme: string; fontSize?: number };\n",
            true,
        ),
        (
            "multiline alias optional",
            "export type Shape = {\n  theme: string;\n};\n",
            "export type Shape = {\n  theme: string;\n  fontSize?: number;\n};\n",
            true,
        ),
        (
            "inline interface optional",
            "export interface Shape { theme: string }\n",
            "export interface Shape { theme: string; fontSize?: number }\n",
            true,
        ),
        (
            "multiline interface optional",
            "export interface Shape {\n  theme: string;\n}\n",
            "export interface Shape {\n  theme: string;\n  fontSize?: number;\n}\n",
            true,
        ),
        (
            "inline alias type change",
            "export type Shape = { theme: string };\n",
            "export type Shape = { theme: number };\n",
            false,
        ),
        (
            "multiline alias type change",
            "export type Shape = {\n  theme: string;\n};\n",
            "export type Shape = {\n  theme: number;\n};\n",
            false,
        ),
        (
            "required member addition",
            "export type Shape = { theme: string };\n",
            "export type Shape = { theme: string; fontSize: number };\n",
            false,
        ),
        (
            "member removal",
            "export type Shape = { theme: string; fontSize?: number };\n",
            "export type Shape = { theme: string };\n",
            false,
        ),
        (
            "optional becomes required",
            "export interface Shape { theme?: string }\n",
            "export interface Shape { theme: string }\n",
            false,
        ),
        (
            "interface member type change",
            "export interface Shape {\n  theme: string;\n}\n",
            "export interface Shape {\n  theme: number;\n}\n",
            false,
        ),
        (
            "type parameter change",
            "export type Shape<T> = { theme: T };\n",
            "export type Shape<T extends string> = { theme: T; fontSize?: number };\n",
            false,
        ),
        (
            "opaque intersection stays blocking",
            "export type Shape = Base & { theme: string };\n",
            "export type Shape = Base & { theme: string; fontSize?: number };\n",
            false,
        ),
        (
            "optional method addition",
            "export interface Shape { theme: string }\n",
            "export interface Shape { theme: string; resize?(): void }\n",
            true,
        ),
        (
            "required method addition",
            "export interface Shape { theme: string }\n",
            "export interface Shape { theme: string; resize(): void }\n",
            false,
        ),
        (
            "index signature addition",
            "export interface Shape { theme: string }\n",
            "export interface Shape { theme: string; [key: string]: string }\n",
            false,
        ),
        (
            "call signature addition",
            "export interface Shape { theme: string }\n",
            "export interface Shape { theme: string; (): void }\n",
            false,
        ),
        (
            "readonly change",
            "export interface Shape { theme: string }\n",
            "export interface Shape { readonly theme: string; fontSize?: number }\n",
            false,
        ),
        (
            "documented optional addition",
            "export interface Shape { theme: string }\n",
            "export interface Shape { theme: string; /** Units */ fontSize?: number }\n",
            true,
        ),
        (
            "duplicate optional property",
            "export interface Shape { theme: string }\n",
            "export interface Shape { theme: string; theme?: number }\n",
            false,
        ),
        (
            "optional overload of existing method",
            "export interface Shape { resize(): void }\n",
            "export interface Shape { resize(): void; resize?(size: number): void }\n",
            false,
        ),
        (
            "call overload order change",
            "export interface Shape { (value: string): 'text'; (value: any): 'other' }\n",
            "export interface Shape { (value: any): 'other'; (value: string): 'text' }\n",
            false,
        ),
        (
            "method overload order change",
            "export interface Shape { read(value: string): 'text'; read(value: any): 'other' }\n",
            "export interface Shape { read(value: any): 'other'; read(value: string): 'text' }\n",
            false,
        ),
    ];
    for (label, before, after, compatible) in cases {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        init_git_repo_for_test(repo);
        git_commit_files(
            repo,
            &[
                ("src/model.ts", before),
                (
                    "src/use.ts",
                    "import type { Shape } from './model';\nexport function read(shape: Shape) { return shape.theme; }\n",
                ),
            ],
            "initial",
        );
        fs::write(repo.join("src/model.ts"), after).expect("write");
        let diff_files = type_member_diff_files(repo);
        if label.starts_with("multiline") {
            assert!(
                diff_files[0].hunks.iter().all(|hunk| hunk.old_start > 1),
                "{label}: the declaration line must be outside the changed hunk"
            );
        }
        let changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);
        assert_eq!(
            changes
                .compatible_modified
                .iter()
                .any(|change| change.name == "Shape" && change.reason == "optional_type_members"),
            compatible,
            "{label}: {changes:?}"
        );
        assert_eq!(
            changes.modified.iter().any(|change| change.name == "Shape"),
            !compatible,
            "{label}: {changes:?}"
        );
    }
}

#[test]
fn optional_member_addition_checks_all_nullable_return_values() {
    let before = "export interface Chip { weight: number }\n";
    let after = "export interface Chip { weight: number; amber?: boolean }\n";
    for (ty, body, compatible) in [
        ("Chip | null", "return { weight: 2 };", true),
        (
            "null | Chip",
            "return ready ? null : ({ weight: 2 });",
            true,
        ),
        (
            "Chip | null",
            "if (ready) return null; return { weight: 2 };",
            true,
        ),
        (
            "Chip | null",
            "const raw = { weight: 2, amber: 17 }; return ready ? raw : null;",
            false,
        ),
        ("Chip | { extra: string }", "return { weight: 2 };", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        init_git_repo_for_test(repo);
        let reader = format!(
            "import type {{ Chip }} from './model';\nexport function weigh(ready: boolean): {ty} {{ {body} }}\n"
        );
        git_commit_files(
            repo,
            &[("src/model.ts", before), ("src/reader.ts", &reader)],
            "base",
        );
        fs::write(repo.join("src/model.ts"), after).unwrap();
        let api = detect_api_changes(
            repo.to_str().unwrap(),
            "HEAD",
            &type_member_diff_files(repo),
        );
        assert_eq!(
            api.compatible_modified
                .iter()
                .any(|change| change.name == "Chip" && change.reason == "optional_type_members"),
            compatible,
            "{ty} {body}: {api:?}"
        );
        assert_eq!(
            api.modified.iter().any(|change| change.name == "Chip"),
            !compatible,
            "{ty} {body}: {api:?}"
        );
    }
}

#[test]
fn optional_member_addition_checks_array_annotation_elements() {
    let before = "export interface Entry { readonly name: string }\n";
    let after = "export interface Entry { readonly name: string; readonly label?: string }\n";
    let array_global =
        "interface Array<T> { check: T extends { label?: number } ? true : never }\n";
    // 依存・インストールしたパッケージ・JS の型検査を持つ構成では、読み込まれる型定義や JSDoc が
    // 配列の型を拡張・観測し得る。
    let dependencies = r#"{"private":true,"dependencies":{"left-pad":"1.3.0"}}"#;
    let observer = "/** @typedef {typeof import(\"./reader\")} M */\n/** @type {Record<keyof M[keyof M][number], true>} */\nexport const keys = { name: true };\n";
    let check_js = r#"{"compilerOptions":{"allowJs":true,"checkJs":true}}"#;
    let single = "export const ONE: Entry = { name: 'a' };";
    let array = "export const ENTRIES: readonly Entry[] = [{ name: 'a' }];";
    // (reader.ts の利用, 足すファイル, 互換か)
    type Case<'a> = (&'a str, &'a [(&'a str, &'a str)], bool);
    let cases: [Case; 53] = [
        (array, &[], true),
        (
            "export const ENTRIES: Entry[] = [{ name: 'a' }, /* b */ { name: 'b' }];",
            &[],
            true,
        ),
        (
            "export const ENTRIES: ReadonlyArray<Entry> = [{ name: 'a' }];",
            &[],
            true,
        ),
        ("export const ENTRIES: Array<Entry> = [];", &[], true),
        (
            "const entries: readonly Entry[] = [{ name: 'a' }];",
            &[],
            true,
        ),
        (
            "export const ENTRIES: readonly Entry[] = [{ name: 'a', label: 'b' }];",
            &[],
            false,
        ),
        (
            "const raw = { name: 'a', label: 1 };\nexport const ENTRIES: readonly Entry[] = [raw];",
            &[],
            false,
        ),
        (
            "const raw = [{ name: 'a', label: 1 }];\nexport const ENTRIES: readonly Entry[] = [...raw];",
            &[],
            false,
        ),
        (
            "const raw = { label: 1 };\nexport const ENTRIES: readonly Entry[] = [{ name: 'a', ...raw }];",
            &[],
            false,
        ),
        (
            "const raw = [{ name: 'a', label: 1 }];\nexport const ENTRIES: readonly Entry[] = raw;",
            &[],
            false,
        ),
        (
            "export let ENTRIES: readonly Entry[] = [{ name: 'a' }];",
            &[],
            false,
        ),
        (
            "type ReadonlyArray<T> = \"label\" extends keyof T ? never : readonly T[];\nexport const ENTRIES: ReadonlyArray<Entry> = [{ name: 'a' }];",
            &[],
            false,
        ),
        (
            "export const ENTRIES: readonly Entry[] = [{ name: 'a' }, , { name: 'b' }];",
            &[],
            false,
        ),
        (
            "export const ENTRIES: readonly Entry[] = [{ name: 'a' },];",
            &[],
            true,
        ),
        (
            "void globalThis.Math;\nexport const ENTRIES: ReadonlyArray<Entry> = [{ name: 'a' }];",
            &[],
            true,
        ),
        (
            "type Other = globalThis.Array<string>;\nexport const ENTRIES: Array<Entry> = [{ name: 'a' }];",
            &[],
            true,
        ),
        (
            "export const ENTRIES: Entry[] = [{ name: 'a' }];",
            &[("src/global.d.ts", array_global)],
            false,
        ),
        (
            "export const ENTRIES: Entry[] = [{ name: 'a' }];",
            &[(
                "src/global.d.ts",
                "interface Lookup<T> { check: T extends { label?: number } ? true : never }\n",
            )],
            true,
        ),
        // JS のファイルがあれば、設定 (`tsc -p` で選ぶものを含む) によっては JSDoc の
        // `typeof import("…")` が名前を書かずに要素の型を観測し得る。
        (array, &[("src/observer.js", observer)], false),
        (array, &[("package.json", dependencies)], false),
        (single, &[("package.json", dependencies)], true),
        (
            array,
            &[("node_modules/helper/index.d.ts", "export {};\n")],
            false,
        ),
        (
            single,
            &[("node_modules/helper/index.d.ts", "export {};\n")],
            true,
        ),
        (
            array,
            &[(
                "tsconfig.json",
                r#"{"compilerOptions":{"strict":true,"lib":["es2022"]}}"#,
            )],
            true,
        ),
        (single, &[("tsconfig.json", check_js)], true),
        // reference・相対でない指定子 (classic の解決は祖先のファイルに当たる)・package.json の
        // 入口・走査の外のソースは、解析するソースの外をプログラムに入れ得る。
        (
            array,
            &[(
                "src/extra.ts",
                "/// <reference path=\"./model.ts\" />\nexport {};\n",
            )],
            false,
        ),
        (
            array,
            &[(
                "src/extra.ts",
                "import type { Tag } from \"helper\";\nexport type Alias = Tag;\n",
            )],
            false,
        ),
        (
            array,
            &[(
                "package.json",
                r#"{"private":true,"types":"./src/model.ts"}"#,
            )],
            false,
        ),
        (
            array,
            &[
                (
                    "src/proxy/package.json",
                    r#"{"private":true,"types":"../reader.ts"}"#,
                ),
                ("src/proxy/index.ts", "export {};\n"),
            ],
            false,
        ),
        (array, &[("package.json", r#"{"private":true}"#)], true),
        (
            array,
            &[(".hidden/extra.ts", "export const extra = 1;\n")],
            false,
        ),
        // import / export の無い `.d.mts`・`.mts` (`moduleDetection: "legacy"`) と、
        // `export as namespace` だけの宣言ファイルも、トップレベルの宣言が大域に入る。
        (
            "export const ENTRIES: ReadonlyArray<Entry> = [];",
            &[(
                "src/env.d.mts",
                "interface ReadonlyArray<T extends { name: string; label?: number }> {}\n",
            )],
            false,
        ),
        (
            "export const ENTRIES: ReadonlyArray<Entry> = [];",
            &[(
                "src/env.mts",
                "interface ReadonlyArray<T extends { name: string; label?: number }> {}\n",
            )],
            false,
        ),
        (
            "export const ENTRIES: ReadonlyArray<Entry> = [];",
            &[(
                "src/env.d.ts",
                "export as namespace Env;\ninterface ReadonlyArray<T extends { name: string; label?: number }> {}\n",
            )],
            false,
        ),
        (
            single,
            &[("src/env.d.mts", "interface Object { label: number }\n")],
            false,
        ),
        // 重複したキーは、TypeScript が前の値も効かせ得るので、設定を監査できない。
        (
            array,
            &[(
                "tsconfig.json",
                r#"{"compilerOptions":{"strict":true},"compilerOptions":{"noEmit":true}}"#,
            )],
            false,
        ),
        // 宣言ファイルの初期化子は型検査されず、`export as namespace` で大域から読まれ得る。
        (
            single,
            &[(
                "src/catalog.d.ts",
                "import type { Entry } from './model';\nexport const CATALOG: Entry = { name: 'a' };\n",
            )],
            false,
        ),
        (
            array,
            &[(
                "src/catalog.d.ts",
                "import type { Entry } from './model';\nexport const CATALOG: readonly Entry[] = [{ name: 'a' }];\n",
            )],
            false,
        ),
        // 入れ子の package.json (名前と版が同じなら宣言が転送される) と、大文字の `Package.json`。
        (
            array,
            &[("src/lib/package.json", r#"{"private":true}"#)],
            false,
        ),
        (
            single,
            &[("src/lib/package.json", r#"{"private":true}"#)],
            true,
        ),
        (
            array,
            &[(
                "Package.json",
                r#"{"private":true,"types":"./src/model.ts"}"#,
            )],
            false,
        ),
        // `.git` は glob・8.3 の別名・`typeRoots`・`${configDir}` を通しても読ませない。
        (
            array,
            &[("tsconfig.json", r#"{"include":["src",".g?t/*.ts"]}"#)],
            false,
        ),
        (
            single,
            &[("tsconfig.json", r#"{"include":["src",".g?t/*.ts"]}"#)],
            false,
        ),
        (
            array,
            &[(
                "tsconfig.json",
                r#"{"files":["src/model.ts","src/reader.ts","GIT~1/check.ts"]}"#,
            )],
            false,
        ),
        (
            array,
            &[(
                "tsconfig.json",
                r#"{"compilerOptions":{"typeRoots":[".git/types"]}}"#,
            )],
            false,
        ),
        (
            array,
            &[(
                "tsconfig.json",
                r#"{"files":["${configDir}/src/model.ts","${configDir}/src/reader.ts","${configDir}/.git/check.ts"]}"#,
            )],
            false,
        ),
        // 同じ指定子に当たり得るパスと、TS の拡張子を書いた指定子は、解決が食い違い得る。
        (
            array,
            &[
                ("src/catalog.ts", "export {};\n"),
                ("src/catalog/index.ts", "export {};\n"),
            ],
            false,
        ),
        (
            array,
            &[
                ("src/catalog.ts", "export {};\n"),
                ("src/catalog.d.ts", "export {};\n"),
            ],
            false,
        ),
        // `typeRoots` の下の `types` のパスと、U+2028 で終わる `//` のコメントの後の重複したキー。
        (
            array,
            &[(
                "tsconfig.json",
                r#"{"compilerOptions":{"typeRoots":["."],"types":["src/.git/guard"]}}"#,
            )],
            false,
        ),
        (
            array,
            &[(
                "tsconfig.json",
                "{\"files\":[\"src/model.ts\",\"src/reader.ts\"], // note\u{2028}\"files\":[\"src/model.ts\"]\n}",
            )],
            false,
        ),
        (
            single,
            &[(
                "src/catalog.d.ts",
                "import type { Entry } from './model';\nexport function make(): Entry { return { name: 'a' }; }\n",
            )],
            false,
        ),
        (
            array,
            &[
                ("src/tag.ts", "export type Tag = string;\n"),
                (
                    "src/extra.ts",
                    "import type { Tag } from './tag.ts';\nexport type Alias = Tag;\n",
                ),
            ],
            false,
        ),
        (
            array,
            &[
                ("src/tag.ts", "export type Tag = string;\n"),
                (
                    "src/extra.ts",
                    "import type { Tag } from './tag';\nexport type Alias = Tag;\n",
                ),
            ],
            true,
        ),
    ];
    for (usage, extras, compatible) in cases {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        init_git_repo_for_test(repo);
        let reader = format!("import type {{ Entry }} from './model';\n{usage}\n");
        let mut files = vec![("src/model.ts", before), ("src/reader.ts", reader.as_str())];
        files.extend_from_slice(extras);
        git_commit_files(repo, &files, "base");
        fs::write(repo.join("src/model.ts"), after).unwrap();
        let api = detect_api_changes(
            repo.to_str().unwrap(),
            "HEAD",
            &type_member_diff_files(repo),
        );
        assert_eq!(
            api.compatible_modified
                .iter()
                .any(|change| change.name == "Entry" && change.reason == "optional_type_members"),
            compatible,
            "{usage} {extras:?}: {api:?}"
        );
        assert_eq!(
            api.modified.iter().any(|change| change.name == "Entry"),
            !compatible,
            "{usage} {extras:?}: {api:?}"
        );
    }
}

/// 祖先の TypeScript の設定 (`files`・`include` で外のファイルを入れ得る) がある構成では、配列の
/// 型注釈を値を作る箇所に数えない。単独の値の証明は従来どおり。
#[test]
fn optional_member_addition_array_annotations_require_no_ancestor_project_config() {
    let before = "export interface Entry { readonly name: string }\n";
    let after = "export interface Entry { readonly name: string; readonly label?: string }\n";
    for (usage, compatible) in [
        (
            "export const ENTRIES: readonly Entry[] = [{ name: 'a' }];",
            false,
        ),
        ("export const ONE: Entry = { name: 'a' };", true),
    ] {
        let outer = tempfile::tempdir().unwrap();
        // 既存の監査が受け入れる (解析するディレクトリの中だけを含める) 祖先の設定。
        fs::write(
            outer.path().join("tsconfig.json"),
            r#"{"include":["repo/src"]}"#,
        )
        .unwrap();
        let repo = outer.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        init_git_repo_for_test(&repo);
        let reader = format!("import type {{ Entry }} from './model';\n{usage}\n");
        git_commit_files(
            &repo,
            &[("src/model.ts", before), ("src/reader.ts", &reader)],
            "base",
        );
        fs::write(repo.join("src/model.ts"), after).unwrap();
        let api = detect_api_changes(
            repo.to_str().unwrap(),
            "HEAD",
            &type_member_diff_files(&repo),
        );
        assert_eq!(
            api.compatible_modified
                .iter()
                .any(|change| change.name == "Entry" && change.reason == "optional_type_members"),
            compatible,
            "{usage}: {api:?}"
        );
        assert_eq!(
            api.modified.iter().any(|change| change.name == "Entry"),
            !compatible,
            "{usage}: {api:?}"
        );
    }
}

/// 値を作る object リテラルは旧型が宣言したキーだけを持ち、関数の値で `this` を使わない。メンバーの
/// 無い型に最初の任意項目を足すと余剰プロパティの検査が始まり、`this` は変更後の型のキーを観測する。
#[test]
fn optional_member_addition_rejects_new_weak_types_and_this_observers() {
    let empty = (
        "export interface Entry {}\n",
        "export interface Entry { readonly label?: string }\n",
    );
    let method = (
        "export interface Entry { run(): void }\n",
        "export interface Entry { run(): void; label?: string }\n",
    );
    let observer = "function () { const keys: Record<keyof typeof this, true> = { run: true }; }";
    let cases = [
        (
            empty,
            "export const ONE: Entry = { name: 'a' };".to_owned(),
            false,
        ),
        (
            empty,
            "export const ENTRIES: readonly Entry[] = [{ name: 'a' }];".to_owned(),
            false,
        ),
        (
            empty,
            "export function make(): Entry { return { name: 'a' }; }".to_owned(),
            false,
        ),
        (empty, "export const ONE: Entry = {};".to_owned(), true),
        (
            empty,
            "export const ENTRIES: readonly Entry[] = [{}];".to_owned(),
            true,
        ),
        (
            method,
            format!("export const ONE: Entry = {{ run: {observer} }};"),
            false,
        ),
        (
            method,
            format!("export const ENTRIES: Entry[] = [{{ run: {observer} }}];"),
            false,
        ),
        (
            method,
            "export const ONE: Entry = { run: function () {} };".to_owned(),
            true,
        ),
        (
            method,
            "export const ENTRIES: Entry[] = [{ run: () => undefined }];".to_owned(),
            true,
        ),
    ];
    for ((before, after), usage, compatible) in cases {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        init_git_repo_for_test(repo);
        let reader = format!("import type {{ Entry }} from './model';\n{usage}\n");
        git_commit_files(
            repo,
            &[("src/model.ts", before), ("src/reader.ts", &reader)],
            "base",
        );
        fs::write(repo.join("src/model.ts"), after).unwrap();
        let api = detect_api_changes(
            repo.to_str().unwrap(),
            "HEAD",
            &type_member_diff_files(repo),
        );
        assert_eq!(
            api.compatible_modified
                .iter()
                .any(|change| change.name == "Entry" && change.reason == "optional_type_members"),
            compatible,
            "{before}{usage}: {api:?}"
        );
        assert_eq!(
            api.modified.iter().any(|change| change.name == "Entry"),
            !compatible,
            "{before}{usage}: {api:?}"
        );
    }
}

#[test]
fn optional_member_addition_on_one_discriminated_union_arm() {
    let before = "export type Firing =\n  | { readonly glazed: true; readonly coats: number }\n  | { readonly glazed: false; readonly cone: number };\n";
    let after = before.replace(
        "coats: number",
        "coats: number; readonly speckled?: boolean",
    );
    let ok = "export const tile: Firing = { glazed: true, coats: 2 };";
    for (model, usage, compatible) in [
        (after.clone(), ok, true),
        (
            after.clone(),
            "export const tile: Firing = { glazed: false, cone: 3 };",
            true,
        ),
        (
            after.clone(),
            "const raw = { glazed: true as const, coats: 2, speckled: 9 }; export const tile: Firing = raw;",
            false,
        ),
        (after.clone(), "export type Keys = keyof Firing;", false),
        (after.replace("speckled?", "speckled"), ok, false),
        (after.replace("glazed: false", "glazed: true"), ok, false),
        (
            format!(
                "{} | {{ glazed: number }};\n",
                after.trim_end().trim_end_matches(';')
            ),
            ok,
            false,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        init_git_repo_for_test(repo);
        let reader = format!("import type {{ Firing }} from './model';\n{usage}\n");
        git_commit_files(
            repo,
            &[("src/model.ts", before), ("src/reader.ts", &reader)],
            "base",
        );
        fs::write(repo.join("src/model.ts"), &model).unwrap();
        let api = detect_api_changes(
            repo.to_str().unwrap(),
            "HEAD",
            &type_member_diff_files(repo),
        );
        assert_eq!(
            api.compatible_modified
                .iter()
                .any(|change| change.name == "Firing" && change.reason == "optional_type_members"),
            compatible,
            "{model}{usage}: {api:?}"
        );
        assert_eq!(
            api.modified.iter().any(|change| change.name == "Firing"),
            !compatible,
            "{model}{usage}: {api:?}"
        );
    }
}

#[test]
fn detect_api_changes_ts_type_members_layout_only_change_is_unchanged() {
    let cases = [
        (
            "line layout and trailing separator",
            "export type Shape = { theme: string };\n",
            "export type Shape = {\n  theme: string\n};\n",
        ),
        (
            "member order and separators",
            "export type Shape = { theme: string; size?: number };\n",
            "export type Shape = { size?: number, theme: string };\n",
        ),
        (
            "interface member order",
            "export interface Shape { theme: string; size?: number }\n",
            "export interface Shape { size?: number; theme: string }\n",
        ),
    ];
    for (label, before, after) in cases {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        init_git_repo_for_test(repo);
        git_commit_files(
            repo,
            &[
                ("src/model.ts", before),
                (
                    "src/use.ts",
                    "import type { Shape } from './model';\nexport function read(shape: Shape) { return shape.theme; }\n",
                ),
            ],
            "initial",
        );
        fs::write(repo.join("src/model.ts"), after).expect("write");
        let diff_files = type_member_diff_files(repo);
        let changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);
        assert!(
            changes.modified.is_empty()
                && changes.modified_closed_in_diff.is_empty()
                && changes.compatible_modified.is_empty()
                && changes.type_annotation_changes.is_empty(),
            "{label}: layout alone must not change the API: {changes:?}"
        );
    }
}

#[test]
fn detect_api_changes_ts_malformed_optional_member_is_not_compatible() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);
    git_commit_files(
        repo,
        &[
            ("src/model.ts", "export interface Shape { theme: string }\n"),
            (
                "src/use.ts",
                "import type { Shape } from './model';\nexport function read(shape: Shape) { return shape.theme; }\n",
            ),
        ],
        "initial",
    );
    let malformed = "export interface Shape { theme: string; size?: }\n";
    let tree = crate::engine::parser::parse_source(
        malformed.as_bytes(),
        crate::language::LangId::Typescript,
    )
    .expect("parse");
    assert!(tree.root_node().has_error());
    fs::write(repo.join("src/model.ts"), malformed).expect("write");
    let changes = detect_api_changes_from_worktree(repo);
    assert!(
        changes.compatible_modified.is_empty(),
        "malformed source cannot prove compatibility: {changes:?}"
    );
}

/// TSX 関数コンポーネントの destructured props に optional prop を追加するだけの
/// React 後方互換変更は api.mod に出してはならない (Issue
/// 引数なし TS/TSX 関数に、`= {}` default 付きの destructured props を追加する
/// 後方互換変更は api.mod に出してはならない (Issue
/// 2026-05-28-meet-virtual-you-frontend-modernize 対応)。
#[test]
fn detect_api_changes_tsx_no_args_to_destructured_with_default_value_not_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);

    let src_dir = repo.join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");

    let before = concat!(
        "export function TemplateManager() {\n",
        "  return null;\n",
        "}\n"
    );
    fs::write(src_dir.join("TemplateManager.tsx"), before).expect("write before");
    assert!(
        Command::new("git")
            .args(["add", "src/TemplateManager.tsx"])
            .current_dir(repo)
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(repo)
            .status()
            .expect("git commit")
            .success()
    );

    // 引数なし → destructured props + `= {}` default 付き (省略可能)
    let after = concat!(
        "interface TemplateManagerProps {\n",
        "  onSaved?: (message: string) => void;\n",
        "}\n",
        "export function TemplateManager({ onSaved }: TemplateManagerProps = {}) {\n",
        "  onSaved?.(\"ok\");\n",
        "  return null;\n",
        "}\n"
    );
    fs::write(src_dir.join("TemplateManager.tsx"), after).expect("write after");

    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/TemplateManager.tsx".to_string(),
        new_path: "src/TemplateManager.tsx".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 3,
            new_start: 1,
            new_count: 7,
        }],
        deleted_old_source: None,
    }];

    let api_changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);

    let mod_names: Vec<&str> = api_changes
        .modified
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(
        !mod_names.contains(&"TemplateManager"),
        "default `= {{}}` 付きの destructured props 追加は api.mod に出してはならない。got: {mod_names:?}"
    );
}

/// 引数なし TS/TSX 関数に、destructured props を追加 (default なし) するが
/// 型注釈の `interface` が同一ファイル内で全 optional な場合、省略可能と
/// 判定して api.mod に出してはならない。
#[test]
fn detect_api_changes_tsx_no_args_to_destructured_with_all_optional_interface_not_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);

    let src_dir = repo.join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");

    let before = concat!(
        "export function SpeakerNameSetting() {\n",
        "  return null;\n",
        "}\n"
    );
    fs::write(src_dir.join("SpeakerNameSetting.tsx"), before).expect("write before");
    assert!(
        Command::new("git")
            .args(["add", "src/SpeakerNameSetting.tsx"])
            .current_dir(repo)
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(repo)
            .status()
            .expect("git commit")
            .success()
    );

    // 引数なし → destructured props + 同一ファイル内 interface (全 optional)
    let after = concat!(
        "interface SpeakerNameSettingProps {\n",
        "  onSaved?: (message: string) => void;\n",
        "}\n",
        "export function SpeakerNameSetting({ onSaved }: SpeakerNameSettingProps) {\n",
        "  onSaved?.(\"ok\");\n",
        "  return null;\n",
        "}\n"
    );
    fs::write(src_dir.join("SpeakerNameSetting.tsx"), after).expect("write after");

    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/SpeakerNameSetting.tsx".to_string(),
        new_path: "src/SpeakerNameSetting.tsx".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 3,
            new_start: 1,
            new_count: 7,
        }],
        deleted_old_source: None,
    }];

    let api_changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);

    let mod_names: Vec<&str> = api_changes
        .modified
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(
        !mod_names.contains(&"SpeakerNameSetting"),
        "同一ファイル内 interface が全 optional なら destructured props 追加は api.mod に出してはならない。got: {mod_names:?}"
    );
}

/// 引数なし TS/TSX 関数に、destructured props を追加 (default なし) し、型注釈の
/// inline object type に required field を含む場合は破壊的変更として
/// api.mod に残すべき (副作用回帰防止)。
#[test]
fn detect_api_changes_tsx_no_args_to_destructured_with_required_field_is_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);

    let src_dir = repo.join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");

    let before = concat!(
        "export function widget() {\n",
        "  return null;\n",
        "}\n",
        "export function caller() { return widget(); }\n"
    );
    fs::write(src_dir.join("widget.ts"), before).expect("write before");
    fs::write(
        src_dir.join("user.ts"),
        "import { widget } from './widget';\nexport const x = widget();\n",
    )
    .expect("write user");
    assert!(
        Command::new("git")
            .args(["add", "src/widget.ts", "src/user.ts"])
            .current_dir(repo)
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(repo)
            .status()
            .expect("git commit")
            .success()
    );

    // 引数なし → required field を含む inline object type の destructured props
    let after = concat!(
        "export function widget({ name }: { name: string }) {\n",
        "  return name;\n",
        "}\n",
        "export function caller() { return widget({ name: \"x\" }); }\n"
    );
    fs::write(src_dir.join("widget.ts"), after).expect("write after");

    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/widget.ts".to_string(),
        new_path: "src/widget.ts".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 4,
            new_start: 1,
            new_count: 4,
        }],
        deleted_old_source: None,
    }];

    let api_changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);

    let mod_names: Vec<&str> = api_changes
        .modified
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(
        mod_names.contains(&"widget"),
        "required field を持つ inline object type の destructured props 追加は api.mod に残すべき。got: {mod_names:?}"
    );
}

/// 引数なし TS/TSX 関数に、destructured props を追加 (default なし) し、型注釈が
/// import 型 (同一ファイル内に declaration なし) の場合は省略可能と断定できない
/// ため api.mod に残すべき (副作用回帰防止)。
#[test]
fn detect_api_changes_tsx_no_args_to_destructured_with_imported_type_is_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);

    let src_dir = repo.join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");

    let before = concat!(
        "export function widget() {\n",
        "  return null;\n",
        "}\n",
        "export function caller() { return widget(); }\n"
    );
    fs::write(src_dir.join("widget.ts"), before).expect("write before");
    fs::write(
        src_dir.join("user.ts"),
        "import { widget } from './widget';\nexport const x = widget();\n",
    )
    .expect("write user");
    assert!(
        Command::new("git")
            .args(["add", "src/widget.ts", "src/user.ts"])
            .current_dir(repo)
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(repo)
            .status()
            .expect("git commit")
            .success()
    );

    // 引数なし → 同一ファイルに declaration がない type identifier
    let after = concat!(
        "import type { WidgetProps } from './props';\n",
        "export function widget({ name }: WidgetProps) {\n",
        "  return name;\n",
        "}\n",
        "export function caller() { return widget({ name: \"x\" }); }\n"
    );
    fs::write(src_dir.join("widget.ts"), after).expect("write after");

    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/widget.ts".to_string(),
        new_path: "src/widget.ts".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 4,
            new_start: 1,
            new_count: 5,
        }],
        deleted_old_source: None,
    }];

    let api_changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);

    let mod_names: Vec<&str> = api_changes
        .modified
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(
        mod_names.contains(&"widget"),
        "import 型 (同ファイル内 declaration なし) の destructured props 追加は省略可能と断定できないので api.mod に残すべき。got: {mod_names:?}"
    );
}

/// TS 関数 destructured params の型注釈 (inline object type) で optional field の
/// 型を変更した場合 (`{ x?: string }` → `{ x?: number }`) は呼び出し側に見える
/// 型契約変更なので api.mod に残すべき。「省略可能 destructured を `()` と
/// 同一視する」過剰正規化を防ぐ codex 指摘 1 への回帰防止。
#[test]
fn detect_api_changes_tsx_optional_field_type_change_in_destructured_is_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);

    let src_dir = repo.join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");

    let before = concat!(
        "export function foo({ x }: { x?: string }): string {\n",
        "  return x ?? \"a\";\n",
        "}\n"
    );
    fs::write(src_dir.join("foo.ts"), before).expect("write before");
    fs::write(
        src_dir.join("caller.ts"),
        "import { foo } from './foo';\nexport const x = foo({ x: 'a' });\n",
    )
    .expect("write caller");
    assert!(
        Command::new("git")
            .args(["add", "src/foo.ts", "src/caller.ts"])
            .current_dir(repo)
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(repo)
            .status()
            .expect("git commit")
            .success()
    );

    // optional field の型変更 (string → number)
    let after = concat!(
        "export function foo({ x }: { x?: number }): string {\n",
        "  return String(x ?? 0);\n",
        "}\n"
    );
    fs::write(src_dir.join("foo.ts"), after).expect("write after");

    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/foo.ts".to_string(),
        new_path: "src/foo.ts".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 3,
            new_start: 1,
            new_count: 3,
        }],
        deleted_old_source: None,
    }];

    let api_changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);

    let mod_names: Vec<&str> = api_changes
        .modified
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(
        mod_names.contains(&"foo"),
        "optional field の型変更は呼び出し側型契約変更なので api.mod に残すべき。got: {mod_names:?}"
    );
}

/// `interface Props extends Base { ... }` で body のフィールドが全 optional でも、
/// base interface が required field を持つ可能性があるため省略可能扱いしない
/// (codex 指摘 2 への回帰防止)。
#[test]
fn detect_api_changes_tsx_interface_with_extends_clause_is_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);

    let src_dir = repo.join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");

    let before = concat!(
        "export function widget() {\n",
        "  return null;\n",
        "}\n",
        "export function caller() { return widget(); }\n"
    );
    fs::write(src_dir.join("widget.ts"), before).expect("write before");
    fs::write(
        src_dir.join("user.ts"),
        "import { widget } from './widget';\nexport const x = widget();\n",
    )
    .expect("write user");
    assert!(
        Command::new("git")
            .args(["add", "src/widget.ts", "src/user.ts"])
            .current_dir(repo)
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(repo)
            .status()
            .expect("git commit")
            .success()
    );

    // interface に extends を付けて props を追加 (body は optional だが base が不明)
    let after = concat!(
        "interface BaseProps {\n",
        "  required: string;\n",
        "}\n",
        "interface WidgetProps extends BaseProps {\n",
        "  optional?: number;\n",
        "}\n",
        "export function widget({ optional }: WidgetProps) {\n",
        "  return optional;\n",
        "}\n",
        "export function caller() { return widget({ required: \"x\" }); }\n"
    );
    fs::write(src_dir.join("widget.ts"), after).expect("write after");

    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/widget.ts".to_string(),
        new_path: "src/widget.ts".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 4,
            new_start: 1,
            new_count: 10,
        }],
        deleted_old_source: None,
    }];

    let api_changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);

    let mod_names: Vec<&str> = api_changes
        .modified
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(
        mod_names.contains(&"widget"),
        "extends 持ち interface は base 側の required field を否定できないので api.mod に残すべき。got: {mod_names:?}"
    );
}

/// 同名 interface declaration merge で、片方が required field を含む場合、
/// 全体としては省略可能ではないので api.mod に残すべき (codex 指摘 3 への
/// 回帰防止)。
#[test]
fn detect_api_changes_tsx_interface_merge_with_required_field_is_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);

    let src_dir = repo.join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");

    let before = concat!(
        "export function widget() {\n",
        "  return null;\n",
        "}\n",
        "export function caller() { return widget(); }\n"
    );
    fs::write(src_dir.join("widget.ts"), before).expect("write before");
    fs::write(
        src_dir.join("user.ts"),
        "import { widget } from './widget';\nexport const x = widget();\n",
    )
    .expect("write user");
    assert!(
        Command::new("git")
            .args(["add", "src/widget.ts", "src/user.ts"])
            .current_dir(repo)
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(repo)
            .status()
            .expect("git commit")
            .success()
    );

    // 同名 interface 宣言が 2 つあり、片方は optional のみ、もう片方は required あり
    let after = concat!(
        "interface WidgetProps {\n",
        "  optional?: number;\n",
        "}\n",
        "interface WidgetProps {\n",
        "  required: string;\n",
        "}\n",
        "export function widget({ optional }: WidgetProps) {\n",
        "  return optional;\n",
        "}\n",
        "export function caller() { return widget({ required: \"x\" }); }\n"
    );
    fs::write(src_dir.join("widget.ts"), after).expect("write after");

    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/widget.ts".to_string(),
        new_path: "src/widget.ts".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 4,
            new_start: 1,
            new_count: 10,
        }],
        deleted_old_source: None,
    }];

    let api_changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);

    let mod_names: Vec<&str> = api_changes
        .modified
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(
        mod_names.contains(&"widget"),
        "同名 interface merge で required field があれば省略可能ではないので api.mod に残すべき。got: {mod_names:?}"
    );
}

/// `"name?": string` のような string property name の `?` を optional マーカーと
/// 誤判定しないこと (codex 指摘 4 への回帰防止)。required field を含む型注釈
/// なので api.mod に残るべき。
#[test]
fn detect_api_changes_tsx_string_property_name_with_question_mark_is_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);

    let src_dir = repo.join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");

    let before = concat!(
        "export function widget() {\n",
        "  return null;\n",
        "}\n",
        "export function caller() { return widget(); }\n"
    );
    fs::write(src_dir.join("widget.ts"), before).expect("write before");
    fs::write(
        src_dir.join("user.ts"),
        "import { widget } from './widget';\nexport const x = widget();\n",
    )
    .expect("write user");
    assert!(
        Command::new("git")
            .args(["add", "src/widget.ts", "src/user.ts"])
            .current_dir(repo)
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(repo)
            .status()
            .expect("git commit")
            .success()
    );

    // string property name の中に `?` を含む required field を持つ inline object type
    let after = concat!(
        "export function widget(props: { \"name?\": string }) {\n",
        "  return props[\"name?\"];\n",
        "}\n",
        "export function caller() { return widget({ \"name?\": \"x\" }); }\n"
    );
    fs::write(src_dir.join("widget.ts"), after).expect("write after");

    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/widget.ts".to_string(),
        new_path: "src/widget.ts".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 4,
            new_start: 1,
            new_count: 4,
        }],
        deleted_old_source: None,
    }];

    let api_changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);

    let mod_names: Vec<&str> = api_changes
        .modified
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(
        mod_names.contains(&"widget"),
        "string property name `\"name?\"` の `?` は optional マーカーではなく required field のはず。api.mod に残すべき。got: {mod_names:?}"
    );
}

/// 旧関数が型注釈内に同名の call signature を含む場合でも、AST で旧 parameters を
/// 検査して誤判定しないこと (codex 指摘 5 への回帰防止)。旧 sig 文字列に
/// `foo()` という部分文字列が含まれても、実際の関数 foo は引数を取るので
/// api.mod に残るべき。
#[test]
fn detect_api_changes_tsx_old_signature_contains_inline_call_signature_is_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);

    let src_dir = repo.join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");

    // 旧: 引数あり (引数の型注釈に foo() という inline call signature を含む)
    let before = concat!(
        "export function foo(arg: { foo(): void }) {\n",
        "  arg.foo();\n",
        "}\n"
    );
    fs::write(src_dir.join("foo.ts"), before).expect("write before");
    fs::write(
        src_dir.join("user.ts"),
        "import { foo } from './foo';\nexport const x = foo({ foo: () => {} });\n",
    )
    .expect("write user");
    assert!(
        Command::new("git")
            .args(["add", "src/foo.ts", "src/user.ts"])
            .current_dir(repo)
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(repo)
            .status()
            .expect("git commit")
            .success()
    );

    // 新: 引数を destructured + 型注釈に optional のみの inline object に変更
    let after = concat!(
        "export function foo({ x }: { x?: string }) {\n",
        "  return x ?? \"a\";\n",
        "}\n"
    );
    fs::write(src_dir.join("foo.ts"), after).expect("write after");

    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/foo.ts".to_string(),
        new_path: "src/foo.ts".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 3,
            new_start: 1,
            new_count: 3,
        }],
        deleted_old_source: None,
    }];

    let api_changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);

    let mod_names: Vec<&str> = api_changes
        .modified
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(
        mod_names.contains(&"foo"),
        "旧関数が引数を取る場合は (型注釈内 call signature があっても) api.mod に残すべき。got: {mod_names:?}"
    );
}

/// ネストしたローカル同名関数を拾わないこと (codex 指摘 6 への回帰防止)。
/// 変更対象の exported 関数 widget は required props だが、関数内ネストに
/// 同名 widget があり optional だとしても、トップレベル限定の判定で
/// api.mod に残すべき。
#[test]
fn detect_api_changes_tsx_nested_local_function_does_not_override_top_level_is_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);

    let src_dir = repo.join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");

    let before = concat!(
        "export function widget() {\n",
        "  return null;\n",
        "}\n",
        "export function caller() { return widget(); }\n"
    );
    fs::write(src_dir.join("widget.ts"), before).expect("write before");
    fs::write(
        src_dir.join("user.ts"),
        "import { widget } from './widget';\nexport const x = widget();\n",
    )
    .expect("write user");
    assert!(
        Command::new("git")
            .args(["add", "src/widget.ts", "src/user.ts"])
            .current_dir(repo)
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(repo)
            .status()
            .expect("git commit")
            .success()
    );

    // 新: トップレベル widget は required props、ネスト widget は optional のみ
    let after = concat!(
        "export function widget({ required }: { required: string }) {\n",
        "  function widget({ optional }: { optional?: string }) {\n",
        "    return optional;\n",
        "  }\n",
        "  return widget({});\n",
        "}\n",
        "export function caller() { return widget({ required: \"x\" }); }\n"
    );
    fs::write(src_dir.join("widget.ts"), after).expect("write after");

    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/widget.ts".to_string(),
        new_path: "src/widget.ts".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 4,
            new_start: 1,
            new_count: 7,
        }],
        deleted_old_source: None,
    }];

    let api_changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);

    let mod_names: Vec<&str> = api_changes
        .modified
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(
        mod_names.contains(&"widget"),
        "トップレベル widget は required props なので、ネスト同名関数に惑わされず api.mod に残すべき。got: {mod_names:?}"
    );
}

/// TSX 関数コンポーネントの destructured props に optional prop を追加するだけの
/// React 後方互換変更は api.mod に出してはならない (Issue
/// 2026-05-28-api-mod-optional-props-additive 対応)。
#[test]
fn detect_api_changes_tsx_destructured_props_optional_addition_not_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);

    let src_dir = repo.join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");

    let before = concat!(
        "export interface Props { templates: string[]; onSelect: (s: string) => void; className?: string }\n",
        "export function PromptTemplateSelector({ templates, onSelect, className = \"\" }: Props) {\n",
        "  return templates;\n",
        "}\n"
    );
    fs::write(src_dir.join("Selector.tsx"), before).expect("write before");
    assert!(
        Command::new("git")
            .args(["add", "src/Selector.tsx"])
            .current_dir(repo)
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(repo)
            .status()
            .expect("git commit")
            .success()
    );

    // interface に optional prop を追加し、関数の destructure 受け取りも追加。
    // 型注釈 `: Props` 自体は不変。
    let after = concat!(
        "export interface Props { templates: string[]; onSelect: (s: string) => void; className?: string; useExistingContent?: boolean; onChange?: (v: boolean) => void }\n",
        "export function PromptTemplateSelector({ templates, onSelect, className = \"\", useExistingContent = false, onChange }: Props) {\n",
        "  return templates;\n",
        "}\n"
    );
    fs::write(src_dir.join("Selector.tsx"), after).expect("write after");

    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/Selector.tsx".to_string(),
        new_path: "src/Selector.tsx".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 4,
            new_start: 1,
            new_count: 4,
        }],
        deleted_old_source: None,
    }];

    let api_changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);

    let mod_names: Vec<&str> = api_changes
        .modified
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(
        !mod_names.contains(&"PromptTemplateSelector"),
        "TSX destructured params の optional 受け取り追加は api.mod に出してはならない。got: {mod_names:?}"
    );
}

/// TS 関数の destructured params のデフォルト値変更は signature 不変として扱う
/// (caller-visible な型契約ではなく binding 時の挙動変更)。
#[test]
fn detect_api_changes_typescript_destructured_default_value_change_not_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);

    let src_dir = repo.join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");

    let before = concat!(
        "export interface Opts { x?: number }\n",
        "export function foo({ x = 0 }: Opts) {\n",
        "  return x;\n",
        "}\n"
    );
    fs::write(src_dir.join("foo.ts"), before).expect("write before");
    assert!(
        Command::new("git")
            .args(["add", "src/foo.ts"])
            .current_dir(repo)
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(repo)
            .status()
            .expect("git commit")
            .success()
    );

    let after = concat!(
        "export interface Opts { x?: number }\n",
        "export function foo({ x = 42 }: Opts) {\n",
        "  return x;\n",
        "}\n"
    );
    fs::write(src_dir.join("foo.ts"), after).expect("write after");

    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/foo.ts".to_string(),
        new_path: "src/foo.ts".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 4,
            new_start: 1,
            new_count: 4,
        }],
        deleted_old_source: None,
    }];

    let api_changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);

    let mod_names: Vec<&str> = api_changes
        .modified
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(
        !mod_names.contains(&"foo"),
        "destructured params の default value 変更は api.mod に出してはならない。got: {mod_names:?}"
    );
}

/// TS 関数の positional 引数追加は destructure ではなく直接の呼び出し契約変更なので
/// api.mod に残す (destructure normalize の副作用回帰防止)。
#[test]
fn detect_api_changes_typescript_positional_param_added_is_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);

    let src_dir = repo.join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");

    let before = concat!(
        "export function foo(a: number): number {\n",
        "  return a;\n",
        "}\n",
        "export function bar() { return foo(1); }\n"
    );
    fs::write(src_dir.join("foo.ts"), before).expect("write before");
    // 他ファイルからの cross-file 参照を作って closed-in-diff で抑制されないようにする。
    fs::write(
        src_dir.join("caller.ts"),
        "import { foo } from './foo';\nexport const x = foo(1);\n",
    )
    .expect("write caller");
    assert!(
        Command::new("git")
            .args(["add", "src/foo.ts", "src/caller.ts"])
            .current_dir(repo)
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(repo)
            .status()
            .expect("git commit")
            .success()
    );

    let after = concat!(
        "export function foo(a: number, b: number): number {\n",
        "  return a + b;\n",
        "}\n",
        "export function bar() { return foo(1, 2); }\n"
    );
    fs::write(src_dir.join("foo.ts"), after).expect("write after");

    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/foo.ts".to_string(),
        new_path: "src/foo.ts".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 4,
            new_start: 1,
            new_count: 4,
        }],
        deleted_old_source: None,
    }];

    let api_changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);

    let mod_names: Vec<&str> = api_changes
        .modified
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(
        mod_names.contains(&"foo"),
        "positional 引数追加は destructure ではないので api.mod に残すべき。got: {mod_names:?}"
    );
}

/// TS 関数 destructured params の **inline object type** 注釈変更は signature 変更として
/// 残す (型注釈側は呼び出し側に見える契約)。destructure normalize が type_annotation
/// に踏み込まないことの回帰防止。
#[test]
fn detect_api_changes_typescript_inline_object_type_change_is_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);

    let src_dir = repo.join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");

    let before = concat!(
        "export function foo({ x }: { x: string }): string {\n",
        "  return x;\n",
        "}\n",
        "export function bar() { return foo({ x: 'a' }); }\n"
    );
    fs::write(src_dir.join("foo.ts"), before).expect("write before");
    fs::write(
        src_dir.join("caller.ts"),
        "import { foo } from './foo';\nexport const x = foo({ x: 'a' });\n",
    )
    .expect("write caller");
    assert!(
        Command::new("git")
            .args(["add", "src/foo.ts", "src/caller.ts"])
            .current_dir(repo)
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(repo)
            .status()
            .expect("git commit")
            .success()
    );

    // inline object type に required な y フィールドを追加 (breaking)
    let after = concat!(
        "export function foo({ x, y }: { x: string; y: number }): string {\n",
        "  return x + y;\n",
        "}\n",
        "export function bar() { return foo({ x: 'a', y: 1 }); }\n"
    );
    fs::write(src_dir.join("foo.ts"), after).expect("write after");

    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/foo.ts".to_string(),
        new_path: "src/foo.ts".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 4,
            new_start: 1,
            new_count: 4,
        }],
        deleted_old_source: None,
    }];

    let api_changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);

    let mod_names: Vec<&str> = api_changes
        .modified
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert!(
        mod_names.contains(&"foo"),
        "inline object type 注釈の構造変更は api.mod に残すべき。got: {mod_names:?}"
    );
}

/// 新規 export 型が同一ファイル内の型注釈からのみ参照される場合、api.add に載せつつ
/// 同一ファイル内の実利用参照数 (`refs_internal`) を添える。
///
/// api.add の抽出条件は「同一ファイル内の**呼び出し**参照が無い」+「同一 diff の他ファイル
/// からの実利用参照が無い」の合成で、TS の型注釈は呼び出しではないため条件に現れない。
/// 参照数を添えないと `refs` を別途実行するまで「同一ファイル内には参照がある」と分からず、
/// トリアージが「完全に未参照 = デッドコード」と読み違える
/// (Issue 2026-08-04-review-add-scope-naming)
#[test]
fn detect_api_changes_ts_new_export_type_counts_internal_annotation_refs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);

    git_commit_files(
        repo,
        &[
            (
                "module.ts",
                "export interface ShareRow {\n  id: string;\n}\n\nexport async function fetchShare(id: string): Promise<ShareRow[]> {\n  return [{ id }];\n}\n",
            ),
            (
                "caller.ts",
                "import { fetchShare } from \"./module\";\n\nexport async function render(id: string): Promise<number> {\n  const rows = await fetchShare(id);\n  return rows.length;\n}\n",
            ),
        ],
        "initial",
    );

    // 新: TypeObservation を追加し、同一ファイル内の型注釈 2 箇所 (ShareResult の
    // フィールド型 / const の型注釈) からのみ参照する。ShareResult は caller.ts が
    // import するため api.add には載らない (同一 diff 内の他ファイル参照あり)。
    fs::write(
        repo.join("module.ts"),
        "export interface ShareRow {\n  id: string;\n}\n\nexport interface TypeObservation {\n  at: string;\n}\n\nexport interface ShareResult {\n  rows: ShareRow[];\n  recentObservation: TypeObservation | null;\n}\n\nexport async function fetchShare(id: string): Promise<ShareResult> {\n  const recentObservation: TypeObservation | null = null;\n  return { rows: [{ id }], recentObservation };\n}\n",
    )
    .expect("write module.ts");
    fs::write(
        repo.join("caller.ts"),
        "import { fetchShare, type ShareResult } from \"./module\";\n\nexport async function render(id: string): Promise<number> {\n  const result: ShareResult = await fetchShare(id);\n  return result.rows.length;\n}\n",
    )
    .expect("write caller.ts");

    let diff_files = vec![
        crate::models::impact::DiffFile {
            old_path: "module.ts".to_string(),
            new_path: "module.ts".to_string(),
            hunks: vec![crate::models::impact::HunkInfo {
                old_start: 1,
                old_count: 7,
                new_start: 1,
                new_count: 17,
            }],
            deleted_old_source: None,
        },
        crate::models::impact::DiffFile {
            old_path: "caller.ts".to_string(),
            new_path: "caller.ts".to_string(),
            hunks: vec![crate::models::impact::HunkInfo {
                old_start: 1,
                old_count: 6,
                new_start: 1,
                new_count: 6,
            }],
            deleted_old_source: None,
        },
    ];

    let api = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);

    let observation = api
        .added
        .iter()
        .find(|s| s.name == "TypeObservation")
        .unwrap_or_else(|| panic!("TypeObservation は api.add に載るべき: {:?}", api.added));
    assert_eq!(
        observation.refs_internal, 2,
        "同一ファイル内の型注釈参照 2 件を数えるべき: {observation:?}"
    );
    assert!(
        !api.added.iter().any(|s| s.name == "ShareResult"),
        "他ファイルから import される ShareResult は api.add に載らない: {:?}",
        api.added
    );
}

#[test]
fn changed_js_ts_multiline_call_must_supply_new_required_parameter() {
    use crate::commands::tests::common::{
        detect_api_changes_from_worktree, git_commit_files, init_git_repo_for_test,
    };

    for (extension, before, after) in [
        (
            "ts",
            "export function render(name: string): string { return name; }\n",
            "export function render(name: string, color: string): string { return name + color; }\n",
        ),
        (
            "tsx",
            "export function render(name: string): string { return name; }\n",
            "export function render(name: string, color: string): string { return name + color; }\n",
        ),
        (
            "js",
            "export function render(name) { return name; }\n",
            "export function render(name, color) { return name + color; }\n",
        ),
    ] {
        for (label, call, should_close) in [
            ("missing", "render(\n  'new',\n)", false),
            ("supplied", "render(\n  'new',\n  'blue',\n)", true),
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let repo = dir.path();
            init_git_repo_for_test(repo);
            let definition = format!("lib.{extension}");
            let caller = format!("app.{extension}");
            let original_caller =
                "import { render } from './lib';\n\nconst value = render(\n  'old',\n);\n";
            git_commit_files(
                repo,
                &[
                    (definition.as_str(), before),
                    (caller.as_str(), original_caller),
                ],
                "initial",
            );
            std::fs::write(repo.join(&definition), after).expect("write definition");
            std::fs::write(
                repo.join(&caller),
                format!("import {{ render }} from './lib';\n\nconst value = {call};\n"),
            )
            .expect("write caller");

            let changes = detect_api_changes_from_worktree(repo);
            assert_eq!(
                changes
                    .modified_closed_in_diff
                    .iter()
                    .any(|change| change.name == "render"),
                should_close,
                "{extension} {label}: {changes:?}"
            );
            assert_eq!(
                changes
                    .modified
                    .iter()
                    .any(|change| change.name == "render"),
                !should_close,
                "{extension} {label}: {changes:?}"
            );
        }
    }
}

#[test]
fn changed_ts_call_arity_handles_single_line_namespace_rest_and_spread() {
    use crate::commands::tests::common::{
        detect_api_changes_from_worktree, git_commit_files, init_git_repo_for_test,
    };

    for (label, before_caller, new_definition, after_caller, should_close) in [
        (
            "single line missing",
            "import { render } from './lib';\nconst value = render('old');\n",
            "export function render(name: string, color: string): string { return name + color; }\n",
            "import { render } from './lib';\nconst value = render('new');\n",
            false,
        ),
        (
            "single line supplied",
            "import { render } from './lib';\nconst value = render('old');\n",
            "export function render(name: string, color: string): string { return name + color; }\n",
            "import { render } from './lib';\nconst value = render('new', 'blue');\n",
            true,
        ),
        (
            "namespace missing",
            "import * as lib from './lib';\nconst value = lib.render('old');\n",
            "export function render(name: string, color: string): string { return name + color; }\n",
            "import * as lib from './lib';\nconst value = lib.render('new');\n",
            false,
        ),
        (
            "namespace supplied",
            "import * as lib from './lib';\nconst value = lib.render('old');\n",
            "export function render(name: string, color: string): string { return name + color; }\n",
            "import * as lib from './lib';\nconst value = lib.render('new', 'blue');\n",
            true,
        ),
        (
            "generic call remains uncertain",
            "import { render } from './lib';\nconst value = render('old');\n",
            "export function render(name: string, color: string): string { return name + color; }\n",
            "import { render } from './lib';\nconst value = render<string>('new', 'blue');\n",
            false,
        ),
        (
            "parenthesized supplied",
            "import { render } from './lib';\nconst value = render('old');\n",
            "export function render(name: string, color: string): string { return name + color; }\n",
            "import { render } from './lib';\nconst value = (render)('new', 'blue');\n",
            true,
        ),
        (
            "optional call remains uncertain",
            "import { render } from './lib';\nconst value = render('old');\n",
            "export function render(name: string, color: string): string { return name + color; }\n",
            "import { render } from './lib';\nconst value = render?.('new', 'blue');\n",
            false,
        ),
        (
            "optional member remains uncertain",
            "import * as lib from './lib';\nconst value = lib.render('old');\n",
            "export function render(name: string, color: string): string { return name + color; }\n",
            "import * as lib from './lib';\nconst value = lib?.render('new', 'blue');\n",
            false,
        ),
        (
            "rest accepts extra",
            "import { render } from './lib';\nconst value = render('old');\n",
            "export function render(name: string, color: string, ...rest: string[]): string { return name + color + rest.join(''); }\n",
            "import { render } from './lib';\nconst value = render('new', 'blue', 'extra');\n",
            true,
        ),
        (
            "rest still requires color",
            "import { render } from './lib';\nconst value = render('old');\n",
            "export function render(name: string, color: string, ...rest: string[]): string { return name + color + rest.join(''); }\n",
            "import { render } from './lib';\nconst value = render('new');\n",
            false,
        ),
        (
            "spread remains uncertain",
            "import { render } from './lib';\nconst value = render('old');\n",
            "export function render(name: string, color: string): string { return name + color; }\n",
            "import { render } from './lib';\nconst value = render(...args);\n",
            false,
        ),
        (
            "tagged template remains uncertain",
            "import { render } from './lib';\nconst value = render('old');\n",
            "export function render(name: string, color: string): string { return name + color; }\n",
            "import { render } from './lib';\nconst value = render`new${color}`;\n",
            false,
        ),
        (
            "function value remains uncertain",
            "import { render } from './lib';\nconst value = render('old');\n",
            "export function render(name: string, color: string): string { return name + color; }\n",
            "import { render } from './lib';\nconst value = render('new', 'blue');\nconst handler = render;\n",
            false,
        ),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        init_git_repo_for_test(repo);
        git_commit_files(
            repo,
            &[
                (
                    "lib.ts",
                    "export function render(name: string): string { return name; }\n",
                ),
                ("app.ts", before_caller),
            ],
            "initial",
        );
        std::fs::write(repo.join("lib.ts"), new_definition).expect("write definition");
        std::fs::write(repo.join("app.ts"), after_caller).expect("write caller");
        let changes = detect_api_changes_from_worktree(repo);
        assert_eq!(
            changes
                .modified_closed_in_diff
                .iter()
                .any(|change| change.name == "render"),
            should_close,
            "{label}: {changes:?}"
        );
        assert_eq!(
            changes
                .modified
                .iter()
                .any(|change| change.name == "render"),
            !should_close,
            "{label}: {changes:?}"
        );
    }
}

#[test]
fn changed_tsx_jsx_tag_preserves_existing_props_closure() {
    use crate::commands::tests::common::{
        detect_api_changes_from_worktree, git_commit_files, init_git_repo_for_test,
    };

    for (label, import, before, after) in [
        (
            "direct self-closing tag",
            "import { Card } from './Card';",
            "<Card name=\"old\" />",
            "<Card name=\"new\" color=\"blue\" />",
        ),
        (
            "member self-closing tag",
            "import * as UI from './Card';",
            "<UI.Card name=\"old\" />",
            "<UI.Card name=\"new\" color=\"blue\" />",
        ),
        (
            "opening and closing tags",
            "import { Card } from './Card';",
            "<Card name=\"old\">hello</Card>",
            "<Card name=\"new\" color=\"blue\">hello</Card>",
        ),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        init_git_repo_for_test(repo);
        git_commit_files(
            repo,
            &[
                (
                    "Card.tsx",
                    "export function Card(props: { name: string }) { return <div>{props.name}</div>; }\n",
                ),
                ("App.tsx", &format!("{import}\nconst view = {before};\n")),
            ],
            "initial",
        );
        std::fs::write(
            repo.join("Card.tsx"),
            "export function Card(props: { name: string; color: string }) { return <div>{props.name}</div>; }\n",
        )
        .expect("write definition");
        std::fs::write(
            repo.join("App.tsx"),
            format!("{import}\nconst view = {after};\n"),
        )
        .expect("write caller");

        let changes = detect_api_changes_from_worktree(repo);
        assert!(
            changes
                .modified_closed_in_diff
                .iter()
                .any(|change| change.name == "Card"),
            "{label}: {changes:?}"
        );
    }
}

/// TS で export 関数と同名のローカル関数が別ファイルにあっても、shadow 解決で
/// ローカル呼び出しを除外し、対象 caller (複数行呼び出しの引数内のみ変更) が追随済みなら
/// closed-in-diff に降格する (Issue 2026-07-12-api-mod-same-diff-informational の完全再現)。
#[test]
fn detect_api_changes_ts_shadowed_local_fn_and_multiline_call_is_closed_in_diff() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);
    git_commit_files(
        repo,
        &[
            (
                "src/lib/capture.ts",
                "export function startRecording(options: {\n    fps: number;\n    audio: boolean;\n}): string {\n    return `rec:${options.fps}`;\n}\n",
            ),
            (
                "src/tap.ts",
                "function startRecording(p: number): number {\n    return p * 2;\n}\nwindow.addEventListener(\"message\", () => {\n    const res = startRecording(1);\n    console.log(res);\n});\n",
            ),
            (
                "src/content.ts",
                "import { startRecording } from \"./lib/capture\";\n\nexport function onStart() {\n    return startRecording({\n        fps: 30,\n        audio: true,\n    });\n}\n",
            ),
        ],
        "base",
    );
    // capture.ts: シグネチャに cursor を追加 / content.ts: 複数行呼び出しの引数内にだけ
    // 追随行を追加 (識別子行 `startRecording({` 自体は未変更) / tap.ts は触らない。
    fs::write(
        repo.join("src/lib/capture.ts"),
        "export function startRecording(options: {\n    fps: number;\n    audio: boolean;\n    cursor: boolean;\n}): string {\n    return `rec:${options.fps}:${options.cursor}`;\n}\n",
    )
    .expect("write");
    fs::write(
        repo.join("src/content.ts"),
        "import { startRecording } from \"./lib/capture\";\n\nexport function onStart() {\n    return startRecording({\n        fps: 30,\n        audio: true,\n        cursor: true,\n    });\n}\n",
    )
    .expect("write");
    let diff_files = vec![
        crate::models::impact::DiffFile {
            old_path: "src/lib/capture.ts".to_string(),
            new_path: "src/lib/capture.ts".to_string(),
            hunks: vec![crate::models::impact::HunkInfo {
                old_start: 1,
                old_count: 6,
                new_start: 1,
                new_count: 7,
            }],
            deleted_old_source: None,
        },
        crate::models::impact::DiffFile {
            old_path: "src/content.ts".to_string(),
            new_path: "src/content.ts".to_string(),
            hunks: vec![crate::models::impact::HunkInfo {
                old_start: 4,
                old_count: 4,
                new_start: 4,
                new_count: 5,
            }],
            deleted_old_source: None,
        },
    ];
    let api = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);
    assert!(
        api.modified_closed_in_diff
            .iter()
            .any(|m| m.name.ends_with("startRecording")),
        "同名ローカル関数の shadow 除外 + 複数行呼び出しの引数内変更で closed に降格すべき。mod={:?} mod_closed={:?}",
        api.modified.iter().map(|m| &m.name).collect::<Vec<_>>(),
        api.modified_closed_in_diff
            .iter()
            .map(|m| &m.name)
            .collect::<Vec<_>>()
    );
    assert!(
        !api.modified
            .iter()
            .any(|m| m.name.ends_with("startRecording")),
        "closed-in-diff は blocking な modified に残さない"
    );
}

/// 呼び出し式は無変更でも、渡している共有 `const` の定義側に同一 diff 内で当該必須
/// プロパティが追加されていれば closed-in-diff (informational) に降格する。
///
/// 旧実装は「参照行 / enclosing call_expression の行範囲が実変更行と交差するか」でしか
/// 見ておらず、`buildSql(SHARED_DEPS)` のように呼び出し式そのものが無変更のケースを
/// 未更新 caller として blocking にしていた。
#[test]
fn detect_api_changes_ts_shared_const_arg_updated_in_diff_is_closed_in_diff() {
    let dir = tempfile::tempdir().expect("tempdir");
    let api = ts_shared_const_arg_api_changes(
        dir.path(),
        TS_SHARED_CONST_CALLER_BEFORE,
        "import { buildSql } from \"./build\";\n\nconst SHARED_DEPS = {\n\tevents: \"e\",\n\tusers: \"u\",\n\tgroups: \"g\",\n};\n\nexport function run(): string {\n\treturn buildSql(SHARED_DEPS);\n}\n",
    );
    assert!(
        api.modified_closed_in_diff
            .iter()
            .any(|m| m.name.ends_with("buildSql")),
        "共有 const の定義側が同一 diff で更新済みなら closed に降格すべき。mod={:?} mod_closed={:?}",
        api.modified.iter().map(|m| &m.name).collect::<Vec<_>>(),
        api.modified_closed_in_diff
            .iter()
            .map(|m| &m.name)
            .collect::<Vec<_>>()
    );
    assert!(
        !api.modified.iter().any(|m| m.name.ends_with("buildSql")),
        "closed-in-diff は blocking な modified に残さない"
    );
}

/// 共有 `const` の定義が更新されていなければ従来どおり blocking (本当に未更新の caller)。
#[test]
fn detect_api_changes_ts_shared_const_arg_not_updated_stays_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    // 呼び出し側は無関係な行だけ変更し、SHARED_DEPS に groups を足さない。
    let api = ts_shared_const_arg_api_changes(
        dir.path(),
        TS_SHARED_CONST_CALLER_BEFORE,
        "import { buildSql } from \"./build\";\n\nconst SHARED_DEPS = {\n\tevents: \"e2\",\n\tusers: \"u\",\n};\n\nexport function run(): string {\n\treturn buildSql(SHARED_DEPS);\n}\n",
    );
    assert!(
        api.modified.iter().any(|m| m.name.ends_with("buildSql")),
        "必須プロパティが共有 const に足されていなければ blocking を維持すべき。mod={:?} mod_closed={:?}",
        api.modified.iter().map(|m| &m.name).collect::<Vec<_>>(),
        api.modified_closed_in_diff
            .iter()
            .map(|m| &m.name)
            .collect::<Vec<_>>()
    );
}

/// 実引数の直前にコメントがあっても分類は変わらない。
///
/// `comment` は `arguments` の named child なので、除外せずに index すると
/// `foo(/* c */ A, B)` で実引数の位置が仮引数の位置から 1 つずれ、別の引数を
/// 共有 const として検査してしまう。結果として `/* c */` の有無だけで
/// blocking (`api.mod`) と informational (`mod_closed`) が反転していた。
#[test]
fn detect_api_changes_ts_comment_in_call_arguments_does_not_change_classification() {
    let dir = tempfile::tempdir().expect("tempdir");
    let api = ts_shared_const_arg_api_changes(
        dir.path(),
        TS_SHARED_CONST_CALLER_BEFORE,
        "import { buildSql } from \"./build\";\n\nconst SHARED_DEPS = {\n\tevents: \"e\",\n\tusers: \"u\",\n\tgroups: \"g\",\n};\n\nexport function run(): string {\n\treturn buildSql(/* deps */ SHARED_DEPS);\n}\n",
    );
    assert!(
        api.modified_closed_in_diff
            .iter()
            .any(|m| m.name.ends_with("buildSql")),
        "引数直前のコメントは分類を変えてはならない。mod={:?} mod_closed={:?}",
        api.modified.iter().map(|m| &m.name).collect::<Vec<_>>(),
        api.modified_closed_in_diff
            .iter()
            .map(|m| &m.name)
            .collect::<Vec<_>>()
    );
    assert!(
        !api.modified.iter().any(|m| m.name.ends_with("buildSql")),
        "コメント付き呼び出しが blocking な modified に残ってはならない"
    );
}

/// リポジトリ内に呼び出し参照が 1 件も無い exported 関数のシグネチャ変更は、
/// **blocking な api.mod のまま**で `no_resolved_internal_callers` フラグだけ立てる。
///
/// 参照 0 件は「未使用」ではなく「静的に解決できた内部参照が 0 件」でしかなく、外部リポジトリ
/// からの利用・動的呼び出し・文字列参照と区別できない (公開ライブラリではむしろ最重要の
/// 破壊的変更)。カテゴリ分離も blocking 解除もせず、トリアージが「呼び出し側を探す」段階を
/// 省けるようにするだけ (Issue 2026-08-05-api-mod-callers-updated-indirectly パターン B)。
#[test]
fn detect_api_changes_ts_modified_without_callers_is_flagged_but_still_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);
    git_commit_files(
        repo,
        &[(
            "src/actions.ts",
            "export function submitToggle(id: string): void {\n\tconsole.log(id);\n}\n",
        )],
        "base",
    );
    // 呼び出し側はリポジトリ内に 1 件も無い (UI 側は過去に削除済み) 状態で引数を追加する。
    fs::write(
        repo.join("src/actions.ts"),
        "export function submitToggle(id: string, force: boolean): void {\n\tconsole.log(id, force);\n}\n",
    )
    .expect("write");
    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/actions.ts".to_string(),
        new_path: "src/actions.ts".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 3,
            new_start: 1,
            new_count: 3,
        }],
        deleted_old_source: None,
    }];
    let api = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);
    let change = api
        .modified
        .iter()
        .find(|m| m.name.ends_with("submitToggle"))
        .unwrap_or_else(|| {
            panic!(
                "呼び出し側 0 件でも api.mod は blocking のまま維持すべき。mod={:?} mod_closed={:?}",
                api.modified.iter().map(|m| &m.name).collect::<Vec<_>>(),
                api.modified_closed_in_diff
                    .iter()
                    .map(|m| &m.name)
                    .collect::<Vec<_>>()
            )
        });
    assert!(
        change.no_resolved_internal_callers,
        "解決できた呼び出し参照が 0 件ならフラグを立てるべき: {change:?}"
    );
}

/// 呼び出し参照があるシンボルにはフラグを立てない (フラグが常時 true にならないことの固定)。
#[test]
fn detect_api_changes_ts_modified_with_callers_is_not_flagged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);
    git_commit_files(
        repo,
        &[
            (
                "src/actions.ts",
                "export function submitToggle(id: string): void {\n\tconsole.log(id);\n}\n",
            ),
            (
                "src/ui.ts",
                "import { submitToggle } from \"./actions\";\n\nexport function onClick(): void {\n\tsubmitToggle(\"a\");\n}\n",
            ),
        ],
        "base",
    );
    fs::write(
        repo.join("src/actions.ts"),
        "export function submitToggle(id: string, force: boolean): void {\n\tconsole.log(id, force);\n}\n",
    )
    .expect("write");
    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/actions.ts".to_string(),
        new_path: "src/actions.ts".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 3,
            new_start: 1,
            new_count: 3,
        }],
        deleted_old_source: None,
    }];
    let api = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);
    let change = api
        .modified
        .iter()
        .find(|m| m.name.ends_with("submitToggle"))
        .expect("未更新 caller があるので blocking な api.mod に残る");
    assert!(
        !change.no_resolved_internal_callers,
        "呼び出し参照があるシンボルにはフラグを立てない: {change:?}"
    );
}

/// 引数が `const` ではなく `let` の場合は再代入されうるため降格しない (fail-closed)。
#[test]
fn detect_api_changes_ts_shared_let_arg_stays_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let api = ts_shared_const_arg_api_changes(
        dir.path(),
        "import { buildSql } from \"./build\";\n\nlet SHARED_DEPS = {\n\tevents: \"e\",\n\tusers: \"u\",\n};\n\nexport function run(): string {\n\treturn buildSql(SHARED_DEPS);\n}\n",
        "import { buildSql } from \"./build\";\n\nlet SHARED_DEPS = {\n\tevents: \"e\",\n\tusers: \"u\",\n\tgroups: \"g\",\n};\n\nexport function run(): string {\n\treturn buildSql(SHARED_DEPS);\n}\n",
    );
    assert!(
        api.modified.iter().any(|m| m.name.ends_with("buildSql")),
        "let 束縛は再代入されうるので降格しない。mod={:?} mod_closed={:?}",
        api.modified.iter().map(|m| &m.name).collect::<Vec<_>>(),
        api.modified_closed_in_diff
            .iter()
            .map(|m| &m.name)
            .collect::<Vec<_>>()
    );
}

/// 同名 binding が他にもある (shadow の可能性) 場合は降格しない (fail-closed)。
/// 呼び出し位置で実際に渡る値を静的に決められないため。
#[test]
fn detect_api_changes_ts_shadowed_const_arg_stays_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let api = ts_shared_const_arg_api_changes(
        dir.path(),
        "import { buildSql } from \"./build\";\n\nconst SHARED_DEPS = {\n\tevents: \"e\",\n\tusers: \"u\",\n};\n\nexport function run(SHARED_DEPS: { events: string; users: string }): string {\n\treturn buildSql(SHARED_DEPS);\n}\n",
        "import { buildSql } from \"./build\";\n\nconst SHARED_DEPS = {\n\tevents: \"e\",\n\tusers: \"u\",\n\tgroups: \"g\",\n};\n\nexport function run(SHARED_DEPS: { events: string; users: string }): string {\n\treturn buildSql(SHARED_DEPS);\n}\n",
    );
    assert!(
        api.modified.iter().any(|m| m.name.ends_with("buildSql")),
        "同名 binding が複数あれば shadow の可能性があり降格しない。mod={:?} mod_closed={:?}",
        api.modified.iter().map(|m| &m.name).collect::<Vec<_>>(),
        api.modified_closed_in_diff
            .iter()
            .map(|m| &m.name)
            .collect::<Vec<_>>()
    );
}

/// 各種 shadow 構文で降格しないこと (binding 検出漏れ = shadow 見逃し = fail-open の回帰防止)。
///
/// identifier の親 field 名だけで binding を判定していると、bare arrow パラメータ・catch
/// パラメータ・renamed destructuring・配列/rest destructuring を取りこぼし、実際に渡るのは
/// 更新されていないローカル値なのにトップレベル const を見て降格してしまう。
/// いずれのケースもトップレベルに「更新済みの `const SHARED_DEPS`」を置いたうえで、
/// 呼び出し位置ではそれが shadow されている形にしてある。
#[test]
fn detect_api_changes_ts_shadowing_binding_forms_stay_modified() {
    // (ケース名, 呼び出し側ファイルの本体。SHARED_DEPS を shadow する binding を含む)
    // 実引数はいずれも**裸の identifier** にする (`X as never` のような cast を挟むと
    // 「bare identifier ではない」という別の理由で不成立になり、shadow ガードを検証できない)。
    let cases: [(&str, &str); 11] = [
        (
            "bare arrow parameter",
            "export const run = (SHARED_DEPS) => buildSql(SHARED_DEPS);\n",
        ),
        (
            "catch parameter",
            "export function run(): string {\n\ttry {\n\t\treturn \"\";\n\t} catch (SHARED_DEPS) {\n\t\treturn buildSql(SHARED_DEPS);\n\t}\n}\n",
        ),
        (
            "renamed destructuring",
            "export function run(input): string {\n\tconst { deps: SHARED_DEPS } = input;\n\treturn buildSql(SHARED_DEPS);\n}\n",
        ),
        (
            "array destructuring",
            "export function run(input): string {\n\tconst [SHARED_DEPS] = input;\n\treturn buildSql(SHARED_DEPS);\n}\n",
        ),
        (
            "rest parameter",
            "export function run(...SHARED_DEPS): string {\n\treturn buildSql(SHARED_DEPS);\n}\n",
        ),
        // `using X = ...` は tree-sitter-typescript では匿名 `using` トークン付きの
        // assignment_expression になり専用ノードが無い (実ノードを to_sexp で確認済み)。
        (
            "using declaration",
            "export function run(): string {\n\tusing SHARED_DEPS = acquire();\n\treturn buildSql(SHARED_DEPS);\n}\n",
        ),
        // `abstract class` は `abstract_class_declaration` (name は type_identifier)。
        (
            "abstract class",
            "export function run(): string {\n\tabstract class SHARED_DEPS {}\n\treturn buildSql(SHARED_DEPS);\n}\n",
        ),
        // TS の import alias は `import_alias` で `name` field を持たず先頭 named child が
        // ローカル名。ブロック内の無関係な const だけを一意 binding と誤認しないこと。
        (
            "import alias",
            "namespace Legacy {\n\texport const Value = { events: \"e\", users: \"u\" };\n}\nimport SHARED_DEPS = Legacy.Value;\nexport function run(): string {\n\treturn buildSql(SHARED_DEPS);\n}\n",
        ),
        // `declare function X()` は `function_signature` (kind が `_declaration` で終わらない)。
        (
            "declare function signature",
            "declare function SHARED_DEPS(a: number): void;\nexport function run(): string {\n\treturn buildSql(SHARED_DEPS);\n}\n",
        ),
        // `import X = require("...")` は `import_require_clause` (name field なし)。
        (
            "import require clause",
            "import SHARED_DEPS = require(\"./deps\");\nexport function run(): string {\n\treturn buildSql(SHARED_DEPS);\n}\n",
        ),
        // `namespace X.Legacy {}` の name は `nested_identifier`。ローカルに入るのは左端の X。
        (
            "nested namespace name",
            "namespace SHARED_DEPS.Legacy {\n\texport const v = 1;\n}\nexport function run(): string {\n\treturn buildSql(SHARED_DEPS);\n}\n",
        ),
    ];
    for (label, body) in cases {
        let dir = tempfile::tempdir().expect("tempdir");
        // 変更前後で共通の「トップレベル const」部分。after 側では groups を追加済みにして、
        // shadow を見逃したら降格してしまう状況を作る。
        let before = format!(
            "import {{ buildSql }} from \"./build\";\n\nconst SHARED_DEPS = {{\n\tevents: \"e\",\n\tusers: \"u\",\n}};\n\nexport const unused = SHARED_DEPS;\n\n{body}"
        );
        let after = format!(
            "import {{ buildSql }} from \"./build\";\n\nconst SHARED_DEPS = {{\n\tevents: \"e\",\n\tusers: \"u\",\n\tgroups: \"g\",\n}};\n\nexport const unused = SHARED_DEPS;\n\n{body}"
        );
        let api = ts_shared_const_arg_api_changes(dir.path(), &before, &after);
        assert!(
            api.modified.iter().any(|m| m.name.ends_with("buildSql")),
            "{label}: shadow された binding は静的に値を決められないので降格しない。mod={:?} mod_closed={:?}",
            api.modified.iter().map(|m| &m.name).collect::<Vec<_>>(),
            api.modified_closed_in_diff
                .iter()
                .map(|m| &m.name)
                .collect::<Vec<_>>()
        );
    }

    // 対照ケース: 上と同じ骨格で shadow だけ取り除く (パラメータ名を変える) と降格する。
    // これが無いと「そもそも降格し得ない形だから modified のまま」でも上の assert が通り、
    // shadow ガードのテストとして成立しない。
    let dir = tempfile::tempdir().expect("tempdir");
    let control_body = "export const run = (other) => buildSql(SHARED_DEPS) + other;\n";
    let control_before = format!(
        "import {{ buildSql }} from \"./build\";\n\nconst SHARED_DEPS = {{\n\tevents: \"e\",\n\tusers: \"u\",\n}};\n\nexport const unused = SHARED_DEPS;\n\n{control_body}"
    );
    let control_after = format!(
        "import {{ buildSql }} from \"./build\";\n\nconst SHARED_DEPS = {{\n\tevents: \"e\",\n\tusers: \"u\",\n\tgroups: \"g\",\n}};\n\nexport const unused = SHARED_DEPS;\n\n{control_body}"
    );
    let api = ts_shared_const_arg_api_changes(dir.path(), &control_before, &control_after);
    assert!(
        api.modified_closed_in_diff
            .iter()
            .any(|m| m.name.ends_with("buildSql")),
        "対照ケース (shadow なし) は降格するはず。降格しないなら上の shadow テストが\
         shadow ガードを検証できていない。mod={:?} mod_closed={:?}",
        api.modified.iter().map(|m| &m.name).collect::<Vec<_>>(),
        api.modified_closed_in_diff
            .iter()
            .map(|m| &m.name)
            .collect::<Vec<_>>()
    );
}

/// パラメータの **default 値**に共有 const が現れても、それは binding ではなく参照なので
/// shadow とみなさず降格する (`pattern_binds_name` が `assignment_pattern` の右辺まで辿ると
/// `function run(other = SHARED_DEPS)` を parameter binding と誤認し、降格できるはずのケースを
/// blocking に残す false positive になる)。
#[test]
fn detect_api_changes_ts_const_arg_in_default_value_is_not_a_shadow() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = "export function run(other = SHARED_DEPS): string {\n\treturn buildSql(SHARED_DEPS) + String(other);\n}\n";
    let before = format!(
        "import {{ buildSql }} from \"./build\";\n\nconst SHARED_DEPS = {{\n\tevents: \"e\",\n\tusers: \"u\",\n}};\n\n{body}"
    );
    let after = format!(
        "import {{ buildSql }} from \"./build\";\n\nconst SHARED_DEPS = {{\n\tevents: \"e\",\n\tusers: \"u\",\n\tgroups: \"g\",\n}};\n\n{body}"
    );
    let api = ts_shared_const_arg_api_changes(dir.path(), &before, &after);
    assert!(
        api.modified_closed_in_diff
            .iter()
            .any(|m| m.name.ends_with("buildSql")),
        "default 値の参照は binding ではないので shadow 扱いせず降格すべき。mod={:?} mod_closed={:?}",
        api.modified.iter().map(|m| &m.name).collect::<Vec<_>>(),
        api.modified_closed_in_diff
            .iter()
            .map(|m| &m.name)
            .collect::<Vec<_>>()
    );
}

/// spread を含む object literal はキー集合を静的に確定できないため降格しない (fail-closed)。
#[test]
fn detect_api_changes_ts_spread_const_arg_stays_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let api = ts_shared_const_arg_api_changes(
        dir.path(),
        "import { buildSql } from \"./build\";\n\nconst BASE = { users: \"u\" };\nconst SHARED_DEPS = {\n\t...BASE,\n\tevents: \"e\",\n};\n\nexport function run(): string {\n\treturn buildSql(SHARED_DEPS);\n}\n",
        "import { buildSql } from \"./build\";\n\nconst BASE = { users: \"u\" };\nconst SHARED_DEPS = {\n\t...BASE,\n\tevents: \"e\",\n\tgroups: \"g\",\n};\n\nexport function run(): string {\n\treturn buildSql(SHARED_DEPS);\n}\n",
    );
    assert!(
        api.modified.iter().any(|m| m.name.ends_with("buildSql")),
        "spread 混じりの object はキー集合を確定できないため降格しない。mod={:?} mod_closed={:?}",
        api.modified.iter().map(|m| &m.name).collect::<Vec<_>>(),
        api.modified_closed_in_diff
            .iter()
            .map(|m| &m.name)
            .collect::<Vec<_>>()
    );
}

/// 同名ローカル関数の shadow があっても、対象 caller が diff 外なら従来どおり blocking。
#[test]
fn detect_api_changes_ts_shadowed_local_fn_with_caller_outside_diff_stays_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);
    git_commit_files(
        repo,
        &[
            (
                "src/lib/capture.ts",
                "export function startRecording(options: {\n    fps: number;\n}): string {\n    return `rec:${options.fps}`;\n}\n",
            ),
            (
                "src/tap.ts",
                "function startRecording(p: number): number {\n    return p * 2;\n}\nwindow.addEventListener(\"message\", () => {\n    const res = startRecording(1);\n    console.log(res);\n});\n",
            ),
            (
                "src/content.ts",
                "import { startRecording } from \"./lib/capture\";\n\nexport function onStart() {\n    return startRecording({ fps: 30 });\n}\n",
            ),
        ],
        "base",
    );
    // capture.ts のみ変更。content.ts (対象 caller) は未更新かつ diff 外。
    fs::write(
        repo.join("src/lib/capture.ts"),
        "export function startRecording(options: {\n    fps: number;\n    cursor: boolean;\n}): string {\n    return `rec:${options.fps}:${options.cursor}`;\n}\n",
    )
    .expect("write");
    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/lib/capture.ts".to_string(),
        new_path: "src/lib/capture.ts".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 5,
            new_start: 1,
            new_count: 6,
        }],
        deleted_old_source: None,
    }];
    let api = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);
    assert!(
        api.modified
            .iter()
            .any(|m| m.name.ends_with("startRecording")),
        "対象 caller が diff 外なら blocking な modified のまま。mod={:?} mod_closed={:?}",
        api.modified.iter().map(|m| &m.name).collect::<Vec<_>>(),
        api.modified_closed_in_diff
            .iter()
            .map(|m| &m.name)
            .collect::<Vec<_>>()
    );
}

/// switch body 内の block-level 同名関数は外側の呼び出しを shadow しない: 更新済み caller と
/// 「switch 内同名関数を持つファイルの未更新 caller」が併存する場合、後者を shadow 除外せず
/// blocking を維持する (codex レビュー指摘の switch_body scope 対応)。
#[test]
fn detect_api_changes_ts_switch_scoped_fn_does_not_shadow_unupdated_caller() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);
    git_commit_files(
        repo,
        &[
            (
                "src/lib/capture.ts",
                "export function startRecording(options: {\n    fps: number;\n}): string {\n    return `rec:${options.fps}`;\n}\n",
            ),
            // switch 内に block-level 同名関数 + その外に対象 API への未更新呼び出し
            (
                "src/tap.ts",
                "import { startRecording } from \"./lib/capture\";\nexport function caller(x: number) {\n    switch (x) {\n        case 1:\n            function startRecording() {}\n    }\n    return startRecording({ fps: 30 });\n}\n",
            ),
            (
                "src/content.ts",
                "import { startRecording } from \"./lib/capture\";\n\nexport function onStart() {\n    return startRecording({ fps: 30 });\n}\n",
            ),
        ],
        "base",
    );
    // 対象 API 変更 + content.ts (更新済み caller) のみ追随。tap.ts の呼び出しは未更新・diff 外。
    fs::write(
        repo.join("src/lib/capture.ts"),
        "export function startRecording(options: {\n    fps: number;\n    cursor: boolean;\n}): string {\n    return `rec:${options.fps}:${options.cursor}`;\n}\n",
    )
    .expect("write");
    fs::write(
        repo.join("src/content.ts"),
        "import { startRecording } from \"./lib/capture\";\n\nexport function onStart() {\n    return startRecording({ fps: 30, cursor: true });\n}\n",
    )
    .expect("write");
    let diff_files = vec![
        crate::models::impact::DiffFile {
            old_path: "src/lib/capture.ts".to_string(),
            new_path: "src/lib/capture.ts".to_string(),
            hunks: vec![crate::models::impact::HunkInfo {
                old_start: 1,
                old_count: 5,
                new_start: 1,
                new_count: 6,
            }],
            deleted_old_source: None,
        },
        crate::models::impact::DiffFile {
            old_path: "src/content.ts".to_string(),
            new_path: "src/content.ts".to_string(),
            hunks: vec![crate::models::impact::HunkInfo {
                old_start: 4,
                old_count: 1,
                new_start: 4,
                new_count: 1,
            }],
            deleted_old_source: None,
        },
    ];
    let api = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);
    assert!(
        api.modified
            .iter()
            .any(|m| m.name.ends_with("startRecording")),
        "switch 内関数は shadow にならず、未更新 caller (tap.ts) がある限り blocking 維持。mod={:?} mod_closed={:?}",
        api.modified.iter().map(|m| &m.name).collect::<Vec<_>>(),
        api.modified_closed_in_diff
            .iter()
            .map(|m| &m.name)
            .collect::<Vec<_>>()
    );
}

/// for-of の loop 変数は for scope の binding: 同名 loop 変数経由の呼び出し (中身は alias
/// import した対象 API かもしれない) を、外側の同名ローカル関数への束縛と誤解決して shadow
/// 除外しない — 未追随の可能性がある限り blocking を維持する (for ヘッダ binding 対応)。
#[test]
fn detect_api_changes_ts_for_of_loop_variable_does_not_shadow_unupdated_caller() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);
    git_commit_files(
        repo,
        &[
            (
                "src/lib/capture.ts",
                "export function startRecording(options: {\n    fps: number;\n}): string {\n    return `rec:${options.fps}`;\n}\n",
            ),
            // ローカル同名関数 + alias import した対象 API を loop 変数 (同名) 経由で呼ぶ。
            // loop 変数への呼び出しはローカル関数に束縛されない (for scope の binding)。
            (
                "src/tap.ts",
                "import { startRecording as rec } from \"./lib/capture\";\nfunction startRecording() {}\nexport function caller() {\n    for (const startRecording of [rec]) {\n        startRecording({ fps: 30 });\n    }\n    return startRecording;\n}\n",
            ),
            (
                "src/content.ts",
                "import { startRecording } from \"./lib/capture\";\n\nexport function onStart() {\n    return startRecording({ fps: 30 });\n}\n",
            ),
        ],
        "base",
    );
    // 対象 API 変更 + content.ts (更新済み caller) のみ追随。tap.ts の loop 変数呼び出しは
    // 未更新・diff 外のまま。
    fs::write(
        repo.join("src/lib/capture.ts"),
        "export function startRecording(options: {\n    fps: number;\n    cursor: boolean;\n}): string {\n    return `rec:${options.fps}:${options.cursor}`;\n}\n",
    )
    .expect("write");
    fs::write(
        repo.join("src/content.ts"),
        "import { startRecording } from \"./lib/capture\";\n\nexport function onStart() {\n    return startRecording({ fps: 30, cursor: true });\n}\n",
    )
    .expect("write");
    let diff_files = vec![
        crate::models::impact::DiffFile {
            old_path: "src/lib/capture.ts".to_string(),
            new_path: "src/lib/capture.ts".to_string(),
            hunks: vec![crate::models::impact::HunkInfo {
                old_start: 1,
                old_count: 5,
                new_start: 1,
                new_count: 6,
            }],
            deleted_old_source: None,
        },
        crate::models::impact::DiffFile {
            old_path: "src/content.ts".to_string(),
            new_path: "src/content.ts".to_string(),
            hunks: vec![crate::models::impact::HunkInfo {
                old_start: 4,
                old_count: 1,
                new_start: 4,
                new_count: 1,
            }],
            deleted_old_source: None,
        },
    ];
    let api = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);
    assert!(
        api.modified
            .iter()
            .any(|m| m.name.ends_with("startRecording")),
        "loop 変数呼び出しは shadow 除外せず、未更新 caller (tap.ts) がある限り blocking 維持。mod={:?} mod_closed={:?}",
        api.modified.iter().map(|m| &m.name).collect::<Vec<_>>(),
        api.modified_closed_in_diff
            .iter()
            .map(|m| &m.name)
            .collect::<Vec<_>>()
    );
}

/// shadow 除外で全参照が消える (対象 API 自体は未使用で、別ファイルの同名ローカル関数と
/// その呼び出ししか無い) 場合は closed にしない — 対象 caller の追随を 1 件も確認して
/// いないため blocking を維持する (codex レビュー指摘の fail-open 回帰テスト)。
#[test]
fn detect_api_changes_ts_all_refs_shadowed_stays_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);
    git_commit_files(
        repo,
        &[
            (
                "src/lib/capture.ts",
                "export function startRecording(options: {\n    fps: number;\n}): string {\n    return `rec:${options.fps}`;\n}\n",
            ),
            (
                "src/tap.ts",
                "function startRecording(p: number): number {\n    return p * 2;\n}\nwindow.addEventListener(\"message\", () => {\n    const res = startRecording(1);\n    console.log(res);\n});\n",
            ),
        ],
        "base",
    );
    // 対象 API のみシグネチャ変更。対象 API への呼び出しはリポジトリに存在しない。
    fs::write(
        repo.join("src/lib/capture.ts"),
        "export function startRecording(options: {\n    fps: number;\n    cursor: boolean;\n}): string {\n    return `rec:${options.fps}:${options.cursor}`;\n}\n",
    )
    .expect("write");
    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/lib/capture.ts".to_string(),
        new_path: "src/lib/capture.ts".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 5,
            new_start: 1,
            new_count: 6,
        }],
        deleted_old_source: None,
    }];
    let api = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);
    assert!(
        !api.modified_closed_in_diff
            .iter()
            .any(|m| m.name.ends_with("startRecording")),
        "shadow 除外で参照 0 件なら closed に降格しない。mod={:?} mod_closed={:?}",
        api.modified.iter().map(|m| &m.name).collect::<Vec<_>>(),
        api.modified_closed_in_diff
            .iter()
            .map(|m| &m.name)
            .collect::<Vec<_>>()
    );
}

/// `obj.startRecording()` (property 位置) の diff 外参照は shadow 除外できず blocking 維持
/// (member 経由は対象 API への参照か静的に判定できないため fail-closed)。
#[test]
fn detect_api_changes_ts_member_call_outside_diff_stays_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);
    git_commit_files(
        repo,
        &[
            (
                "src/lib/capture.ts",
                "export function startRecording(options: {\n    fps: number;\n}): string {\n    return `rec:${options.fps}`;\n}\n",
            ),
            (
                "src/tap.ts",
                "function startRecording(p: number): number {\n    return p * 2;\n}\nexport const api = { run: startRecording };\n",
            ),
            (
                "src/content.ts",
                "import { startRecording } from \"./lib/capture\";\n\nexport function onStart() {\n    return startRecording({ fps: 30 });\n}\n",
            ),
            (
                "src/other.ts",
                "const recorder = { startRecording: (n: number) => n };\nexport function misc() {\n    return recorder.startRecording(1);\n}\n",
            ),
        ],
        "base",
    );
    // capture.ts + content.ts (対象 caller) を変更。other.ts の `recorder.startRecording(1)`
    // (property 位置、diff 外) が shadow 除外されず blocking に倒すことを確認する。
    fs::write(
        repo.join("src/lib/capture.ts"),
        "export function startRecording(options: {\n    fps: number;\n    cursor: boolean;\n}): string {\n    return `rec:${options.fps}:${options.cursor}`;\n}\n",
    )
    .expect("write");
    fs::write(
        repo.join("src/content.ts"),
        "import { startRecording } from \"./lib/capture\";\n\nexport function onStart() {\n    return startRecording({ fps: 30, cursor: true });\n}\n",
    )
    .expect("write");
    let diff_files = vec![
        crate::models::impact::DiffFile {
            old_path: "src/lib/capture.ts".to_string(),
            new_path: "src/lib/capture.ts".to_string(),
            hunks: vec![crate::models::impact::HunkInfo {
                old_start: 1,
                old_count: 5,
                new_start: 1,
                new_count: 6,
            }],
            deleted_old_source: None,
        },
        crate::models::impact::DiffFile {
            old_path: "src/content.ts".to_string(),
            new_path: "src/content.ts".to_string(),
            hunks: vec![crate::models::impact::HunkInfo {
                old_start: 4,
                old_count: 1,
                new_start: 4,
                new_count: 1,
            }],
            deleted_old_source: None,
        },
    ];
    let api = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);
    assert!(
        api.modified
            .iter()
            .any(|m| m.name.ends_with("startRecording")),
        "property 位置の diff 外参照は除外できないため blocking 維持。mod={:?} mod_closed={:?}",
        api.modified.iter().map(|m| &m.name).collect::<Vec<_>>(),
        api.modified_closed_in_diff
            .iter()
            .map(|m| &m.name)
            .collect::<Vec<_>>()
    );
}

#[test]
fn detect_api_changes_ts_equivalent_literal_union_alias_is_compatible() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);
    let src_dir = repo.join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");

    let before = concat!(
        "export type Base = \"x\" | \"y\";\n",
        "export type Category = \"x\" | \"y\";\n"
    );
    fs::write(src_dir.join("types.ts"), before).expect("write before");
    assert!(
        Command::new("git")
            .args(["add", "src/types.ts"])
            .current_dir(repo)
            .status()
            .expect("git add")
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(repo)
            .status()
            .expect("git commit")
            .success()
    );

    let after = concat!(
        "export type Base = \"y\" | \"x\" | \"x\";\n",
        "export type Category = (Base);\n"
    );
    fs::write(src_dir.join("types.ts"), after).expect("write after");
    let diff_files = vec![crate::models::impact::DiffFile {
        old_path: "src/types.ts".to_string(),
        new_path: "src/types.ts".to_string(),
        hunks: vec![crate::models::impact::HunkInfo {
            old_start: 1,
            old_count: 2,
            new_start: 1,
            new_count: 2,
        }],
        deleted_old_source: None,
    }];

    let api_changes = detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);
    assert!(
        api_changes
            .modified
            .iter()
            .all(|change| change.name != "Category"),
        "値集合が同値な alias 化は blocking に残してはならない: {:?}",
        api_changes.modified
    );
    let compatible = api_changes
        .compatible_modified
        .iter()
        .find(|change| change.name == "Category")
        .expect("Category must be classified as compatible");
    assert_eq!(compatible.reason, "equivalent_literal_union_alias");
}

#[test]
fn detect_api_changes_ts_literal_union_alias_type_parameter_change_stays_modified() {
    // 型パラメータ列は RHS の外にある公開契約。RHS (literal 集合) が同値でも、
    // 型パラメータが変われば利用側が tsc で落ちるので blocking を維持しなければならない。
    // 旧実装は decl.child_by_field_name("value") しか見ておらず、これらが
    // compatible_modified へ降格していた (fail-closed 規約違反)。
    //
    // 対照ケースとして「型パラメータが両側同一なら従来どおり降格する」も同じテストで
    // 固定する (全ケース blocking のままでも緑になるテストにしない)。
    for (case, before, after, want_blocking) in [
        (
            // TS2315: Type 'Category' is not generic.
            "型パラメータの削除",
            "export type Category<T extends string> = \"x\" | \"y\";\n",
            "export type Category = \"y\" | \"x\";\n",
            true,
        ),
        (
            // TS2314: Generic type 'Category' requires 1 type argument(s).
            "型パラメータの追加",
            "export type Category = \"x\" | \"y\";\n",
            "export type Category<T extends string> = \"y\" | \"x\";\n",
            true,
        ),
        (
            // constraint が緩む / きつくなるのも契約変更。
            "constraint の変更",
            "export type Category<T extends string> = \"x\" | \"y\";\n",
            "export type Category<T extends number> = \"y\" | \"x\";\n",
            true,
        ),
        (
            "default 型の変更",
            "export type Category<T = string> = \"x\" | \"y\";\n",
            "export type Category<T = number> = \"y\" | \"x\";\n",
            true,
        ),
        (
            // 対照: 型パラメータが同一なら、値集合の同値による降格は従来どおり成立する。
            "型パラメータ同一 + 値集合同値",
            "export type Category<T extends string> = \"x\" | \"y\";\n",
            "export type Category<T extends string> = \"y\" | \"x\" | \"x\";\n",
            false,
        ),
        (
            // 文字列リテラル**内**の空白は意味を持つ。`Category<"a b">` は変更後に
            // 型エラーになるので blocking を維持しなければならない
            // (テキストから空白を除去する正規化だとここが同一に潰れる)。
            "constraint の文字列リテラル内の空白",
            "export type Category<T extends \"a b\"> = \"x\" | \"y\";\n",
            "export type Category<T extends \"ab\"> = \"y\" | \"x\";\n",
            true,
        ),
        (
            // トークン境界が消える正規化だと `<T extends string>` と `<Textendsstring>` が
            // 衝突する。後者は constraint の無い単一パラメータ `Textendsstring` なので
            // 契約が違う (前者は `Category<"x">` を受けるが後者は任意型を受ける)。
            "トークン境界の衝突",
            "export type Category<T extends string> = \"x\" | \"y\";\n",
            "export type Category<Textendsstring> = \"y\" | \"x\";\n",
            true,
        ),
        (
            // 対照: トークン間の空白差だけなら降格する
            // (複数行に折り返した宣言は extract_api_signature が先頭行だけを返す別問題に
            // 当たるため、ここでは 1 行内の空白差で固定する)。
            "型パラメータの空白差のみ",
            "export type Category<T extends string> = \"x\" | \"y\";\n",
            "export type Category< T  extends  string > = \"y\" | \"x\";\n",
            false,
        ),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        init_git_repo_for_test(repo);
        let src_dir = repo.join("src");
        fs::create_dir_all(&src_dir).expect("create src dir");
        fs::write(src_dir.join("types.ts"), before).expect("write before");
        assert!(
            Command::new("git")
                .args(["add", "src/types.ts"])
                .current_dir(repo)
                .status()
                .expect("git add")
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-m", "initial"])
                .current_dir(repo)
                .status()
                .expect("git commit")
                .success()
        );
        fs::write(src_dir.join("types.ts"), after).expect("write after");
        let diff_files = vec![crate::models::impact::DiffFile {
            old_path: "src/types.ts".to_string(),
            new_path: "src/types.ts".to_string(),
            hunks: vec![crate::models::impact::HunkInfo {
                old_start: 1,
                old_count: before.lines().count(),
                new_start: 1,
                new_count: after.lines().count(),
            }],
            deleted_old_source: None,
        }];

        let api_changes =
            detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);
        let is_blocking = api_changes
            .modified
            .iter()
            .any(|change| change.name == "Category");
        let is_compatible = api_changes
            .compatible_modified
            .iter()
            .any(|change| change.name == "Category");
        assert_eq!(
            is_blocking, want_blocking,
            "{case}: blocking 判定が期待と異なる: {api_changes:?}"
        );
        assert_eq!(
            is_compatible, !want_blocking,
            "{case}: compatible 判定が期待と異なる: {api_changes:?}"
        );
    }
}

#[test]
fn detect_api_changes_ts_literal_union_widening_and_import_alias_stay_modified() {
    for (case, before, after) in [
        (
            "widening",
            "export type Category = \"x\" | \"y\";\n",
            "export type Category = \"x\" | \"y\" | \"z\";\n",
        ),
        (
            "import alias",
            "export type Category = \"x\" | \"y\";\n",
            concat!(
                "import type { Base } from \"./shared\";\n",
                "export type Category = Base;\n"
            ),
        ),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        init_git_repo_for_test(repo);
        let src_dir = repo.join("src");
        fs::create_dir_all(&src_dir).expect("create src dir");
        fs::write(src_dir.join("types.ts"), before).expect("write before");
        fs::write(
            src_dir.join("shared.ts"),
            "export type Base = \"x\" | \"y\";\n",
        )
        .expect("write shared");
        assert!(
            Command::new("git")
                .args(["add", "src/types.ts", "src/shared.ts"])
                .current_dir(repo)
                .status()
                .expect("git add")
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-m", "initial"])
                .current_dir(repo)
                .status()
                .expect("git commit")
                .success()
        );
        fs::write(src_dir.join("types.ts"), after).expect("write after");
        let diff_files = vec![crate::models::impact::DiffFile {
            old_path: "src/types.ts".to_string(),
            new_path: "src/types.ts".to_string(),
            hunks: vec![crate::models::impact::HunkInfo {
                old_start: 1,
                old_count: 1,
                new_start: 1,
                new_count: after.lines().count(),
            }],
            deleted_old_source: None,
        }];

        let api_changes =
            detect_api_changes(repo.to_str().expect("utf-8 path"), "HEAD", &diff_files);
        assert!(
            api_changes
                .modified
                .iter()
                .any(|change| change.name == "Category"),
            "{case} は証明範囲外なので blocking を維持する: {api_changes:?}"
        );
        assert!(
            api_changes
                .compatible_modified
                .iter()
                .all(|change| change.name != "Category"),
            "{case} を互換変更へ誤降格してはならない: {api_changes:?}"
        );
    }
}

/// 引数なし関数へ省略可能な destructured 引数を足した変更でも、戻り値型や `async` など
/// 引数以外の契約が変わっていれば blocking な api.mod に残す。
///
/// 旧判定は「旧引数が空で新引数が省略可能か」しか見ずに変更ごと捨てていたため、
/// `getLabel(): string` → `getLabel({ loud } = {}): number` のように戻り値型が変わって
/// 呼び出し側の `getLabel().toUpperCase()` が壊れても、api に何も出なかった。
/// 引数以外が不変なら従来どおり非 blocking だが、黙って捨てず `compatible_modified` に
/// 理由付きで載せる (他の互換判定と同じ扱い)。
#[test]
fn detect_api_changes_ts_no_arg_to_destructured_keeps_non_parameter_contract() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);
    git_commit_files(
        repo,
        &[
            (
                "src/label.ts",
                "export function getLabel(): string {\n  return \"label\";\n}\n\nexport function loadLabel() {\n  return \"label\";\n}\n",
            ),
            (
                "src/use.ts",
                "import { getLabel, loadLabel } from \"./label\";\n\nexport function shout(): string {\n  return getLabel().toUpperCase() + loadLabel().toUpperCase();\n}\n",
            ),
        ],
        "initial",
    );
    let unchanged_load = "export function loadLabel() {\n  return \"label\";\n}\n";
    let unchanged_get = "export function getLabel(): string {\n  return \"label\";\n}\n";
    // (ケース名, 変更後の label.ts, blocking に残るべきシンボル, 互換として載るべき (シンボル, 理由))
    let cases = [
        (
            "戻り値型の変更を伴う destructured 引数追加",
            format!(
                "export function getLabel({{ loud }}: {{ loud?: boolean }} = {{}}): number {{\n  return loud ? 2 : 1;\n}}\n\n{unchanged_load}"
            ),
            Some("getLabel"),
            None,
        ),
        (
            "async 化を伴う destructured 引数追加",
            format!(
                "{unchanged_get}\nexport async function loadLabel({{ loud }}: {{ loud?: boolean }} = {{}}) {{\n  return loud ? \"LABEL\" : \"label\";\n}}\n"
            ),
            Some("loadLabel"),
            None,
        ),
        (
            "対照: 戻り値型だけの変更",
            format!("export function getLabel(): number {{\n  return 1;\n}}\n\n{unchanged_load}"),
            Some("getLabel"),
            None,
        ),
        (
            "対照: 引数以外が不変な destructured 引数追加",
            format!(
                "export function getLabel({{ loud }}: {{ loud?: boolean }} = {{}}): string {{\n  return loud ? \"LABEL\" : \"label\";\n}}\n\n{unchanged_load}"
            ),
            None,
            Some(("getLabel", "trailing_optional_params")),
        ),
    ];
    for (case, after, blocking, compatible) in cases {
        fs::write(repo.join("src/label.ts"), &after).expect("write label.ts");
        let api = detect_api_changes_from_worktree(repo);
        let modified: Vec<&str> = api.modified.iter().map(|c| c.name.as_str()).collect();
        let compat: Vec<(&str, &str)> = api
            .compatible_modified
            .iter()
            .map(|c| (c.name.as_str(), c.reason.as_str()))
            .collect();
        assert_eq!(
            modified,
            blocking.into_iter().collect::<Vec<_>>(),
            "{case}: blocking な api.mod が期待と異なる。compatible={compat:?}"
        );
        assert_eq!(
            compat,
            compatible.into_iter().collect::<Vec<_>>(),
            "{case}: compatible_modified が期待と異なる。modified={modified:?}"
        );
    }
}

/// 引数なし関数へ default 値の無い destructured 引数 (型の全メンバーが optional) を足した
/// 変更は、参照がすべて JSX タグ利用のときだけ互換とする。
///
/// TS では default 値も `?` も無い引数は省略できない (`buildQuery()` は TS2554) ため、
/// 型が全 optional でも直接呼び出しは壊れる。JSX (`<Panel />`) は常に props object を
/// 渡すので、JSX だけで使われる関数コンポーネントなら既存の利用は壊れない。
#[test]
fn detect_api_changes_ts_no_arg_to_optional_props_without_default_requires_jsx_only_usage() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    init_git_repo_for_test(repo);
    git_commit_files(
        repo,
        &[
            (
                "src/Panel.tsx",
                "export function Panel() {\n  return null;\n}\n",
            ),
            (
                "src/App.tsx",
                "import { Panel } from \"./Panel\";\n\nexport function App() {\n  return <Panel />;\n}\n",
            ),
            (
                "src/query.ts",
                "export function buildQuery(): string {\n  return \"q\";\n}\n",
            ),
            (
                "src/run.ts",
                "import { buildQuery } from \"./query\";\n\nexport function run(): string {\n  return buildQuery();\n}\n",
            ),
            (
                "src/config.ts",
                "export function getConfig(): string {\n  return \"c\";\n}\n",
            ),
        ],
        "initial",
    );
    // 参照が 1 件も無くても (= JSX 以外の利用も無くても)、戻り値型が変われば互換ではない。
    fs::write(
        repo.join("src/config.ts"),
        "export function getConfig({ debug }: { debug?: boolean }): number {\n  return debug ? 1 : 0;\n}\n",
    )
    .expect("write config.ts");
    fs::write(
        repo.join("src/Panel.tsx"),
        "interface PanelProps {\n  title?: string;\n}\n\nexport function Panel({ title }: PanelProps) {\n  return title ?? null;\n}\n",
    )
    .expect("write Panel.tsx");
    fs::write(
        repo.join("src/query.ts"),
        "export function buildQuery({ limit }: { limit?: number }): string {\n  return `q${limit ?? \"\"}`;\n}\n",
    )
    .expect("write query.ts");

    let api = detect_api_changes_from_worktree(repo);
    let mut modified: Vec<&str> = api.modified.iter().map(|c| c.name.as_str()).collect();
    modified.sort_unstable();
    let compat: Vec<(&str, &str)> = api
        .compatible_modified
        .iter()
        .map(|c| (c.name.as_str(), c.reason.as_str()))
        .collect();
    assert_eq!(
        modified,
        vec!["buildQuery", "getConfig"],
        "直接呼び出しのある関数 / 戻り値型も変えた関数は blocking。compatible={compat:?}"
    );
    assert_eq!(
        compat,
        vec![("Panel", "optional_props_jsx_component")],
        "JSX だけで使われるコンポーネントは互換として理由付きで載せる。modified={modified:?}"
    );
}

/// 同名の公開名が残っても、別モジュールへ転送された値の変更は失われてはならない。
#[test]
fn detect_api_changes_forwarded_values_preserve_changes_and_unknown_contracts() {
    for (before, after, target, expected) in [
        (
            "export const LIMIT: number = 2;",
            "export { LIMIT } from './next';",
            "export const LIMIT: number = 5;",
            "mod",
        ),
        (
            "export const LIMIT: number = 2;",
            "import { LIMIT } from './next'; export { LIMIT };",
            "export const LIMIT: number = 5;",
            "mod",
        ),
        (
            "export const LIMIT = 2;",
            "export { LIMIT } from './next';",
            "export const LIMIT = 5;",
            "mod",
        ),
        (
            "export const LIMIT: number = 2;",
            "export { LIMIT } from './next';",
            "export const LIMIT: number = 2;",
            "unchanged",
        ),
        (
            "export const LIMIT = 2;",
            "export { LIMIT } from './next';",
            "export const LIMIT = 2;",
            "unchanged",
        ),
        (
            "export const LIMIT: number = 2;",
            "export { LIMIT } from './missing';",
            "export const LIMIT: number = 2;",
            "mod",
        ),
        (
            "export const LIMIT: number = 2;",
            "export { LIMIT } from '@/next';",
            "export const LIMIT: number = 2;",
            "mod",
        ),
        (
            "export const LIMIT: number = 2;",
            "export { OTHER as LIMIT } from './next';",
            "export const OTHER: number = 2;",
            "unchanged",
        ),
        (
            "export const LIMIT = 2;",
            "export { LIMIT } from './next.js';",
            "import './effects'; export const LIMIT = 2;",
            "mod",
        ),
        (
            "export const LIMIT = 2;",
            "export { LIMIT } from './next.js'; console.log(LIMIT);",
            "export const LIMIT = 2;",
            "mod",
        ),
        (
            "export const LIMIT = 2;",
            "export { LIMIT } from './next.js';",
            "export const LIMIT: number = 2;",
            "mod",
        ),
        (
            "export const LIMIT = 2;",
            "export { type LIMIT } from './next.js';",
            "export const LIMIT = 2;",
            "mod",
        ),
        (
            "export const LIMIT: number = 2;",
            "export type { LIMIT } from './next';",
            "export const LIMIT: number = 2;",
            "mod",
        ),
        (
            "export const LIMIT: number = 2;",
            "export { LIMIT } from './next';",
            "export let LIMIT: number = 2;",
            "mod",
        ),
        (
            "export const LIMIT: number = 2;",
            "export { LIMIT } from './next';",
            "export const LIMIT: number = 2, OTHER = 3;",
            "mod",
        ),
        (
            "type Kind = number; export const LIMIT: Kind = 2;",
            "export { LIMIT } from './next';",
            "type Kind = string; export const LIMIT: Kind = 'two';",
            "mod",
        ),
        (
            "export const LIMIT = { count: 2 };",
            "export { LIMIT } from './next';",
            "export const LIMIT = { count: 5 };",
            "mod",
        ),
        (
            "export const LIMIT = () => 2;",
            "export { LIMIT } from './next';",
            "export const LIMIT = () => 5;",
            "mod",
        ),
        (
            "export function LIMIT() { return 2; }",
            "export { LIMIT } from './next.js';",
            "export function LIMIT() { return 2; }",
            "unchanged",
        ),
        (
            "export type LIMIT = 'two';",
            "export type { LIMIT } from './next.js';",
            "export type LIMIT = 'two';",
            "unchanged",
        ),
        (
            "export function LIMIT() { return 2; }",
            "export { LIMIT } from './next';",
            "export function LIMIT() { return 5; }",
            "legacy",
        ),
        (
            "export interface LIMIT { count: number }",
            "export type { LIMIT } from './next';",
            "export interface LIMIT { count: string }",
            "legacy",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        init_git_repo_for_test(repo);
        git_commit_files(
            repo,
            &[
                ("api.ts", before),
                (
                    "caller.ts",
                    "import { LIMIT } from './api'; console.log(LIMIT);",
                ),
            ],
            "init",
        );
        fs::write(repo.join("api.ts"), after).unwrap();
        fs::write(repo.join("next.ts"), target).unwrap();
        let result = detect_api_changes_from_worktree(repo);
        let modified = result
            .modified
            .iter()
            .any(|x| x.file == "api.ts" && x.name == "LIMIT");
        let value = result
            .const_value_changes
            .iter()
            .any(|x| x.file == "api.ts" && x.name == "LIMIT");
        assert_eq!(
            (modified, value),
            (expected == "mod", false),
            "before={before}, after={after}, target={target}, result={result:?}"
        );
        if modified {
            let change = result
                .modified
                .iter()
                .find(|x| x.file == "api.ts" && x.name == "LIMIT")
                .unwrap();
            assert!(change.old_signature.is_some());
            assert!(
                change
                    .new_signature
                    .as_ref()
                    .is_some_and(|s| s.starts_with("export"))
            );
            assert!(!change.no_resolved_internal_callers);
        }
        assert!(
            !result
                .removed
                .iter()
                .any(|x| x.file == "api.ts" && x.name == "LIMIT")
        );
    }
}
