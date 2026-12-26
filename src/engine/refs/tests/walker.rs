use super::*;

#[test]
fn js_signature_site_metadata_preserves_refs_and_counts() {
    use crate::engine::js_occurrence::JsSignatureSite;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("badge.ts");
    std::fs::write(&path, "import { dayLabel } from './days';\ninterface Props { isOpen?: boolean; }\nexport function badge({isOpen}: Props) { const text = '日本語'; return isOpen ? dayLabel(text) : ''; }\n").unwrap();
    let names = vec!["isOpen".to_owned()];
    let single = find_references("isOpen", dir.path(), None).unwrap();
    let ac = build_ac_case_insensitive(&names).unwrap();
    let acs = vec![(0, ac.clone())];
    let path = camino::Utf8Path::from_path(&path).unwrap();
    let batch = find_refs_batch_in_file_indexed::<false>(&names, &acs, path).unwrap();
    let public = find_refs_batch_in_file_indexed::<true>(&names, &acs, path).unwrap();
    assert_eq!(single.len(), 3);
    assert_eq!(ref_fingerprints(&single), ref_fingerprints(&public[0]));
    assert_eq!(batch[0].len(), 2);
    assert!(
        single
            .iter()
            .any(|r| r.line == 2 && r.column == 23 && r.kind == Some(RefKind::Definition))
    );
    assert_eq!(count_refs_in_file(&names, &acs, path).unwrap(), vec![2]);
    struct Recorder(Vec<(usize, usize, JsSignatureSite)>);
    impl RefVisitor for Recorder {
        fn on_ref(&mut self, event: RefVisitEvent<'_>) {
            self.0
                .push((event.line, event.column, event.js_signature_site));
        }
    }
    let mut recorder = Recorder(Vec::new());
    visit_refs_and_defs_in_file_cb(&names, &ac, path, &mut recorder).unwrap();
    assert_eq!(
        recorder.0,
        batch[0]
            .iter()
            .zip([
                JsSignatureSite::NonReference,
                JsSignatureSite::InsensitiveParamUse
            ])
            .map(|(r, site)| (r.line, r.column, site))
            .collect::<Vec<_>>()
    );
}

#[test]
fn rust_lexical_binding_flags_preserve_all_occurrence_and_count_paths() {
    use crate::engine::lexical_binding::LexicalBinding;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runner.rs");
    std::fs::write(&path, "use crate::api::comments;\nfn run() {\n    comments();\n    let comments = vec![1];\n    comments.len();\n    let capture = || comments;\n    crate::api::comments();\n}\n").unwrap();
    let names = vec!["comments".to_string()];
    let single = find_references("comments", dir.path(), None).unwrap();
    let ac = build_ac_case_insensitive(&names).unwrap();
    let acs = vec![(0, ac.clone())];
    let path = camino::Utf8Path::from_path(&path).unwrap();
    let batch = find_refs_batch_in_file_indexed::<false>(&names, &acs, path).unwrap();
    assert_eq!(single.len(), 6);
    assert_eq!(ref_fingerprints(&single), ref_fingerprints(&batch[0]));
    assert_eq!(count_refs_in_file(&names, &acs, path).unwrap(), vec![6]);
    struct Recorder(Vec<(usize, usize, LexicalBinding)>);
    impl RefVisitor for Recorder {
        fn on_ref(&mut self, event: RefVisitEvent<'_>) {
            self.0
                .push((event.line, event.column, event.lexical_binding));
        }
    }
    let mut recorder = Recorder(Vec::new());
    visit_refs_and_defs_in_file_cb(&names, &ac, path, &mut recorder).unwrap();
    let flags = [
        LexicalBinding::Unknown,
        LexicalBinding::Unknown,
        LexicalBinding::RustValueBinding,
        LexicalBinding::RustValueBinding,
        LexicalBinding::RustValueBinding,
        LexicalBinding::Unknown,
    ];
    assert_eq!(
        recorder.0,
        single
            .iter()
            .zip(flags)
            .map(|(reference, flag)| (reference.line, reference.column, flag))
            .collect::<Vec<_>>()
    );
}

