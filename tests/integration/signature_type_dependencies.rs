//! 公開宣言が同じファイルの非公開型に依存する契約変更。

use super::support::{TestRepo, cargo_bin};

#[test]
fn rust_opaque_return_contracts_block_worktree_and_index_reviews() {
    for staged in [false, true] {
        let repo = TestRepo::new();
        repo.init_git();
        repo.create_dir_all("src");
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"opaque_demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        repo.write("src/lib.rs", "mod hidden;\npub fn produce() -> impl Copy { hidden::make() }\npub async fn future() { hidden::wait().await; }\npub fn ordinary() -> u8 { 0 }\n");
        let before = "type Hidden = ();\npub fn make() -> Hidden { Hidden::default() }\npub async fn wait() { let held = (); std::future::ready(()).await; drop(held); }\n";
        repo.write("src/hidden.rs", before);
        repo.commit_all("base");
        repo.write(
            "src/hidden.rs",
            before
                .replace(
                    "type Hidden = ();",
                    "type Hidden = core::marker::PhantomData<std::rc::Rc<()>>;",
                )
                .replace("let held = ();", "let held = std::rc::Rc::new(());"),
        );
        if staged {
            repo.stage_all();
        }
        let mut cmd = cargo_bin();
        cmd.args(["review", "--git", "--hook", "--dir"])
            .arg(repo.root());
        if staged {
            cmd.arg("--staged");
        }
        let output = cmd.output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(1),
            "staged={staged}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stderr)
            .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
        assert!(lists(&json["api"]["mod"], "produce"), "{json}");
        assert!(lists(&json["api"]["mod"], "future"), "{json}");
        assert!(!lists(&json["api"]["mod"], "ordinary"), "{json}");
        assert!(!lists(&json["api"]["mod_closed"], "produce"), "{json}");
        assert!(
            json["blocking_categories"]
                .as_array()
                .unwrap()
                .iter()
                .any(|category| category == "api.mod"),
            "{json}"
        );
    }
}

/// Issue #696: 非公開の module に足した自由関数 `push` は、同じ名前のフィールドを読むだけの関数とメソッド
/// (`Vec::push`) を呼ぶだけの関数の不透明な戻り値を変えないので、`api.mod` に出さず、`review --git --hook` を
/// 止めない (足したファイルは `git add -N` で差分に入れる)。
#[test]
fn rust_opaque_returns_ignore_new_functions_named_like_members() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.create_dir_all("src/codec");
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"member_demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write("src/lib.rs", "pub mod codec;\n\npub struct Buf {\n    pub push: u8,\n}\n\npub fn items(b: &Buf) -> impl Copy {\n    b.push\n}\n\npub fn pushed(v: &mut Vec<u8>) -> impl Copy {\n    v.push(1);\n    0u8\n}\n");
    repo.write(
        "src/codec.rs",
        "pub fn encode(out: &mut Vec<u8>, value: u8) {\n    out.push(value);\n}\n",
    );
    repo.commit_all("base");
    repo.write(
        "src/codec.rs",
        "mod varint;\n\npub fn encode(out: &mut Vec<u8>, value: u8) {\n    varint::push(out, value);\n}\n",
    );
    repo.write(
        "src/codec/varint.rs",
        "pub(crate) fn push(out: &mut Vec<u8>, value: u8) {\n    out.push(value);\n}\n",
    );
    repo.git(["add", "--intent-to-add", "src/codec/varint.rs"]);
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap_or_default();
    assert_eq!(output.status.code(), Some(0), "{json}");
    for name in ["items", "pushed"] {
        assert!(!lists(&json["api"]["mod"], name), "{name}: {json}");
    }
}

/// Issue #697: 文面の変わった use 宣言は束縛ごとに比べる。同じものを取り込む束縛 (`LIMIT`) は変化にせず、足した
/// 定数の束縛 (`OTHER`) は、`a` のほかの宣言 (`keep`) を経る不透明な戻り値 (`items`) を変えないので、`api.mod` に
/// 出さず、`review --git --hook` を止めない。
#[test]
fn rust_opaque_returns_compare_changed_imports_per_binding() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.create_dir_all("src");
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"import_demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    repo.write("src/lib.rs", "pub mod a;\npub mod b;\n\npub fn items(v: &[u8]) -> impl Iterator<Item = u8> + '_ {\n    v.iter().copied().filter(|&x| a::keep(x))\n}\n");
    repo.write(
        "src/a.rs",
        "use crate::b::LIMIT;\n\npub fn keep(x: u8) -> bool {\n    x < LIMIT\n}\n",
    );
    repo.write(
        "src/b.rs",
        "pub const LIMIT: u8 = 10;\npub const OTHER: u8 = 3;\n",
    );
    repo.commit_all("base");
    repo.write("src/a.rs", "use crate::b::{LIMIT, OTHER};\n\npub fn keep(x: u8) -> bool {\n    x < LIMIT\n}\n\npub fn other() -> u8 {\n    OTHER\n}\n");
    let output = cargo_bin()
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root())
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap_or_default();
    assert_eq!(output.status.code(), Some(0), "{json}");
    assert!(!lists(&json["api"]["mod"], "items"), "{json}");
}

