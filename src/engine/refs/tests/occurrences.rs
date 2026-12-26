use super::*;

fn occurrences(file: &str, source: &str, name: &str) -> Vec<SymbolReference> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(file), source).unwrap();
    let mut single = find_references(name, dir.path(), None).unwrap();
    let names = [name.to_string(), "unrelated".into()];
    let batch = find_references_batch(&names, dir.path(), None).unwrap();
    let found = batch.get(name).map(Vec::as_slice).unwrap_or_default();
    assert_eq!(
        ref_fingerprints(&single),
        ref_fingerprints(found),
        "{file}: {name}"
    );
    assert!(
        found
            .iter()
            .chain(&single)
            .all(|r| !r.context.as_deref().unwrap().contains('\u{feff}'))
    );
    single.sort_by_key(|r| (r.line, r.column));
    single
}

fn check(file: &str, source: &str, name: &str, expected: &[(usize, usize, bool)]) {
    let refs = occurrences(file, source, name);
    let actual: Vec<_> = refs
        .iter()
        .map(|r| {
            (
                r.line,
                r.column,
                matches!(r.kind, Some(RefKind::Definition)),
            )
        })
        .collect();
    assert_eq!(actual, expected, "{file}: {name}: {refs:?}");
}

#[test]
fn js_unicode_escapes_preserve_original_declarations_and_calls() {
    let escaped = r"export function \u0066oo() {} f\u{6F}o(); \u0066ox();";
    for file in ["a.js", "a.ts", "a.tsx"] {
        let refs = occurrences(file, escaped, "foo");
        assert_eq!(refs.len(), 2, "{file}: {refs:?}");
        assert_eq!(refs[0].kind, Some(RefKind::Definition));
        assert_eq!(refs[1].kind, Some(RefKind::Reference));
        assert_eq!((refs[0].column, refs[1].column), (16, 30));
        assert!(refs.iter().all(|r| r.context.as_deref() == Some(escaped)));
        check(file, escaped, "fox", &[(0, 42, false)]);
        check(file, "foo(); fox();", r"\u0066oo", &[(0, 0, false)]);
        check(
            file,
            r"foo(); \u0066oo();",
            "foo",
            &[(0, 0, false), (0, 7, false)],
        );
    }
}

#[test]
fn js_shorthand_bindings_and_assignment() {
    let source = "function f({ a }) { return a; }\nconst g = ({ a = 1 }) => a;\nfor (const { a } of xs) {}\ntry {} catch ({ a }) {}\n({ a } = obj);\nconst { a } = obj;";
    for file in ["a.js", "a.ts", "a.tsx"] {
        check(
            file,
            source,
            "a",
            &[
                (0, 13, true),
                (0, 27, false),
                (1, 13, true),
                (1, 25, false),
                (2, 13, true),
                (3, 16, true),
                (4, 3, false),
                (5, 8, true),
            ],
        );
    }
}

#[test]
fn rust_closure_bindings_and_captures() {
    let source = "fn f() {\nlet g = |plain: i32| plain + captured;\nlet h = |plain| format!(\"{plain}\");\n}";
    check(
        "a.rs",
        source,
        "plain",
        &[(1, 9, true), (1, 21, false), (2, 9, true), (2, 26, false)],
    );
    check("a.rs", source, "captured", &[(1, 29, false)]);
}

#[test]
fn kotlin_both_interpolations() {
    check(
        "a.kt",
        r#"fun f() = "hi $userName ${userName}""#,
        "userName",
        &[(0, 15, false), (0, 26, false)],
    );
}

#[test]
fn ruby_setter_operator_and_keyword() {
    let methods = "def level=(v); end\ndef <=>(o); end";
    check("a.rb", methods, "level=", &[(0, 4, true)]);
    check("a.rb", methods, "level", &[(0, 4, true)]);
    check("a.rb", methods, "<=>", &[(1, 4, true)]);
    let calls = "b.level = 3\nb.level\nlevel = 3";
    check("a.rb", calls, "level=", &[(0, 2, false)]);
    check(
        "a.rb",
        calls,
        "level",
        &[(0, 2, false), (1, 2, false), (2, 0, true)],
    );
    check(
        "a.rb",
        "draw(name: 1)\n{ name: 1 }\n{ name: }",
        "name",
        &[(0, 5, false), (1, 2, false), (2, 2, false)],
    );
}