#[test]
fn python_lexical_binding_flags_preserve_all_occurrence_and_count_paths() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runner.py");
    std::fs::write(&path, "def main():\n    collect_items = []\n    collect_items.append(1)\n    return len(collect_items)\n").unwrap();
    let names = vec!["collect_items".to_string()];
    let single = find_references("collect_items", dir.path(), None).unwrap();
    let ac = build_ac_case_insensitive(&names).unwrap();
    let acs = vec![(0, ac.clone())];
    let path = camino::Utf8Path::from_path(&path).unwrap();
    let batch = find_refs_batch_in_file_indexed::<false>(&names, &acs, path).unwrap();
    assert_eq!(single.len(), 3);
    assert_eq!(ref_fingerprints(&single), ref_fingerprints(&batch[0]));
    assert_eq!(count_refs_in_file(&names, &acs, path).unwrap(), vec![3]);
    struct Recorder(Vec<(usize, usize, crate::engine::lexical_binding::LexicalBinding)>);
    impl RefVisitor for Recorder {
        fn on_ref(&mut self, event: RefVisitEvent<'_>) {
            self.0
                .push((event.line, event.column, event.lexical_binding));
        }
    }
    let mut recorder = Recorder(Vec::new());
    visit_refs_and_defs_in_file_cb(&names, &ac, path, &mut recorder).unwrap();
    assert_eq!(
        recorder.0,
        single
            .iter()
            .map(|r| (
                r.line,
                r.column,
                crate::engine::lexical_binding::LexicalBinding::FunctionLocal
            ))
            .collect::<Vec<_>>()
    );
}

#[test]
fn bash_function_options_survive_command_prefix_syntax() {
    for command in [
        "LC_ALL=C builtin unset foo\n",
        ">/dev/null command export -f foo\n",
        "builtin \\\nunset foo\n",
        "export \\-f foo\n",
        "typeset -fx foo\n",
        "builtin() { shift; \"$@\"; }\nLC_ALL=C builtin local foo\n",
        "builtin declare -- foo\n",
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("sample.sh"),
            format!("foo() {{ :; }}\n{command}"),
        )
        .unwrap();
        let refs = find_references("foo", dir.path(), None).unwrap();
        assert_eq!(refs.len(), 2, "{command}: {refs:?}");
        let expected = if command == "builtin declare -- foo\n" {
            RefKind::Definition
        } else {
            RefKind::Reference
        };
        assert_eq!(refs[1].kind, Some(expected), "{command}: {refs:?}");
    }
}

#[test]
fn bash_variable_namespace_is_separate_in_semantic_walkers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.sh");
    let source = "foo() { :; }\nfoo=1\necho \"$foo\"\nlocal foo\nexport -f foo\ndeclare -F foo\nreadonly -f foo\nunset -f foo\nunset foo\nunset -v foo\ndeclare -p foo\nbuiltin local foo\ncommand export foo\nbuiltin declare -f foo\ndeclare \"-x\" foo\ndeclare \"$flags\" foo\nfoo\n";
    std::fs::write(&path, source).unwrap();
    let path = camino::Utf8Path::from_path(&path).unwrap();
    let names = vec!["foo".to_string()];
    let ac = build_ac_case_insensitive(&names).unwrap();
    let acs = vec![(0, ac.clone())];
    let occurrences = find_refs_batch_in_file_indexed::<true>(&names, &acs, path).unwrap();
    assert_eq!(occurrences[0].len(), 17);
    let defs: Vec<_> = occurrences[0]
        .iter()
        .filter(|r| r.kind == Some(RefKind::Definition))
        .map(|r| r.line)
        .collect();
    assert_eq!(defs, vec![0, 1, 3, 11, 12, 14]);
    let semantic = find_refs_batch_in_file_indexed::<false>(&names, &acs, path).unwrap();
    let lines: Vec<_> = semantic[0].iter().map(|r| r.line).collect();
    assert_eq!(
        lines,
        vec![0, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]
    );
    struct Recorder(Vec<(usize, bool)>);
    impl RefVisitor for Recorder {
        fn on_ref(&mut self, event: RefVisitEvent<'_>) {
            self.0.push((event.line, event.is_def));
        }
    }
    let mut recorder = Recorder(Vec::new());
    visit_refs_and_defs_in_file_cb(&names, &ac, path, &mut recorder).unwrap();
    assert_eq!(
        recorder.0,
        semantic[0]
            .iter()
            .map(|r| (r.line, r.kind == Some(RefKind::Definition)))
            .collect::<Vec<_>>()
    );
    assert_eq!(count_refs_in_file(&names, &acs, path).unwrap(), vec![14]);
}

