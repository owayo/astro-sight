//! 依存の無い別の package の、同じ名前の定数・static・型・trait を影響に出さない (Issue #845)。
//!
//! 関数の側 (Issue #833) と同じ workspace の形で、`shop/src/stock.rs` の非公開の宣言を 7 種類まとめて変える。
//! `tally` は同じ名前の宣言を自分で持ち、1 行に 1 つずつ使う。

use super::*;

/// 変えた宣言の名前。`READER` はこの順に 1 行ずつ使う。
const NAMES: [&str; 7] = ["LIMIT", "RATE", "Kind", "Item", "Raw", "Total", "Shape"];
const STOCK_ITEMS: &str = "mod detail;

const LIMIT: usize = 2;
static RATE: usize = 3;
enum Kind { Small, Large }
struct Item(usize);
union Raw { whole: u32 }
type Total = usize;
trait Shape { fn area(&self) -> usize; }

pub struct Square(usize);

impl Shape for Square {
    fn area(&self) -> usize {
        self.0
    }
}

fn rank(kind: Kind) -> usize {
    match kind {
        Kind::Small => 1,
        Kind::Large => 2,
    }
}

pub fn run() -> usize {
    let total: Total = 1;
    let raw = unsafe { Raw { whole: 1 }.whole } as usize;
    let limit: usize = LIMIT + RATE;
    limit + rank(Kind::Large) + Item(1).0 + Square(2).area() + raw + total as usize + detail::size()
}
";
const DETAIL_ITEMS: &str = "pub fn size() -> usize {
    let raw: u32 = unsafe { super::Raw { whole: 2 }.whole };
    let total: super::Total = 2;
    let limit: usize = super::LIMIT + super::RATE;
    let area = super::Shape::area(&super::Square(2));
    limit + super::rank(super::Kind::Small) + super::Item(2).0 + raw as usize + total + area
}
";
const READER: &str = "const LIMIT: usize = 3;
static RATE: usize = 4;
#[derive(Debug)]
enum Kind { Small, Large }
struct Item(usize);
union Raw { whole: u32 }
type Total = usize;
trait Shape { fn area(&self) -> usize; }

impl Shape for usize {
    fn area(&self) -> usize {
        *self
    }
}