#[test]
fn csharp_both_lambda_parameters() {
    let source =
        "class C { void F() {\nxs.FindAll(item => item > 1);\nxs.FindAll((item) => item > 1);\n} }";
    assert_eq!(occurrences("a.cs", source, "item").len(), 4);
}

#[test]
fn swift_projection_preserves_dollar_name() {
    check("a.swift", "use($query)", "query", &[(0, 5, false)]);
    check("a.swift", "use($query)", "$query", &[(0, 4, false)]);
    assert!(occurrences("a.swift", "let f = { $0 }", "0").is_empty());
}

#[test]
fn labels_and_jumps() {
    check(
        "a.java",
        "class C { void f(){ outer: for (;;) { continue outer; } } }",
        "outer",
        &[(0, 20, true), (0, 47, false)],
    );
    for file in ["a.c", "a.cpp"] {
        check(
            file,
            "void f(){goto fail; fail: return;}",
            "fail",
            &[(0, 14, false), (0, 20, true)],
        );
    }
    check(
        "a.go",
        "package p\nfunc f(){goto fail; fail: return}",
        "fail",
        &[(1, 14, false), (1, 20, true)],
    );
    for file in ["a.js", "a.ts", "a.tsx"] {
        check(
            file,
            "outer: for (;;) {continue outer;}",
            "outer",
            &[(0, 0, true), (0, 26, false)],
        );
    }
}

#[test]
fn python_parameter_names_and_aliases_only() {
    let source = "def f(pa, pb=val, *pargs, pc: typ, pd: str=val, **pkw):\n    pass\ntype Pair = tuple[int, int]\ntype Box[T] = list[T]\nf(pb=val)";
    for name in [
        "pa", "pb", "pargs", "pc", "pd", "pkw", "Pair", "Box", "typ", "val", "T",
    ] {
        let refs = occurrences("a.py", source, name);
        assert!(!refs.is_empty(), "{name}");
        for r in refs {
            assert_eq!(
                matches!(r.kind, Some(RefKind::Definition)),
                r.line != 4 && !matches!(name, "typ" | "val" | "T"),
                "{name}: {r:?}"
            );
        }
    }
}

#[test]
fn bom_does_not_shift_first_line() {
    check(
        "a.ts",
        "\u{feff}const mark = mark;\nmark();",
        "mark",
        &[(0, 6, true), (0, 13, false), (1, 0, false)],
    );
}

#[test]
fn analysis_still_excludes_shadowing() {
    struct Impact;
    impl RefVisitor for Impact {
        fn on_ref(&mut self, event: RefVisitEvent<'_>) {
            panic!("影響分析の対象外の出現がある行 {}", event.line);
        }
    }
    for (file, source, name) in [
        (
            "a.rs",
            "fn f() { let g = |plain: i32| plain + captured; }",
            "plain",
        ),
        ("a.js", "function f({ a }) { return 1; }", "a"),
        ("a.rb", "draw(name: 1)", "name"),
    ] {
        let path = camino::Utf8Path::new(file);
        let (tree, lang) = parser::parse_file(path, source.as_bytes()).unwrap();
        let names = [name.to_owned()];
        let root = tree.root_node();
        let ac = build_ac_case_insensitive(&names).unwrap();
        let buffer = parser::SourceBuf::Vec(source.as_bytes().to_vec());
        visit_refs_and_defs_in_source_cb(&names, &ac, path, &buffer, &mut Impact).unwrap();
        assert!(find_references_in_tree(&names, root, source.as_bytes(), lang, path)[0].is_empty());
        assert_eq!(
            count_refs_for_test(
                root,
                source.as_bytes(),
                &names,
                definition_node_kinds(lang),
                lang,
                1
            ),
            [0]
        );
    }
}