/// bash の `trap '<handler>' SIG` 内の関数参照が count 経路 (CountSink) で
/// 非 Definition としてカウントされ、dead-code 判定で生存扱いになることを検証する。
/// 旧実装では trap handler 内は文字列扱いで参照ゼロとなり、`cleanup_signal` のような
/// シグナルハンドラが false-positive で dead として列挙される回帰があった。
#[test]
fn bash_trap_handler_counts_as_non_definition_ref() {
    let source = "cleanup_signal() {\n    exit 1\n}\ntrap 'cleanup_signal 130' INT\ntrap \"cleanup_signal 143\" TERM\n";
    let tree = parser::parse_source(source.as_bytes(), LangId::Bash).expect("parse");
    let defs = definition_node_kinds(LangId::Bash);
    let symbol_names = vec!["cleanup_signal".to_string()];
    let counts = count_refs_for_test(
        tree.root_node(),
        source.as_bytes(),
        &symbol_names,
        defs,
        LangId::Bash,
        1,
    );
    assert_eq!(
        counts[0], 2,
        "bash trap handler 内の関数参照は 2 件カウントされるべき (single+double quoted)"
    );
}

/// `find_references` (CLI の `astro-sight refs --name`) が bash trap handler
/// 内の関数参照を返すこと。Issue #5 で報告された再現を回帰テスト化したもの。
#[test]
fn bash_trap_handler_resolved_in_find_references() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("update_server.sh");
    std::fs::write(
        &script,
        "#!/bin/bash\ncleanup_signal() {\n    local sig_exit=$1\n    exit \"${sig_exit}\"\n}\ntrap 'cleanup_signal 130' INT\ntrap 'cleanup_signal 143' TERM\n",
    )
    .unwrap();

    let refs = find_references("cleanup_signal", dir.path(), None).unwrap();
    // 期待: 定義 1 件 + trap 経由参照 2 件
    let defs: Vec<_> = refs
        .iter()
        .filter(|r| r.kind == Some(RefKind::Definition))
        .collect();
    let non_defs: Vec<_> = refs
        .iter()
        .filter(|r| r.kind != Some(RefKind::Definition))
        .collect();
    assert_eq!(defs.len(), 1, "definition should be 1, got refs={refs:?}");
    assert_eq!(
        non_defs.len(),
        2,
        "trap handler refs should be 2, got refs={refs:?}"
    );
}

/// 引用なし `trap func SIG` (`word` ノード) は通常の identifier 走査で拾われるため、
/// bash_trap_handler_ref_segments 側では二重カウントしないことを検証する。
#[test]
fn bash_trap_unquoted_word_not_double_counted() {
    let source = "cleanup() { exit 1; }\ntrap cleanup INT\n";
    let tree = parser::parse_source(source.as_bytes(), LangId::Bash).expect("parse");
    let defs = definition_node_kinds(LangId::Bash);
    let symbol_names = vec!["cleanup".to_string()];
    let counts = count_refs_for_test(
        tree.root_node(),
        source.as_bytes(),
        &symbol_names,
        defs,
        LangId::Bash,
        1,
    );
    // 引用なし `trap cleanup INT` は通常の word 走査で 1 件として拾われる。
    // bash_trap_handler_ref_segments は raw_string/string のみ対象なので加算しない。
    assert_eq!(counts[0], 1, "unquoted word must not be double-counted");
}