fn lists(items: &serde_json::Value, name: &str) -> bool {
    items
        .as_array()
        .into_iter()
        .flatten()
        .any(|item| item["n"] == name)
}

fn assert_local_type_import(repo: &TestRepo, staged: bool, compatible: bool) {
    let mut command = cargo_bin();
    command
        .args(["review", "--git", "--hook", "--dir"])
        .arg(repo.root());
    if staged {
        command.arg("--staged");
    }
    let output = command.output().unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(
        output.status.code(),
        Some(if compatible { 0 } else { 1 }),
        "{json}"
    );
    if compatible {
        assert!(
            json["api"]["mod_compat"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["n"] == "send" && entry["reason"] == "trailing_optional_params"),
            "{json}"
        );
        assert!(json["impacts"].is_null(), "{json}");
    } else {
        assert!(lists(&json["api"]["mod"], "send"), "{json}");
    }
}

#[test]
fn trailing_optional_parameters_keep_stable_local_type_imports() {
    for (import, ty, provider_path) in [
        (
            "import type { Session } from './session';",
            "Session",
            "mail/session.ts",
        ),
        (
            "import type { Session } from './session.js';",
            "Session",
            "mail/session.ts",
        ),
        (
            "import { type Session as Input } from './session';",
            "Input",
            "mail/session.ts",
        ),
        (
            "import type { Session } from '../session.js';",
            "Session",
            "session.ts",
        ),
    ] {
        let repo = TestRepo::new();
        repo.init_git();
        repo.create_dir_all("mail");
        let old = format!(
            "{import}\nexport function send(value: {ty}, retries = 0) {{ return `${{value.id}}:${{retries}}`; }}\n"
        );
        let new = old.replace("retries = 0)", "retries = 0, quiet = false)");
        let provider = "export type Session = { id: string };\n";
        repo.write(provider_path, provider);
        repo.write("mail/mailer.ts", &old);
        repo.write(
            "mail/use.ts",
            "import { send } from './mailer';\nexport const result = send({ id: 'a' });\n",
        );
        repo.commit_all("initial");
        repo.write("mail/mailer.ts", &new);
        repo.stage_all();
        repo.write(provider_path, provider.replace("string", "number"));
        assert_local_type_import(&repo, false, false);
        assert_local_type_import(&repo, true, true);
    }
}

