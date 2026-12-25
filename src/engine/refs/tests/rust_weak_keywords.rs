//! Rust の token tree の中の弱いキーワード (`default`・`gen`・`union`) の扱い。

use super::*;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};

/// `name` の出現を (行, 列) の昇順で返す (どちらも 0 始まり)。
fn positions(source: &str, name: &str) -> Vec<(usize, usize)> {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("lib.rs");
    std::fs::write(&file, source).unwrap();
    let path = camino::Utf8Path::from_path(&file).unwrap();
    let prefilter = SingleNamePrefilter::new(name).unwrap();
    let mut found: Vec<(usize, usize)> = find_refs_in_file(name, path, &prefilter)
        .unwrap()
        .iter()
        .map(|reference| (reference.line, reference.column))
        .collect();
    found.sort_unstable();
    found
}

/// 構文エラーが無いことを確かめ、`identifier` ノードの文字列を出現順に返す。
fn identifier_texts(source: &str) -> Vec<String> {
    let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
    assert!(
        !tree.root_node().has_error(),
        "{}",
        tree.root_node().to_sexp()
    );
    let mut found = Vec::new();
    let _: std::ops::ControlFlow<()> = walk_preorder(tree.root_node(), Children::All, |node, _| {
        if node.kind() == "identifier" {
            found.push(node.utf8_text(source.as_bytes()).unwrap().to_owned());
        }
        std::ops::ControlFlow::Continue(Walk::Descend)
    });
    found
}

#[test]
fn rust_weak_keywords_in_macro_arguments_are_references() {
    let source = "\
fn check() {
    assert_eq!(crate::sets::union(1, 2), 3);
    println!(\"{}\", crate::bag::Bag::default());
    let _v = vec![crate::ids::gen(1)];
    m! { union(1, 2) }
    assert!(a.union(&b).count() > 0);
    let _n = vec![vec![gen(1)]];
}
";
    assert_eq!(positions(source, "union"), vec![(1, 28), (4, 9), (5, 14)]);
    assert_eq!(positions(source, "default"), vec![(2, 36)]);
    assert_eq!(positions(source, "gen"), vec![(3, 30), (6, 23)]);
}

#[test]
fn rust_weak_keywords_outside_macros_and_ordinary_names_are_unchanged() {
    let source = "\
fn check() {
    let _a = crate::sets::union(1, 2);
    let _b = vec![raw(1), auto(2), safe(3), r#gen(4)];
    assert_eq!(crate::sets::merge(1, 2), 3);
}
";
    assert_eq!(positions(source, "union"), vec![(1, 26)]);
    assert_eq!(positions(source, "raw"), vec![(2, 18)]);
    assert_eq!(positions(source, "auto"), vec![(2, 26)]);
    assert_eq!(positions(source, "safe"), vec![(2, 35)]);
    assert_eq!(positions(source, "merge"), vec![(3, 28)]);
    assert_eq!(positions(source, "gen"), vec![(2, 44)]);
}

#[test]
fn rust_token_tree_keeps_strict_keywords_and_metavariables() {
    let source = "\
macro_rules! mk {
    (default, $default:expr, $union:ident) => { $crate::sets::union($default) };
}
m! { union Raw { a: u8 } }
m! { default impl T for U {} }
m! { gen { yield 1; } }
m! { fn helper() {} struct S; impl S {} let x = y as u8; }
#[serde(default = \"path\")]
struct B;
";
    assert_eq!(
        identifier_texts(source),
        [
            "mk", "default", "sets", "union", "m", "union", "Raw", "a", "m", "default", "T", "U",
            "m", "gen", "yield", "m", "helper", "S", "S", "x", "y", "serde", "default",
        ]
    );
    // マクロの外の定義は、これまでどおりキーワードとして読む。
    let outside = "union U { a: u8 }\nimpl Default for B { fn default() -> Self { B } }\n";
    let tree = parser::parse_source(outside.as_bytes(), LangId::Rust).unwrap();
    assert_eq!(
        tree.root_node().named_child(0).unwrap().kind(),
        "union_item"
    );
    assert_eq!(identifier_texts(outside), ["default", "B"]);
}