/// visitor 経由の参照イベントは `column` にファイル絶対列 (tree-sitter Point 座標系)、
/// `context_column` に trim 済み context 行内の相対列を運ぶ (インデント行で両者がずれる)。
#[test]
fn ref_visit_event_carries_absolute_and_context_columns() {
    struct Recorder(Vec<(usize, usize, usize, String)>);
    impl RefVisitor for Recorder {
        fn on_ref(&mut self, event: RefVisitEvent<'_>) {
            if !event.is_def {
                self.0.push((
                    event.line,
                    event.column,
                    event.context_column,
                    event.context.to_owned(),
                ));
            }
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let names = vec!["targetFn".to_string()];
    let ac = build_ac_case_insensitive(&names).unwrap();
    let mut recorder = Recorder(Vec::new());
    for (file, source) in [
        (
            "first.ts",
            "function targetFn(): void {}\nfunction run() {\n    targetFn(); targetFn();\n  targetFn(1);\n}\n",
        ),
        ("second.ts", "\n\n\n\tother(targetFn());\r\n"),
    ] {
        let path = dir.path().join(file);
        std::fs::write(&path, source).unwrap();
        let path = camino::Utf8Path::from_path(&path).unwrap();
        visit_refs_and_defs_in_file_cb(&names, &ac, path, &mut recorder).unwrap();
    }

    assert_eq!(
        recorder.0,
        [
            (2, 4, 0, "targetFn(); targetFn();"),
            (2, 16, 12, "targetFn(); targetFn();"),
            (3, 2, 0, "targetFn(1);"),
            (3, 7, 6, "other(targetFn());"),
        ]
        .map(|(row, col, ctx_col, ctx)| (row, col, ctx_col, ctx.to_owned()))
    );
}

/// Rust の参照 usage role 分類 (Issue 2026-07-12-bevy-systemparam-optional-res-impact-fp)。
/// callee / タプル値渡し / 直接引数値渡し / fn 型固定 let / 型付きタプル /
/// 冗長括弧付き method receiver (B-1) を区別する。
#[test]
fn classify_rust_ref_usage_roles() {
    let source = b"fn my_system(x: u32) { let _ = x; }\n\
                   fn register<F>(_f: F) {}\n\
                   fn setup() {\n\
                       my_system(1);\n\
                       register((1, my_system, 2));\n\
                       register(my_system);\n\
                       let pinned: fn(u32) = my_system;\n\
                       let _ = pinned;\n\
                       let typed_tuple: (fn(u32),) = (my_system,);\n\
                       let _ = typed_tuple;\n\
                       let typed_arr: [fn(u32); 1] = [my_system];\n\
                       let _ = typed_arr;\n\
                       let untyped = (my_system,);\n\
                       let _ = untyped;\n\
                       let parens: (fn(u32),) = ((my_system,));\n\
                       let _ = parens;\n\
                       (my_system).after(1);\n\
                       my_system.after(1);\n\
                       let paren_pinned: fn(u32) = (my_system);\n\
                       let _ = paren_pinned;\n\
                   }\n";
    let tree = crate::engine::parser::parse_source(source, LangId::Rust).unwrap();

    // (行, 期待 role) — my_system の参照出現行 (0-indexed)
    let mut roles: Vec<(usize, RefUsageRole)> = Vec::new();
    fn walk(node: Node<'_>, source: &[u8], roles: &mut Vec<(usize, RefUsageRole)>) {
        if node.kind() == "identifier"
            && node.utf8_text(source).ok() == Some("my_system")
            && node.start_position().row >= 3
        {
            roles.push((
                node.start_position().row,
                classify_ref_usage_role(node, LangId::Rust),
            ));
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            walk(child, source, roles);
        }
    }
    walk(tree.root_node(), source, &mut roles);
    roles.sort_by_key(|(row, _)| *row);

    assert_eq!(
        roles,
        vec![
            (3, RefUsageRole::CallCallee),    // my_system(1)
            (4, RefUsageRole::FunctionValue), // (1, my_system, 2) タプル要素
            // register(my_system) の直接引数は、渡し先が fn ポインタ引数
            // (`fn accept(_: fn(u32))`) の場合に型変更で壊れるため blocking 維持
            (5, RefUsageRole::Other),
            (6, RefUsageRole::TypeConstrainedValue), // let pinned: fn(u32) = my_system
            // 明示型付きタプル/配列の要素は fn ポインタ型固定なので blocking 維持
            (8, RefUsageRole::Other), // let typed_tuple: (fn(u32),) = (my_system,)
            (10, RefUsageRole::Other), // let typed_arr: [fn(u32); 1] = [my_system]
            // 型注釈なしは fn item 型に推論され変更へ追随するため格下げ可
            (12, RefUsageRole::FunctionValue), // let untyped = (my_system,)
            // 冗長括弧付きでも外側の明示型を透過検出して blocking 維持
            (14, RefUsageRole::Other), // let parens: (fn(u32),) = ((my_system,))
            // 冗長括弧付き method receiver も透過して FunctionValue に格下げ (B-1)
            (16, RefUsageRole::FunctionValue), // (my_system).after(1)
            (17, RefUsageRole::FunctionValue), // my_system.after(1)
            // 冗長括弧付き fn 型固定 let も透過して blocking (TypeConstrainedValue)
            (18, RefUsageRole::TypeConstrainedValue), // let paren_pinned: fn(u32) = (my_system)
        ],
        "roles: {roles:?}"
    );
}

/// リファクタ後も single / batch Vec / callback / count の 4 経路が一致し続けることを
/// 担保する同値性テスト。7 種 synthetic ref 源 (rust_attr / bash_trap /
/// phpunit_metadata / php_callable_array / php_string_callable / ruby_symbol /
/// cpp_macro_body) + 通常 identifier を言語別 fixture で網羅し、実際に synthetic 参照が
/// 発火していることも確認する。
#[test]
fn ref_walkers_agree_across_all_paths() {
    let rust_src = r#"fn serialize_jst() {}
fn helper() {}
#[derive(Serialize)]
struct Bar {
#[serde(serialize_with = "serialize_jst")]
time: i64,
#[serde(skip_serializing_if = "Option::is_none")]
opt: Option<i64>,
}
fn run() { helper(); let _ = serialize_jst; }
"#;
    let bash_src = r#"cleanup_signal() {
exit 1
}
cleanup_exit() {
echo bye
}
trap 'cleanup_signal 130' INT
trap "cleanup_signal 143" TERM
trap 'cleanup_exit' EXIT
cleanup_signal 0
"#;
    let php_src = r#"<?php
class Ctrl {
/**
 * @dataProvider provideData
 */
public function testThing(): void {
    $this->handle();
}

#[DataProvider('attrData')]
public function testAttr(): void {}

public function provideData(): array { return []; }
public function attrData(): array { return []; }
public function handle(): void {}

public function routes(): void {
    $r = [Ctrl::class, 'handle'];
    $s = 'Ctrl@handle';
}
}
"#;

    let ruby_src = r#"class UsersController
  before_action :set_user, only: %i[show]
  after_action :"log_access"
  def show; end
  def set_user; end
  def log_access; set_user; end
  def payload; { token:, status: 1 }; end
  def token; end
end
"#;
    let c_src = r#"int clamp_impl(int v);
int multi_helper(int x);
#define CLAMP(v) clamp_impl((v)) // multi_helper
#define MULTI(x) \
    multi_helper(x)
int run(int v) { return CLAMP(v) + MULTI(v); }
"#;

    let cases: &[(&str, &str, &[&str])] = &[
        (
            "equiv.rs",
            rust_src,
            &["serialize_jst", "helper", "is_none"],
        ),
        ("equiv.sh", bash_src, &["cleanup_signal", "cleanup_exit"]),
        (
            "equiv.zsh",
            "load_record\nfunction check_revision() {\ncase $1 in\n9.<2->*) return 0 ;;\nesac\n}\nload_record() {\nif { read record } < <(echo sample); then :; fi\n}\n",
            &["check_revision", "load_record"],
        ),
        (
            "equiv.php",
            php_src,
            &["provideData", "attrData", "handle", "testThing"],
        ),
        (
            "equiv.rb",
            ruby_src,
            &["set_user", "log_access", "show", "token", "status"],
        ),
        ("equiv.c", c_src, &["clamp_impl", "multi_helper", "CLAMP"]),
        ("equiv.cpp", c_src, &["clamp_impl", "multi_helper", "CLAMP"]),
    ];

    for (fname, source, names) in cases {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(fname);
        std::fs::write(&path, source).unwrap();
        let utf8_path = camino::Utf8Path::from_path(&path).expect("utf-8 path");
        let name_vec: Vec<String> = names.iter().map(|s| s.to_string()).collect();
        let ac = build_ac_case_insensitive(&name_vec).unwrap();
        let acs = vec![(0usize, ac.clone())];

        // 経路 B: batch Vec
        let batch = find_refs_batch_in_file_indexed::<true>(&name_vec, &acs, utf8_path).unwrap();

        // 経路 C: callback (index 別に (line, column, is_def) を収集)
        struct Rec {
            per_ix: Vec<Vec<(usize, usize, bool)>>,
        }
        impl RefVisitor for Rec {
            fn on_ref(&mut self, e: RefVisitEvent<'_>) {
                self.per_ix[e.sym_ix as usize].push((e.line, e.column, e.is_def));
            }
        }
        let mut rec = Rec {
            per_ix: vec![Vec::new(); name_vec.len()],
        };
        visit_refs_and_defs_in_file_cb(&name_vec, &ac, utf8_path, &mut rec).unwrap();

        // 経路 D: count (非 Definition のみ)
        let counts = count_refs_in_file(&name_vec, &acs, utf8_path).unwrap();

        for (ix, name) in name_vec.iter().enumerate() {
            // 経路 A: single
            let prefilter = SingleNamePrefilter::new(name).unwrap();
            let single = find_refs_in_file(name, utf8_path, &prefilter).unwrap();

            // A == B: (行, 列, 種別, context) 列が完全一致
            let a_key: Vec<_> = single
                .iter()
                .map(|r| (r.line, r.column, r.kind, r.context.clone()))
                .collect();
            let b_key: Vec<_> = batch[ix]
                .iter()
                .map(|r| (r.line, r.column, r.kind, r.context.clone()))
                .collect();
            assert_eq!(a_key, b_key, "single vs batch: {name} in {fname}");

            // 値付きキーそのものは公開の出現検索だけが返す。
            if *fname == "equiv.rb" && name == "status" {
                assert_eq!(batch[ix].len(), 1);
                assert_eq!(batch[ix][0].kind, Some(RefKind::Reference));
                assert!(rec.per_ix[ix].is_empty());
                assert_eq!(counts[ix], 0);
                continue;
            }
            // B == C: (行, 列, is_def) 列が一致
            let b_events: Vec<_> = batch[ix]
                .iter()
                .map(|r| (r.line, r.column, r.kind == Some(RefKind::Definition)))
                .collect();
            assert_eq!(
                rec.per_ix[ix], b_events,
                "callback vs batch: {name} in {fname}"
            );

            // D == 非 Definition 件数
            let non_def = batch[ix]
                .iter()
                .filter(|r| r.kind != Some(RefKind::Definition))
                .count();
            // C/C++ のプロトタイプは出現には含めるが、利用には数えない。
            let prototype = matches!(*fname, "equiv.c" | "equiv.cpp")
                && matches!(name.as_str(), "clamp_impl" | "multi_helper");
            assert_eq!(
                counts[ix] + usize::from(prototype),
                non_def,
                "count vs batch: {name} in {fname}"
            );
        }

        // synthetic 源が実際に発火していること (テストが空振り一致でないこと) を担保。
        let count_of = |n: &str| -> usize {
            name_vec
                .iter()
                .position(|x| x == n)
                .map(|i| counts[i])
                .unwrap_or(0)
        };
        match *fname {
            "equiv.zsh" => {
                assert!(batch[1].iter().any(|r| r.kind == Some(RefKind::Unknown)));
                assert!(batch[1].iter().any(|r| r.kind == Some(RefKind::Reference)));
                assert_eq!(count_of("load_record"), 2);
            }
            // is_none は属性文字列内にのみ出現するので、非定義参照 = rust_attr 発火。
            "equiv.rs" => assert!(count_of("is_none") >= 1, "rust_attr synthetic must fire"),
            // cleanup_exit は trap 内にのみ出現するので、非定義参照 = bash_trap 発火。
            "equiv.sh" => {
                assert!(
                    count_of("cleanup_exit") >= 1,
                    "bash_trap synthetic must fire"
                )
            }
            // provideData/attrData は phpunit metadata 経由でのみ参照される。
            // handle は member_call(1) + callable_array(1) + string_callable(1) = 3。
            "equiv.php" => {
                assert!(
                    count_of("provideData") >= 1,
                    "phpunit docblock synthetic must fire"
                );
                assert!(
                    count_of("attrData") >= 1,
                    "phpunit attribute synthetic must fire"
                );
                assert!(
                    count_of("handle") >= 3,
                    "php callable_array + string_callable synthetics must fire"
                );
            }
            // show / log_access はシンボル (`%i[show]` / `:"log_access"`) でのみ参照される。
            // set_user は `:set_user` と本体内の呼び出しの 2 件。token は値省略キー
            // `{ token: }` でのみ参照され、値付きキー `status: 1` は数えない。
            "equiv.rb" => {
                assert_eq!(count_of("show"), 1, "ruby bare_symbol synthetic must fire");
                assert_eq!(
                    count_of("log_access"),
                    1,
                    "ruby delimited_symbol synthetic must fire"
                );
                assert_eq!(
                    count_of("set_user"),
                    2,
                    "ruby simple_symbol synthetic must fire"
                );
                assert_eq!(
                    count_of("token"),
                    1,
                    "ruby omitted-value hash key synthetic must fire"
                );
                assert_eq!(count_of("status"), 0, "keyed hash key is not a reference");
            }
            // 宣言とコメントを除き、マクロ本体での利用だけを数える。
            "equiv.c" | "equiv.cpp" => {
                assert_eq!(
                    count_of("clamp_impl"),
                    1,
                    "cpp macro body synthetic must fire"
                );
                assert_eq!(
                    count_of("multi_helper"),
                    1,
                    "cpp macro body synthetic must fire (continuation line, not the comment)"
                );
            }
            _ => {}
        }
    }
}

/// Ruby のシンボルリテラル (`:name` / `%i[name]` / `:"name"`) はメソッドの名指しとして
/// 参照に数える。旧実装は identifier ノードしか見ておらず、`before_action :set_user` /
/// `after_action :log_access` / `validate :check_name` 経由でしか呼ばれないメソッドが
/// dead に出ていた (`refs` も定義行しか返さなかった)。値を省略したハッシュキー /
/// キーワード引数 (`{ token: }` / `deliver(token:)`) も `token` を読む式なので数える。
///
/// 対照: 値を伴うハッシュキー `set_user: 1` (`hash_key_symbol`) はキー名であって名指しでは
/// ないので数えず、補間を含む `:"log_#{x}"` は名前が静的に決まらないので数えない。
#[test]
fn ruby_symbol_literals_count_as_references() {
    let source = r#"class UsersController
  before_action :set_user, only: %i[show edit]
  after_action :log_access
  validate :"check_name"
  OPTS = { set_user: 1, status: :ok }
  DYN = :"log_#{1}"
  def set_user; end
  def log_access; end
  def check_name; end
  def show; end
  def unused_one; end
  def payload; { token:, status: 1 }; end
  def notify; deliver(token:); end
  def token; end
end
"#;
    let lang_id = LangId::Ruby;
    let tree = parser::parse_source(source.as_bytes(), lang_id).expect("parse");
    let root = tree.root_node();
    let defs = definition_node_kinds(lang_id);

    let names: Vec<String> = [
        "set_user",
        "log_access",
        "check_name",
        "show",
        "edit",
        "ok",
        "unused_one",
        "token",
        "status",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let counts = count_refs_for_test(root, source.as_bytes(), &names, defs, lang_id, names.len());
    let count_of = |n: &str| counts[names.iter().position(|x| x == n).unwrap()];
    assert_eq!(
        count_of("token"),
        2,
        "値省略のハッシュキー `{{ token: }}` とキーワード引数 `deliver(token:)`"
    );
    assert_eq!(
        count_of("status"),
        0,
        "対照: 値を伴うハッシュキー `status:` は数えない"
    );
    assert_eq!(
        count_of("set_user"),
        1,
        "`:set_user` だけ (ハッシュキー `set_user:` は数えない)"
    );
    assert_eq!(
        count_of("log_access"),
        1,
        "`:log_access` だけ (補間付きシンボルは数えない)"
    );
    assert_eq!(
        count_of("check_name"),
        1,
        "`:\"check_name\"` (delimited_symbol)"
    );
    assert_eq!(count_of("show"), 1, "`%i[show edit]` の show (bare_symbol)");
    assert_eq!(count_of("edit"), 1, "`%i[show edit]` の edit (bare_symbol)");
    assert_eq!(count_of("ok"), 1, "無関係なシンボルも参照に数える (保守側)");
    assert_eq!(
        count_of("unused_one"),
        0,
        "対照: 名指しされないメソッドは 0 件のまま"
    );

    // 位置は `:` / 引用符を除いた名前の先頭を指す。
    let refs =
        collect_single_refs_for_test(root, source.as_bytes(), "log_access", "t.rb", defs, lang_id);
    let positions: Vec<(usize, usize, Option<RefKind>)> =
        refs.iter().map(|r| (r.line, r.column, r.kind)).collect();
    assert_eq!(
        positions,
        [
            (2, 16, Some(RefKind::Reference)),
            (7, 6, Some(RefKind::Definition))
        ],
        "{refs:?}"
    );
    let refs =
        collect_single_refs_for_test(root, source.as_bytes(), "check_name", "t.rb", defs, lang_id);
    assert_eq!(refs[0].line, 3);
    assert_eq!(
        refs[0].column, 13,
        "`validate :\"check_name\"` の引用符の内側"
    );
    let refs =
        collect_single_refs_for_test(root, source.as_bytes(), "token", "t.rb", defs, lang_id);
    let positions: Vec<(usize, usize, Option<RefKind>)> =
        refs.iter().map(|r| (r.line, r.column, r.kind)).collect();
    assert_eq!(
        positions,
        [
            (11, 17, Some(RefKind::Reference)),
            (12, 22, Some(RefKind::Reference)),
            (13, 6, Some(RefKind::Definition))
        ],
        "値省略キーは名前の先頭を指す: {refs:?}"
    );
}

/// C/C++ のマクロ定義本体 (`preproc_arg`) の識別子を参照に数える。tree-sitter-c/cpp は
/// マクロ本体を不透明なテキストとして返すため、旧実装は `#define CLAMP(v) clamp_impl(v)`
/// 経由でしか使われない `clamp_impl` を dead と誤報していた。
///
/// 対照: 行末コメント・ブロックコメント・文字列/文字リテラル (接頭辞 `L` 含む)・数値
/// リテラルの断片 (`0x1Fu` の `Fu` 等) と、`#pragma` の引数は数えない。継続行 (`\` 改行)
/// の 2 行目以降も正しいファイル上の位置を指す。
#[test]
fn cpp_macro_body_identifiers_are_references() {
    let source = r#"#define A(v) foo_a(v) // foo_b
#define B(v) foo_c(v, "foo_d") + 'x' + L"foo_e" + 1e10 + 0x1Fu + 1'000 /* foo_f */
#define C(x) \
    foo_g(x); \
    foo_h(x)
#define D /* foo_i */ foo_j
#pragma foo_k
int foo_l(void);
"#;
    for lang_id in [LangId::C, LangId::Cpp] {
        let tree = parser::parse_source(source.as_bytes(), lang_id).expect("parse");
        let mut segments = Vec::new();
        let mut stack = vec![tree.root_node()];
        while let Some(node) = stack.pop() {
            for (seg, row, col) in cpp_macro_body_ref_segments(node, source.as_bytes(), lang_id) {
                segments.push((seg.to_string(), row, col));
            }
            let mut cursor = node.walk();
            stack.extend(node.children(&mut cursor));
        }
        segments.sort_by_key(|(_, row, col)| (*row, *col));
        let expected: Vec<(String, usize, usize)> = [
            ("foo_a", 0, 13),
            ("v", 0, 19),
            ("foo_c", 1, 13),
            ("v", 1, 19),
            ("foo_g", 3, 4),
            ("x", 3, 10),
            ("foo_h", 4, 4),
            ("x", 4, 10),
            ("foo_j", 5, 22),
        ]
        .iter()
        .map(|(s, r, c)| (s.to_string(), *r, *c))
        .collect();
        assert_eq!(segments, expected, "{lang_id:?}");
    }
}

/// visitor が探さない名前は渡さない。探す名前が 1 つも無いファイルは、構文解析もしない。
#[test]
fn visitor_receives_only_the_names_it_wants() {
    struct Recorder {
        wanted: &'static [usize],
        seen: Vec<u32>,
        trees: usize,
    }
    impl RefVisitor for Recorder {
        fn wants(&self, sym_ix: usize) -> bool {
            self.wanted.contains(&sym_ix)
        }
        fn on_ref(&mut self, event: RefVisitEvent<'_>) {
            self.seen.push(event.sym_ix);
        }
        fn finish_tree(&mut self, _: tree_sitter::Node<'_>, _: &[u8], _: LangId) {
            self.trees += 1;
        }
    }
    let names = ["run", "total"].map(str::to_owned);
    let ac = build_ac_case_insensitive(&names).unwrap();
    let source = b"package shop\n\nfunc f() {\n\trun(total())\n}\n";
    for (wanted, seen, trees) in [
        (&[0, 1][..], &[0, 1][..], 1),
        (&[1], &[1], 1),
        (&[], &[], 0),
    ] {
        let mut recorder = Recorder {
            wanted,
            seen: Vec::new(),
            trees: 0,
        };
        visit_refs_and_defs_in_source_cb(
            &names,
            &ac,
            camino::Utf8Path::new("a.go"),
            &parser::SourceBuf::Vec(source.to_vec()),
            &mut recorder,
        )
        .unwrap();
        assert_eq!((recorder.seen.as_slice(), recorder.trees), (seen, trees));
    }
}