fn main() {
    println!(\"{}\", LIMIT + 1);
    println!(\"{}\", RATE + 1);
    println!(\"{:?} {:?}\", Kind::Small, Kind::Large);
    println!(\"{}\", Item(3).0);
    println!(\"{}\", unsafe { Raw { whole: 3 }.whole });
    println!(\"{}\", 3 as Total);
    println!(\"{}\", Shape::area(&5usize));
}
";
const PLAIN_MAIN: &str = "mod stock;\n\nfn main() {\n    println!(\"{}\", stock::run());\n}\n";
const DETAIL_PATH: &str = "shop/src/stock/detail.rs";
const READER_PATH: &str = "tally/src/main.rs";

/// 7 種類の宣言の型・列挙子・フィールド・メソッドの引数を変え、使う側も直した版。
fn retyped(source: &str) -> String {
    [
        ("const LIMIT: usize = 2;", "const LIMIT: u32 = 2;"),
        ("static RATE: usize = 3;", "static RATE: u32 = 3;"),
        (
            "enum Kind { Small, Large }",
            "enum Kind { Small(u8), Large }",
        ),
        ("struct Item(usize);", "struct Item(usize, u8);"),
        ("union Raw { whole: u32 }", "union Raw { whole: u64 }"),
        ("type Total = usize;", "type Total = u32;"),
        (
            "trait Shape { fn area(&self) -> usize; }",
            "trait Shape { fn area(&self, scale: usize) -> usize; }",
        ),
        (
            "    fn area(&self) -> usize {\n        self.0\n",
            "    fn area(&self, scale: usize) -> usize {\n        self.0 * scale\n",
        ),
        ("Kind::Small =>", "Kind::Small(_) =>"),
        ("= LIMIT + RATE;", "= LIMIT as usize + RATE as usize;"),
        ("Item(1).0", "Item(1, 0).0"),
        ("Square(2).area()", "Square(2).area(1)"),
        ("let raw: u32", "let raw: u64"),
        (
            "= super::LIMIT + super::RATE;",
            "= super::LIMIT as usize + super::RATE as usize;",
        ),
        ("&super::Square(2))", "&super::Square(2), 1)"),
        ("super::Item(2).0", "super::Item(2, 0).0"),
        ("super::Kind::Small)", "super::Kind::Small(1))"),
        ("raw as usize + total +", "raw as usize + total as usize +"),
    ]
    .into_iter()
    .fold(source.to_owned(), |text, (old, new)| text.replace(old, new))
}

/// `files` で足すか置き換えた workspace で、`shop/src/stock.rs` と `updated` のファイルを新しい宣言に直す。
fn items_workspace(files: &[(&str, &str)], updated: &[&str]) -> TestRepo {
    let mut all = vec![
        ("Cargo.toml", SHOP_WORKSPACE),
        ("shop/Cargo.toml", SHOP),
        ("tally/Cargo.toml", TALLY),
        ("shop/src/main.rs", SHOP_MAIN),
        ("shop/src/prices.rs", PRICES),
        ("shop/src/prices_table.rs", PRICES_TABLE),
        ("shop/src/stock.rs", STOCK_ITEMS),
        (DETAIL_PATH, DETAIL_ITEMS),
        (READER_PATH, READER),
    ];
    for (path, content) in files {
        all.retain(|(existing, _)| existing != path);
        all.push((path, content));
    }
    let changes: Vec<(&str, String)> = all
        .iter()
        .filter(|(path, _)| *path == "shop/src/stock.rs" || updated.contains(path))
        .map(|(path, content)| (*path, retyped(content)))
        .collect();
    let changes: Vec<(&str, &str)> = changes
        .iter()
        .map(|(path, content)| (*path, content.as_str()))
        .collect();
    changed_repo(&all, &changes)
}

/// `impact` の未解決の行のうち、`path` の行に出た名前。
fn names_in(lines: &[String], path: &str) -> Vec<String> {
    let mut found: Vec<String> = lines
        .iter()
        .filter(|line| line.starts_with(&format!("→ {path}:")))
        .flat_map(|line| {
            let names = line.split_once('[').unwrap().1.trim_end_matches(']');
            names.split(", ").map(str::to_owned).collect::<Vec<_>>()
        })
        .collect();
    found.sort();
    found.dedup();
    found
}

fn sorted_names() -> Vec<String> {
    let mut names = NAMES.map(str::to_owned).to_vec();
    names.sort();
    names
}

/// 変更元を使う子モジュールに出る名前。`impl Shape for Square` の引数の変わった `area` も入る。
fn names_in_child() -> Vec<String> {
    [sorted_names(), vec!["area".to_owned()]].concat()
}

/// `include!` と外部の子モジュールの有無、`pub(crate)` かどうかによらず、作業ツリーと index で同じ判定になる。
#[test]
fn rust_private_items_ignore_packages_without_a_dependency() {
    let leaf = STOCK_ITEMS
        .replace("mod detail;\n\n", "")
        .replace(" + detail::size()", "");
    let crate_visible = [
        "const LIMIT",
        "static RATE",
        "enum Kind",
        "struct Item",
        "union Raw",
        "type Total",
        "trait Shape",
    ]
    .into_iter()
    .fold(STOCK_ITEMS.to_owned(), |stock, declaration| {
        stock.replace(declaration, &format!("pub(crate) {declaration}"))
    });
    assert_eq!(crate_visible.matches("pub(crate) ").count(), NAMES.len());
    for (name, files) in [
        (
            "child",
            vec![("shop/src/main.rs", PLAIN_MAIN), ("shop/src/prices.rs", "")],
        ),
        ("include and child", vec![]),
        ("include", vec![("shop/src/stock.rs", leaf.as_str())]),
        (
            "crate-visible declarations",
            vec![("shop/src/stock.rs", crate_visible.as_str())],
        ),
    ] {
        let repo = items_workspace(&files, &[DETAIL_PATH]);
        if name == "include and child" {
            // 変更元を使う子モジュールは、直した後も context に残る。
            let callers = callers(&repo);
            assert!(!callers.is_empty(), "{callers:?}");
            assert!(
                callers.iter().all(|(path, _)| path == DETAIL_PATH),
                "{callers:?}"
            );
            // refs は名前の出現をそのまま返す。
            let refs = repo.run_json("refs", &["--name", "Kind"]);
            let found = refs["refs"].as_array().unwrap();
            assert!(
                found.iter().any(|found| found["path"] == READER_PATH),
                "{refs}"
            );
        }
        assert_eq!(impact_with(&repo, &[]), (0, Vec::new()), "{name}");
        repo.stage_all();
        assert_eq!(impact_with(&repo, &["--staged"]), (0, Vec::new()), "{name}");
        assert_eq!(hook_with(&repo, &["--staged"]), (0, Vec::new()), "{name}");
    }
}

/// 参照元が `shop` も使うライブラリでも、書いた場所で解決すると確かめられる位置 (標準の derive を付けた型の
/// フィールド・配列の長さ・パターン・標準のマクロ) は外す。トークンが外へ出ない package では、知らないマクロや
/// derive・属性の引数も外す。初期値だけの変更では、情報提供の側にも出さない。
#[test]
fn rust_private_items_ignore_every_position_that_cannot_reach_them() {
    let uses = format!("{SHOP}\n[dependencies]\ntally = {{ path = \"../tally\" }}\n");
    let helper = format!("{TALLY}\n[dependencies]\nhelper = \"1\"\n");
    let library = "mod items;\nmod order;\npub use order::sizes;\n";
    let definitions = "pub const LIMIT: usize = 3;\n\n#[derive(Debug, Clone, PartialEq)]\npub enum Kind { Small, Large }\n\n#[derive(Debug, Clone, PartialEq)]\npub struct Item {\n    pub kind: Kind,\n}\n";
    let order = "use crate::items::{Item, Kind, LIMIT};\n\n#[derive(Debug, Clone)]\nstruct Order {\n    items: Vec<Item>,\n    bytes: [u8; LIMIT],\n}\n\nfn name(size: usize) -> &'static str {\n    match size {\n        LIMIT => \"limit\",\n        _ => \"other\",\n    }\n}\n\npub fn sizes() -> usize {\n    let items = vec![Item { kind: Kind::Small }, Item { kind: Kind::Large }];\n    let order = Order { items, bytes: [0; LIMIT] };\n    assert_ne!(order.items[0].kind, Kind::Large, \"{order:?}\");\n    name(order.bytes.len()).len()\n}\n";
    let external = "use helper::*;\n\nconst LIMIT: usize = 3;\n\n#[derive(Serialize)]\nstruct Item(usize);\n\n#[derive(Parser)]\nstruct Args {\n    #[arg(default_value_t = LIMIT)]\n    limit: usize,\n    #[serde(flatten)]\n    item: Item,\n}\n\n#[helper::main]\nasync fn main() {\n    helper::info!(\"{}\", LIMIT);\n    let _: Option<Item> = None;\n}\n";
    for (name, files) in [
        (
            "library used by the owner",
            vec![
                ("shop/Cargo.toml", uses.as_str()),
                ("tally/src/lib.rs", library),
                ("tally/src/items.rs", definitions),
                ("tally/src/order.rs", order),
                (READER_PATH, "fn main() {}\n"),
            ],
        ),
        (
            "binary with unknown macros",
            vec![
                ("tally/Cargo.toml", helper.as_str()),
                (READER_PATH, external),
            ],
        ),
    ] {
        let repo = items_workspace(&files, &[DETAIL_PATH]);
        for extra in STAGED {
            if !extra.is_empty() {
                repo.stage_all();
            }
            assert_eq!(
                impact_with(&repo, extra),
                (0, Vec::new()),
                "{name} {extra:?}"
            );
            let callers = callers_with(&repo, extra);
            assert!(
                callers.iter().all(|(path, _)| path == DETAIL_PATH),
                "{name} {extra:?}: {callers:?}"
            );
        }
    }

    // 初期値だけの変更。子モジュールの読み取りは、今までどおり情報提供に出る。
    let limit = "const LIMIT: usize = 2;";
    let repo = shop_workspace(
        &[
            (
                "shop/src/stock.rs",
                "mod detail;\n\nconst LIMIT: usize = 2;\n\npub fn run() -> usize {\n    LIMIT + detail::size()\n}\n",
            ),
            (
                DETAIL_PATH,
                "pub fn size() -> usize {\n    super::LIMIT\n}\n",
            ),
            (
                READER_PATH,
                "use std::collections::*;\n\nconst LIMIT: usize = 3;\n\nfn main() {\n    let limit = LIMIT;\n    println!(\"{limit} {}\", LIMIT);\n    let _: BTreeMap<usize, usize> = BTreeMap::new();\n}\n",
            ),
        ],
        &[],
    );
    let stock = std::fs::read_to_string(repo.root().join("shop/src/stock.rs")).unwrap();
    assert!(stock.contains(limit));
    repo.write(
        "shop/src/stock.rs",
        stock.replace(limit, "const LIMIT: usize = 5;"),
    );
    for extra in STAGED {
        if !extra.is_empty() {
            repo.stage_all();
        }
        assert_eq!(impact_with(&repo, extra), (0, Vec::new()), "{extra:?}");
        assert_eq!(
            callers_with(&repo, extra),
            [(DETAIL_PATH.to_owned(), 1)],
            "{extra:?}"
        );
        let context = repo.run_json("context", &[&["--git"], extra].concat());
        let read = &context["changes"][0]["informational_callers"][0];
        assert_eq!(read["path"], DETAIL_PATH, "{extra:?}: {context}");
    }
}

/// 子モジュールの直し忘れは、その行だけを報告する。
#[test]
fn rust_private_items_keep_the_stale_child() {
    let repo = items_workspace(&[], &[]);
    for extra in STAGED {
        if !extra.is_empty() {
            repo.stage_all();
        }
        let (code, lines) = impact_with(&repo, extra);
        assert_eq!(code, 1, "{extra:?}");
        assert_eq!(names_in(&lines, DETAIL_PATH), names_in_child(), "{lines:?}");
        assert!(
            lines.iter().all(|line| line.contains(DETAIL_PATH)),
            "{extra:?}: {lines:?}"
        );
    }
}

/// `tally` が `shop` に依存すれば、7 種類とも残す (どの名前の行も、外す証明が無ければ報告する)。
#[test]
fn rust_private_items_keep_dependent_packages() {
    let library = "mod prices;\nmod stock;\n\npub mod api {\n    pub type Public = crate::stock::api::Public;\n}\n\npub fn report() -> usize {\n    prices::first() as usize + stock::run()\n}\n";
    let stock = format!("{STOCK_ITEMS}\npub mod api {{\n    pub type Public = super::Total;\n}}\n");
    let shop_main = "fn main() {\n    println!(\"{}\", shop::report());\n}\n";
    let on_shop = format!("{TALLY}\n[dependencies]\nshop = {{ path = \"../shop\" }}\n");
    let members = SHOP_WORKSPACE.replace("\"tally\"]", "\"tally\", \"third\"]");
    let third =
        TALLY.replace("tally", "third") + "\n[dependencies]\nshop = { path = \"../shop\" }\n";
    let on_third = format!("{TALLY}\n[dependencies]\nthird = {{ path = \"../third\" }}\n");
    let alias = "use third::*;\n\nfn main() {\n    let total: Total = 1usize;\n    println!(\"{}\", total);\n}\n";
    let shared = [
        ("shop/src/lib.rs", library),
        ("shop/src/main.rs", shop_main),
        ("shop/src/stock.rs", stock.as_str()),
    ];
    for (name, files, expected) in [
        (
            "direct dependency",
            vec![("tally/Cargo.toml", on_shop.as_str())],
            sorted_names(),
        ),
        // 公開の別名を第三の package が同じ名前で出し直す。変更の後は `tally` の行が壊れる。
        (
            "alias through another package",
            vec![
                ("Cargo.toml", members.as_str()),
                ("third/Cargo.toml", third.as_str()),
                ("third/src/lib.rs", "pub use shop::api::Public as Total;\n"),
                ("tally/Cargo.toml", on_third.as_str()),
                (READER_PATH, alias),
            ],
            vec!["Total".to_owned()],
        ),
    ] {
        let files = [&shared[..], &files].concat();
        let repo = items_workspace(&files, &[DETAIL_PATH]);
        for extra in STAGED {
            if !extra.is_empty() {
                repo.stage_all();
            }
            let (code, lines) = impact_with(&repo, extra);
            assert_eq!(code, 1, "{name} {extra:?}");
            assert_eq!(
                names_in(&lines, READER_PATH),
                expected,
                "{name} {extra:?}: {lines:?}"
            );
        }
    }
}

/// 列挙子だけを import して使う子モジュール。
const VARIANT_CHILD: &str =
    "use super::Kind::*;\n\npub fn size() -> usize {\n    super::rank(Small)\n}\n";

/// 使う所が見えない宣言があっても、同じファイルのほかの宣言の行は外す。
#[test]
fn rust_private_items_ignore_packages_beside_other_hidden_uses() {
    let repo = items_workspace(&[(DETAIL_PATH, VARIANT_CHILD)], &[]);
    for extra in STAGED {
        if !extra.is_empty() {
            repo.stage_all();
        }
        let (code, lines) = impact_with(&repo, extra);
        assert_eq!(code, 1, "{extra:?}");
        assert_eq!(
            names_in(&lines, READER_PATH),
            ["Kind"],
            "{extra:?}: {lines:?}"
        );
    }
}

/// 使う所が見えない宣言は、別の package の行を残す (`kept` の名前)。どれも変更の前はコンパイルでき、`broken` の
/// ファイルは変更の後に壊れるのに、その行は未解決の影響に出ない。`tally` の行まで外すと、壊れる所があるのに
/// hook が通ってしまう。
#[test]
fn rust_private_items_keep_packages_beside_hidden_uses() {
    let copy_main = SHOP_MAIN
        .replace("mod stock;", "mod copy;\nmod stock;")
        .replace("stock::run());", "stock::run() + copy::again());");
    let copy = "include!(\"stock.rs\");\n\npub fn again() -> usize {\n    LIMIT + run()\n}\n";
    let crate_visible = STOCK_ITEMS
        .replace("enum Kind", "pub(crate) enum Kind")
        .replace("fn rank", "pub(crate) fn rank");
    let sibling_main = SHOP_MAIN
        .replace("mod stock;", "mod shelf;\nmod stock;")
        .replace("stock::run());", "stock::run() + shelf::level());");
    for (name, files, updated, broken, kept) in [
        (
            "the owner is included elsewhere",
            vec![
                ("shop/src/main.rs", copy_main.as_str()),
                ("shop/src/copy.rs", copy),
                ("shop/src/detail.rs", "pub fn size() -> usize {\n    1\n}\n"),
            ],
            vec![DETAIL_PATH],
            "shop/src/copy.rs",
            sorted_names(),
        ),
        (
            "a child includes a type position",
            vec![
                (DETAIL_PATH, "use super::Total;\ninclude!(\"uses.rs\");\n"),
                (
                    "shop/src/stock/uses.rs",
                    "pub fn size() -> usize {\n    let total: Total = 2;\n    total\n}\n",
                ),
            ],
            vec![],
            "shop/src/stock/uses.rs",
            vec!["Total".to_owned()],
        ),
        (
            "a child imports the variants",
            vec![(DETAIL_PATH, VARIANT_CHILD)],
            vec![],
            DETAIL_PATH,
            vec!["Kind".to_owned()],
        ),
        (
            "a sibling imports a crate-visible variant",
            vec![
                ("shop/src/main.rs", sibling_main.as_str()),
                ("shop/src/stock.rs", crate_visible.as_str()),
                (
                    "shop/src/shelf.rs",
                    "use crate::stock::Kind::*;\n\npub fn level() -> usize {\n    crate::stock::rank(Small)\n}\n",
                ),
            ],
            vec![DETAIL_PATH],
            "shop/src/shelf.rs",
            vec!["Kind".to_owned()],
        ),
    ] {
        let repo = items_workspace(&files, &updated);
        for extra in STAGED {
            if !extra.is_empty() {
                repo.stage_all();
            }
            let (code, lines) = impact_with(&repo, extra);
            assert_eq!(code, 1, "{name} {extra:?}");
            assert!(
                names_in(&lines, broken).is_empty(),
                "{name} {extra:?}: {lines:?}"
            );
            let found = names_in(&lines, READER_PATH);
            assert!(
                kept.iter().all(|name| found.contains(name)),
                "{name} {extra:?}: {lines:?}"
            );
        }
    }
}

/// 配置や名前の行き先を決められない構成では、今までどおり残す: `tally` が変更元を読む、`shop` が `tally` の
/// ファイルを読む、中身の分からない `include!`、記号の名前で参照できる static、ライブラリの知らないマクロの引数。
#[test]
fn rust_private_items_keep_shared_or_unproven_references() {
    let mounted = "#[path = \"../../shop/src/stock.rs\"]\nmod stock;\n\nfn main() {\n    println!(\"{}\", stock::run());\n}\n";
    let part = "pub fn total() -> usize {\n    super::LIMIT\n}\n";
    let part_main = "mod part;\n\nconst LIMIT: usize = 4;\n\nfn main() {\n    println!(\"{} {}\", part::total(), LIMIT);\n}\n";
    let part_stock = STOCK_ITEMS
        .replace(
            "mod detail;\n",
            "mod detail;\n#[path = \"../../tally/src/part.rs\"]\nmod part;\n",
        )
        .replace("detail::size()", "detail::size() + part::total()");
    let generated = PRICES.replace(
        "include!(\"prices_table.rs\")",
        "include!(concat!(env!(\"OUT_DIR\"), \"/prices_table.rs\"))",
    );
    let linked_stock = STOCK_ITEMS.replace("static RATE", "#[unsafe(no_mangle)]\nstatic RATE");
    let linked = "unsafe extern \"C\" {\n    static RATE: usize;\n}\n\nfn main() {\n    println!(\"{}\", unsafe { RATE });\n}\n";
    let uses = format!("{SHOP}\n[dependencies]\ntally = {{ path = \"../tally\" }}\n");
    let helper = format!("{TALLY}\n[dependencies]\nhelper = \"1\"\n");
    let library = "use helper::*;\n\nconst LIMIT: usize = 3;\n\npub fn show() {\n    helper::info!(\"{}\", LIMIT);\n}\n";
    let detail = "tally/src/lib.rs";
    for (name, files, updated, (path, expected)) in [
        (
            "tally mounts the owner",
            vec![(READER_PATH, mounted), ("shop/src/detail.rs", DETAIL_ITEMS)],
            vec![DETAIL_PATH],
            ("shop/src/detail.rs", names_in_child()),
        ),
        (
            "the owner mounts a tally source",
            vec![
                ("shop/src/stock.rs", part_stock.as_str()),
                (READER_PATH, part_main),
                ("tally/src/part.rs", part),
            ],
            vec![DETAIL_PATH],
            ("tally/src/part.rs", vec!["LIMIT".to_owned()]),
        ),
        (
            "generated include",
            vec![("shop/src/prices.rs", generated.as_str())],
            vec![DETAIL_PATH],
            (READER_PATH, sorted_names()),
        ),
        (
            "linked static",
            vec![
                ("shop/src/stock.rs", linked_stock.as_str()),
                (READER_PATH, linked),
            ],
            vec![DETAIL_PATH],
            (READER_PATH, vec!["RATE".to_owned()]),
        ),
        (
            "unknown macro in a library",
            vec![
                ("shop/Cargo.toml", uses.as_str()),
                ("tally/Cargo.toml", helper.as_str()),
                (detail, library),
                (READER_PATH, "fn main() {}\n"),
            ],
            vec![DETAIL_PATH],
            (detail, vec!["LIMIT".to_owned()]),
        ),
    ] {
        let repo = items_workspace(&files, &updated);
        for extra in STAGED {
            if !extra.is_empty() {
                repo.stage_all();
            }
            let (code, lines) = impact_with(&repo, extra);
            assert_eq!(code, 1, "{name} {extra:?}: {lines:?}");
            assert_eq!(
                names_in(&lines, path),
                expected,
                "{name} {extra:?}: {lines:?}"
            );
        }
    }
}