#[test]
fn trailing_optional_parameters_require_resolvable_node_esm_imports() {
    for (package_type, specifier, attribute, compatible) in [
        ("module", "./session", "", false),
        ("module", "./session.js", "", true),
        ("commonjs", "./session", "", true),
        (
            "commonjs",
            "./session",
            r#" with { "resolution-mode": "import" }"#,
            false,
        ),
    ] {
        let repo = TestRepo::new();
        repo.init_git();
        repo.write(
            "tsconfig.json",
            r#"{"compilerOptions":{"module":"NodeNext","strict":true}}"#,
        );
        repo.write("package.json", format!(r#"{{"type":"{package_type}"}}"#));
        repo.write("session.ts", "export type Session = { id: string };\n");
        let old = format!(
            "import type {{Session}} from '{specifier}'{attribute};\nexport function send(s: Session) {{ return s.id; }}\n"
        );
        repo.write("mailer.ts", &old);
        repo.write(
            "use.ts",
            "import {send} from './mailer.js';\nsend({id:'a'});\n",
        );
        repo.commit_all("base");
        repo.write(
            "mailer.ts",
            old.replace("s: Session)", "s: Session, quiet = false)"),
        );
        assert_local_type_import(&repo, false, compatible);
    }
}

#[test]
fn trailing_optional_parameters_require_complete_staged_type_resolution() {
    let repo = TestRepo::new();
    repo.init_git();
    let old = "import type { Session } from './session.js';\nexport function send(s: Session, retry = 0) { return s.id; }\n";
    repo.write("mailer.ts", old);
    repo.write("session.tsx", "export type Session = { id: string };\n");
    repo.write("feedback.ts", "export type Session = { id: Parameters<typeof import('./mailer.js').send>['length'] extends 1 | 2 ? string : number };\n");
    repo.write("tsconfig.json", r#"{"compilerOptions":{"jsx":"preserve"}}"#);
    repo.write(
        "use.ts",
        "import {send} from './mailer.js';\nsend({id:'a'});\n",
    );
    repo.commit_all("base");
    repo.write("link-target.txt", "feedback.ts");
    let oid = std::process::Command::new("git")
        .args(["hash-object", "-w", "link-target.txt"])
        .current_dir(repo.root())
        .output()
        .unwrap();
    assert!(oid.status.success());
    let oid = String::from_utf8(oid.stdout).unwrap();
    repo.git([
        "update-index",
        "--add",
        "--cacheinfo",
        "120000",
        oid.trim(),
        "session.ts",
    ]);
    repo.git(["commit", "-qm", "linked provider"]);
    repo.write(
        "mailer.ts",
        old.replace("retry = 0)", "retry = 0, quiet = false)"),
    );
    repo.git(["add", "mailer.ts"]);
    assert_local_type_import(&repo, true, false);
}

#[test]
fn trailing_optional_parameters_keep_retargeted_and_dependent_imports_blocking() {
    let old = "import type { Session } from './session';\nexport const key = 'a' as string;\nexport function send(value: Session) { return value.id; }\n";
    let added = old.replace("value: Session)", "value: Session, quiet = false)");
    for (provider, new, change_forwarded_type) in [
        (
            "export type Session = { id: string };",
            added.replace("./session", "./other"),
            false,
        ),
        (
            "export type Session = { id: typeof import('./mailer').key };",
            added.replace("'a' as string", "1 as number"),
            false,
        ),
        (
            "export type { Session } from './other';",
            added.clone(),
            true,
        ),
        ("export type Other = { id: string };", added, false),
    ] {
        let repo = TestRepo::new();
        repo.init_git();
        repo.write("session.ts", provider);
        let other = "export type Session = { id: number };\n";
        repo.write(
            "other.ts",
            if change_forwarded_type {
                other.replace("number", "string")
            } else {
                other.to_owned()
            },
        );
        repo.write("mailer.ts", old);
        repo.write(
            "use.ts",
            "import { send } from './mailer';\nsend({id:'a'});\n",
        );
        repo.commit_all("initial");
        repo.write("mailer.ts", new);
        if change_forwarded_type {
            repo.write("other.ts", other);
        }
        assert_local_type_import(&repo, false, false);
    }
}

#[test]
fn public_signature_type_dependencies_report_changed_contracts() {
    for (before, after, call, changed, compatible) in [
        (
            "type Label = string;\nexport function format(value: Label): string { return String(value); }\n",
            "type Label = number;\nexport function format(value: Label): string { return String(value); }\n",
            "format('open')",
            true,
            false,
        ),
        (
            "type Key = `data-${string}`;\nclass Bag { [read: Key]: number }\nexport function format(): Bag { return new Bag(); }\n",
            "type Key = `attr-${string}`;\nclass Bag { [read: Key]: number }\nexport function format(): Bag { return new Bag(); }\n",
            "format()['data-x']",
            true,
            false,
        ),
        (
            "type E = { keep: `data-${string}`; other: number };\nclass Bag { [read: E['keep']]: number }\nexport function format(): Bag { return new Bag(); }\n",
            "type E = { keep: `attr-${string}`; other: number };\nclass Bag { [read: E['keep']]: number }\nexport function format(): Bag { return new Bag(); }\n",
            "format()['data-x']",
            true,
            false,
        ),
        (
            "type E = { keep: `data-${string}`; other: number };\nclass Bag { [read: E['keep']]: number }\nexport function format(): Bag { return new Bag(); }\n",
            "type E = { keep: `data-${string}`; other: string };\nclass Bag { [read: E['keep']]: number }\nexport function format(): Bag { return new Bag(); }\n",
            "format()['data-x']",
            false,
            false,
        ),
        (
            "interface Options { size: string; }\nexport function format(options: Options): string { return String(options.size); }\n",
            "interface Options { size: number; }\nexport function format(options: Options): string { return String(options.size); }\n",
            "format({ size: 'open' })",
            true,
            false,
        ),
        (
            "type Label = string;\nexport function format(value: Label, legacy?: boolean): string { return String(value); }\n",
            "type Label = number;\nexport function format(value: Label): string { return String(value); }\n",
            "format('open')",
            true,
            false,
        ),
        (
            "type Label = string;\nexport function format(value: Label): string { return String(value); }\n",
            "type Label = number;\nexport function format(value: Label, suffix?: string): string { return String(value); }\n",
            "format('open')",
            true,
            false,
        ),
        (
            "type Label = string;\nexport function format({ label }: { label: Label }): string { return String(label); }\n",
            "type Label = number;\nexport function format({ label }: { label: Label; suffix?: string }): string { return String(label); }\n",
            "format({ label: 'open' })",
            true,
            false,
        ),
        (
            "type Label = string;\nexport function format(value: Label, legacy?: boolean): string { return String(value); }\n",
            "type Label = string;\nexport function format(value: Label): string { return String(value); }\n",
            "format('open')",
            false,
            true,
        ),
        (
            "type Label = string;\nexport function format(value: Label): string { return String(value); }\n",
            "type Label = /* unchanged */ string ;\nexport function format(value: Label): string { return String(value); }\n",
            "format('open')",
            false,
            false,
        ),
        (
            "type Label = string;\nexport function format(value: string): string { return value; }\n",
            "type Label = number;\nexport function format(value: string, extra?: Label): string { return value; }\n",
            "format('open')",
            false,
            true,
        ),
        (
            "type Label = string;\nexport function format(value: string, legacy?: Label): string { return value; }\n",
            "type Label = number;\nexport function format(value: string): string { return value; }\n",
            "format('open')",
            false,
            true,
        ),
    ] {
        let repo = TestRepo::new();
        repo.init_git();
        repo.write("format.ts", before);
        repo.write(
            "app.ts",
            format!("import {{ format }} from './format';\nconsole.log({call});\n"),
        );
        repo.commit_all("initial");
        repo.write("format.ts", after);
        for staged in [false, true] {
            if staged {
                repo.git(["add", "."]);
                repo.write("format.ts", before);
            }
            let output = cargo_bin()
                .args(["review", "--git", "--hook", "--dir"])
                .arg(repo.root())
                .args(if staged { vec!["--staged"] } else { vec![] })
                .output()
                .unwrap();
            let json: serde_json::Value =
                serde_json::from_slice(&output.stderr).unwrap_or_default();
            assert_eq!(
                output.status.code(),
                Some(i32::from(changed)),
                "{after}, staged={staged}: {json}"
            );
            assert_eq!(
                lists(&json["api"]["mod"], "format"),
                changed,
                "{after}: {json}"
            );
            assert_eq!(
                lists(&json["api"]["mod_compat"], "format"),
                compatible,
                "{after}: {json}"
            );
            assert!(
                !lists(&json["api"]["mod_closed"], "format"),
                "{after}: {json}"
            );
            if changed {
                assert!(
                    json["impacts"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|group| group["refs"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|reference| reference["p"] == "app.ts" && reference["ln"] == 1)),
                    "{json}"
                );
            }
        }
    }
}

#[test]
fn public_signature_type_dependencies_cover_return_class_and_variable_contracts() {
    for (declaration, name, call) in [
        (
            "export function format(): Label { return 'open' as any; }",
            "format",
            "format()",
        ),
        (
            "export class View { constructor(public value: Label) {} }",
            "View",
            "new View('open')",
        ),
        (
            "export const format: (value: Label) => string = value => String(value);",
            "format",
            "format('open')",
        ),
        (
            "export const format = (value: Label): string => String(value);",
            "format",
            "format('open')",
        ),
        (
            "export const format = (((value: Label): string => String(value)));",
            "format",
            "format('open')",
        ),
        (
            "class Hidden { value!: Label } export function format(value: Hidden): string { return String(value.value); }",
            "format",
            "format({ value: 'open' })",
        ),
        (
            "class Base { value!: Label } class Hidden extends Base {} export function format(value: Hidden): string { return String(value.value); }",
            "format",
            "format({ value: 'open' })",
        ),
    ] {
        let repo = TestRepo::new();
        repo.init_git();
        let source = format!("type Label = string;\n{declaration}\n");
        repo.write("format.ts", &source);
        repo.write(
            "app.ts",
            format!("import {{ {name} }} from './format';\nconsole.log({call});\n"),
        );
        repo.commit_all("initial");
        repo.write(
            "format.ts",
            source.replace("Label = string", "Label = number"),
        );
        let review = repo.run_json("review", &["--git"]);
        assert!(
            review["api_changes"]["modified"]
                .as_array()
                .unwrap()
                .iter()
                .any(|change| change["name"] == name),
            "{review}"
        );
        assert!(
            review["impact"]["changes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|impact| impact["affected_symbols"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|symbol| symbol["name"] == name)
                    && impact["impacted_callers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|caller| caller["path"] == "app.ts" && caller["line"] == 1)),
            "{review}"
        );
    }
}

#[test]
fn public_signature_type_dependencies_keep_unknown_imports_separate_from_changes() {
    for (specifier, package, compatible) in [("./other", false, false), ("pkg", true, true)] {
        let repo = TestRepo::new();
        repo.init_git();
        let source = format!(
            "import {{ type External }} from '{specifier}';\ntype Unused = string;\nexport function format(value: External): string {{ return String(value); }}\n"
        );
        repo.write("format.ts", &source);
        repo.write("other.ts", "export interface External { value: string }\n");
        repo.write(
            "app.ts",
            "import { format } from './format';\nconsole.log(format({ value: 'open' }));\n",
        );
        if package {
            repo.write("package.json", r#"{"dependencies":{"pkg":"^1.0.0"}}"#);
        }
        repo.commit_all("initial");
        repo.write(
            "format.ts",
            source.replace("Unused = string", "Unused = number"),
        );
        let output = cargo_bin()
            .args(["review", "--git", "--hook", "--dir"])
            .arg(repo.root())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap_or_default();
        assert!(!lists(&json["api"]["mod"], "format"), "{json}");
        repo.write(
            "format.ts",
            source.replace("value: External)", "value: External, extra?: boolean)"),
        );
        let output = cargo_bin()
            .args(["review", "--git", "--hook", "--dir"])
            .arg(repo.root())
            .output()
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap_or_default();
        assert_eq!(
            output.status.code(),
            Some(i32::from(!compatible)),
            "{specifier}: {json}"
        );
        assert_eq!(
            lists(&json["api"]["mod_compat"], "format"),
            compatible,
            "{json}"
        );
        assert_eq!(lists(&json["api"]["mod"], "format"), !compatible, "{json}");
    }
}

#[test]
fn public_signature_type_dependency_impacts_respect_caller_exclusions() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.create_dir_all("ignored");
    repo.write("format.ts", "type Label = string; export function format(value: Label): string { return String(value); }\n");
    repo.write(
        "ignored/app.ts",
        "import { format } from '../format';\nconsole.log(format('open'));\n",
    );
    repo.commit_all("initial");
    repo.write("format.ts", "type Label = number; export function format(value: Label): string { return String(value); }\n");
    let output = cargo_bin()
        .current_dir(repo.root())
        .args(["review", "--git", "--dir", "."])
        .output()
        .unwrap();
    assert!(output.status.success());
    let relative: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        relative["impact"]["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|impact| impact["impacted_callers"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|caller| caller["path"] == "ignored/app.ts")),
        "{relative}"
    );
    for extra in [
        ["--exclude-dir", "ignored"],
        ["--exclude-glob", "ignored/**"],
    ] {
        let review = repo.run_json("review", &["--git", extra[0], extra[1]]);
        assert!(
            review["impact"]["changes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|impact| impact["impacted_callers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .all(|caller| caller["path"] != "ignored/app.ts")),
            "{review}"
        );
    }
}

#[test]
fn public_signature_type_dependency_impacts_use_language_and_import_ownership() {
    let repo = TestRepo::new();
    repo.init_git();
    repo.write("format.ts", "type Label = string;\nexport function format(value: Label): string { return String(value); }\n");
    repo.write("barrel.ts", "export { format } from './format';\n");
    repo.write(
        "app.ts",
        "import { format } from './barrel';\nconsole.log(format('open'));\n",
    );
    repo.write(
        "direct.ts",
        "import { format } from './format';\nconsole.log(format('open'));\n",
    );
    repo.write(
        "other.ts",
        "export function format(value: string): string { return value; }\n",
    );
    repo.write(
        "other_app.ts",
        "import { format } from './other';\nconsole.log(format('open'));\n",
    );
    repo.write(
        "unrelated.rs",
        "fn format(value: &str) {}\nfn main() { format(\"open\"); }\n",
    );
    repo.commit_all("initial");
    repo.write("format.ts", "type Label = number;\nexport function format(value: Label): string { return String(value); }\n");
    let review = repo.run_json("review", &["--git"]);
    let callers: Vec<_> = review["impact"]["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|impact| impact["path"] == "format.ts")
        .flat_map(|impact| impact["impacted_callers"].as_array().into_iter().flatten())
        .map(|caller| caller["path"].as_str().unwrap())
        .collect();
    assert!(callers.contains(&"direct.ts"), "{review}");
    assert!(callers.contains(&"app.ts"), "{review}");
    assert!(!callers.contains(&"other_app.ts"), "{review}");
    assert!(!callers.contains(&"unrelated.rs"), "{review}");
}
