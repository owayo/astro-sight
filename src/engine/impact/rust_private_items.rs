//! クレートの外から名指せない、ファイル直下の定数・static・型・trait (Issue #845)。
//!
//! 依存でつながらない別の package の同名の参照を除く証明 ([`super::rust_path_owner`] の
//! `separate_packages`) の対象を、変更元のファイルの旧新から選ぶ。

use std::collections::{HashMap, HashSet};

use tree_sitter::Node;

use super::rust_std_origin::safe_attribute;
use super::{ci_key, rust_impl_owner};
use crate::engine::parser;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::LangId;
use crate::models::impact::AffectedSymbol;
use crate::models::symbol::Symbol;

/// 同じ名前のファイル直下の項目 (`cfg` で出し分けるものは 1 つにまとめる)。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct PrivateItem {
    /// 属性のない非公開の型別名が一つだけで、同名の trait にはなり得ない。
    pub(super) plain_type_alias: bool,
    /// `pub(crate)` のように、変更元のモジュールの外からも名指せるか。
    pub(super) restricted: bool,
    /// 項目の名前を書かずに使える、列挙子と trait の項目の名前。
    pub(super) members: HashSet<String>,
    declarations: usize,
}

/// ファイル `root` の直下の、`pub` でない項目を名前 (`ci_key` 正規化済み) ごとに集める。同じ名前の
/// ほかの宣言 (`pub` の項目・関数・関連定数・内側の `mod` の型など) が `symbols` にあれば、変えた宣言と
/// 参照の対応が名前だけでは決まらないので入れない。
pub(super) fn collect(
    root: Node<'_>,
    source: &[u8],
    symbols: &[Symbol],
) -> HashMap<String, PrivateItem> {
    let mut items: HashMap<String, PrivateItem> = HashMap::new();
    let mut attributes = Vec::new();
    let mut cursor = root.walk();
    for node in root.named_children(&mut cursor) {
        match node.kind() {
            "attribute_item" => {
                attributes.push(node);
                continue;
            }
            "line_comment" | "block_comment" => continue,
            _ => {}
        }
        let attributes = std::mem::take(&mut attributes);
        if let Some((name, item)) = private_item(node, &attributes, source) {
            let merged = items.entry(name).or_default();
            merged.plain_type_alias = merged.declarations == 0 && item.plain_type_alias;
            merged.restricted |= item.restricted;
            merged.members.extend(item.members);
            merged.declarations += 1;
        }
    }
    let mut declared: HashMap<String, usize> = HashMap::new();
    for symbol in symbols {
        let key = ci_key(LangId::Rust, &symbol.name);
        if items.contains_key(&key) && !rust_impl_owner::is_impl_owner(root, symbol) {
            *declared.entry(key).or_default() += 1;
        }
    }
    items.retain(|name, item| declared.get(name) == Some(&item.declarations));
    items
}

/// 変更したシンボルのうち、旧新とも [`collect`] に入る項目。
pub(super) fn changed(
    old: &HashMap<String, PrivateItem>,
    new: &HashMap<String, PrivateItem>,
    affected: &[AffectedSymbol],
) -> HashMap<String, PrivateItem> {
    let mut found = HashMap::new();
    for symbol in affected {
        let key = ci_key(LangId::Rust, &symbol.name);
        if let (Some(before), Some(after)) = (old.get(&key), new.get(&key)) {
            let mut item = before.clone();
            item.plain_type_alias &= after.plain_type_alias;
            item.restricted |= after.restricted;
            item.members.extend(after.members.iter().cloned());
            found.insert(key, item);
        }
    }
    found
}

fn private_item(
    node: Node<'_>,
    attributes: &[Node<'_>],
    source: &[u8],
) -> Option<(String, PrivateItem)> {
    let members = match node.kind() {
        // `no_mangle`・`export_name` の static は、依存の無いクレートからも記号の名前で参照できる。
        // 属性マクロもそれらを付け得るので、組み込みの属性だけを許す。
        "const_item" | "static_item" => attributes
            .iter()
            .all(|attribute| {
                safe_attribute(*attribute, source).is_some_and(|names| names.is_empty())
            })
            .then(HashSet::new)?,
        "struct_item" | "union_item" | "type_item" => HashSet::new(),
        "enum_item" | "trait_item" => member_names(node, source)?,
        _ => return None,
    };
    let visibility = node
        .named_child(0)
        .filter(|child| child.kind() == "visibility_modifier");
    // 無修飾の pub だけがクレート外から名指せる。
    if visibility.is_some_and(|modifier| !modifier.child(1).is_some_and(|part| part.kind() == "("))
    {
        return None;
    }
    let name = node
        .child_by_field_name("name")?
        .utf8_text(source)
        .ok()
        .filter(|name| *name != "_")?;
    Some((
        ci_key(LangId::Rust, name),
        PrivateItem {
            plain_type_alias: node.kind() == "type_item"
                && visibility.is_none()
                && attributes.is_empty(),
            restricted: visibility.is_some(),
            members,
            declarations: 1,
        },
    ))
}

/// impl の trait 名だけを認める。型引数・修飾子・実装対象の型には別名を使える。
pub(super) fn is_impl_trait_name(mut node: Node<'_>) -> bool {
    if node.kind() != "type_identifier" {
        return false;
    }
    for (kind, field) in [("scoped_type_identifier", "name"), ("generic_type", "type")] {
        if let Some(parent) = node.parent()
            && parent.kind() == kind
            && parent.child_by_field_name(field) == Some(node)
        {
            node = parent;
        }
    }
    node.parent().is_some_and(|item| {
        item.kind() == "impl_item" && item.child_by_field_name("trait") == Some(node)
    })
}

/// 列挙子か trait の項目の名前。trait の中のマクロの呼び出しが作る項目は分からないので `None`。
fn member_names(node: Node<'_>, source: &[u8]) -> Option<HashSet<String>> {
    let body = node.child_by_field_name("body")?;
    let mut names = HashSet::new();
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        match member.kind() {
            "enum_variant"
            | "function_signature_item"
            | "function_item"
            | "const_item"
            | "associated_type" => {
                let name = member.child_by_field_name("name")?.utf8_text(source).ok()?;
                names.insert(ci_key(LangId::Rust, name));
            }
            "macro_invocation" | "expression_statement" => return None,
            _ => {}
        }
    }
    Some(names)
}

/// `node` が名前 (型・値・フィールド・メソッド) の葉か。
pub(super) fn is_name(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "identifier" | "type_identifier" | "field_identifier" | "shorthand_field_identifier"
    )
}

/// `source` が、型か trait の名前 `name` を `use` の外に書かず、その項目 (列挙子・trait のメソッドなど) だけを
/// 使うか。項目の名前は `name` の参照検索に載らず、`use` は情報扱いなので、直し忘れても未解決に出ない。
pub(super) fn uses_only_members(source: &[u8], name: &str, item: &PrivateItem) -> bool {
    if !item
        .members
        .iter()
        .any(|member| memchr::memmem::find(source, member.as_bytes()).is_some())
    {
        return false;
    }
    let Ok(tree) = parser::parse_source(source, LangId::Rust) else {
        return true;
    };
    // `name` を書いた所 (`use` の外・`use` の中) と、項目の名前を書いた所。
    let (mut named, mut imported) = (false, false);
    let (mut member_used, mut member_imported) = (false, false);
    let mut glob = false;
    // `use` の宣言の深さ (前順で抜けたら戻す)。
    let mut declaration: Option<usize> = None;
    let _: std::ops::ControlFlow<()> =
        walk_preorder(tree.root_node(), Children::All, |node, depth| {
            if declaration.is_some_and(|open| depth <= open) {
                declaration = None;
            }
            match node.kind() {
                "use_declaration" => declaration = declaration.or(Some(depth)),
                "use_wildcard" => glob = true,
                // マクロの引数の中の `use` は、何を持ち込むか分からない。
                "use" if declaration.is_none() => glob = true,
                _ if is_name(node) => {
                    if let Ok(text) = node.utf8_text(source) {
                        let text = ci_key(LangId::Rust, text);
                        let member = item.members.contains(&text);
                        if declaration.is_some() {
                            imported |= text == name;
                            member_imported |= member;
                        } else {
                            named |= text == name;
                            member_used |= member;
                        }
                    }
                }
                _ => {}
            }
            std::ops::ControlFlow::Continue(Walk::Descend)
        });
    !named && (member_imported || (glob || imported) && member_used)
}

/// ソースから [`collect`] する (ほかのモジュールの単体テストも使う)。
#[cfg(test)]
pub(super) fn items(source: &str) -> HashMap<String, PrivateItem> {
    let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
    let root = tree.root_node();
    assert!(!root.has_error(), "{source}");
    let symbols =
        crate::engine::symbols::extract_symbols(root, source.as_bytes(), LangId::Rust).unwrap();
    collect(root, source.as_bytes(), &symbols)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names<const N: usize>(names: [&str; N]) -> HashSet<String> {
        names.map(str::to_owned).into()
    }

    /// 旧新の比べる側に入るのは、`pub` でないファイル直下の宣言だけ。列挙子と trait の項目の名前も覚える。
    #[test]
    fn crate_limited_items_are_collected_with_their_members() {
        let found = items(
            "const LIMIT: u8 = 1;\npub(crate) static NAMES: [u8; 1] = [1];\nstruct Item(u8);\npub(super) union Raw { whole: u32 }\ntype Total = u8;\nenum Kind { Small, Large(u8), Named { size: u8 } }\n#[derive(Debug)]\n#[helper(size)]\npub(in crate) enum Tagged { One }\ntrait Shape {\n    const SIDES: u8;\n    type Unit;\n    fn area(&self) -> u8;\n    fn twice(&self) -> u8 { 2 }\n}\nconst _: () = ();\nimpl Item { fn grow(&self) {} }\n",
        );
        let mut described: Vec<_> = found
            .iter()
            .map(|(name, item)| (name.as_str(), item.restricted, item.members.clone()))
            .collect();
        described.sort_by_key(|(name, ..)| *name);
        assert_eq!(
            described,
            [
                ("Item", false, names([])),
                ("Kind", false, names(["Small", "Large", "Named"])),
                ("LIMIT", false, names([])),
                ("NAMES", true, names([])),
                ("Raw", true, names([])),
                ("Shape", false, names(["SIDES", "Unit", "area", "twice"])),
                ("Tagged", true, names(["One"])),
                ("Total", false, names([])),
            ]
        );
    }

    /// 参照が別の宣言を指し得る名前と、記号の名前で外へ出る static は対象にしない。`cfg` で出し分ける
    /// 同じ名前の項目は、どれも `pub` でなければ 1 つにまとめる。
    #[test]
    fn ambiguous_or_linked_items_are_not_collected() {
        for source in [
            "pub const LIMIT: u8 = 1;\n",
            "const LIMIT: u8 = 1;\npub mod api { pub const LIMIT: u8 = 2; }\n",
            "const LIMIT: u8 = 1;\npub struct Page;\nimpl Page { pub const LIMIT: u8 = 2; }\n",
            "#[cfg(unix)]\nconst LIMIT: u8 = 1;\n#[cfg(not(unix))]\npub const LIMIT: u8 = 2;\n",
            "#[unsafe(no_mangle)]\nstatic LIMIT: u8 = 1;\n",
            "#[unsafe(export_name = \"limit\")]\nstatic LIMIT: u8 = 1;\n",
            "#[cfg_attr(unix, unsafe(no_mangle))]\nstatic LIMIT: u8 = 1;\n",
            "#[helper::shared]\nconst LIMIT: u8 = 1;\n",
            "mod inner { const LIMIT: u8 = 1; }\n",
            "trait LIMIT { helper::methods!(); }\n",
        ] {
            assert_eq!(items(source).get("LIMIT"), None, "{source}");
        }
        let selected = items(
            "#[cfg(unix)]\nconst LIMIT: u8 = 1;\n#[cfg(not(unix))]\npub(crate) const LIMIT: u8 = 2;\n",
        );
        assert!(selected["LIMIT"].restricted);
    }

    /// 型の名前を書いた行があれば、直し忘れはその行に出る。`use` と項目の名前しか無いファイルは出ない。
    #[test]
    fn member_only_uses_are_those_without_the_item_name() {
        let changed = items("enum Kind { Small, Large }\ntrait Shape { fn area(&self) -> u8; }\n");
        for (source, expected) in [
            ("use super::Kind::*;\nfn f() { rank(Small) }\n", true),
            ("use super::Kind::Small;\nfn f() { rank(Small) }\n", true),
            (
                "use super::Kind::Small as Tiny;\nfn f() { rank(Tiny) }\n",
                true,
            ),
            ("use super::*;\nfn f() { rank(Small) }\n", true),
            ("use super::Small;\nfn f() { rank(Small) }\n", true),
            (
                "use super::Shape as _;\nfn f(x: Line) { x.area(); }\n",
                true,
            ),
            (
                "use super::{Line, Shape};\nfn f(x: Line) { x.area(); }\n",
                true,
            ),
            ("fn f() { helper::with!(use super::*; Small); }\n", true),
            ("use super::Kind;\nfn f() { rank(Kind::Small) }\n", false),
            (
                "use super::Kind::*;\nfn f(kind: super::Kind) { rank(Small) }\n",
                false,
            ),
            (
                "impl super::Shape for Line { fn area(&self) -> u8 { 1 } }\n",
                false,
            ),
            ("use super::Kind;\n", false),
            ("enum Size { Small }\nfn f() { Size::Small; }\n", false),
            ("fn f(x: Line) { x.area(); }\n", false),
        ] {
            let found = changed
                .iter()
                .any(|(name, item)| uses_only_members(source.as_bytes(), name, item));
            assert_eq!(found, expected, "{source}");
        }
    }

    /// 旧新のどちらかで対象にならない名前は、変えた項目に数えない。
    #[test]
    fn changed_items_need_both_sides() {
        let affected = |name: &str| AffectedSymbol {
            qualified_name: None,
            change_evidence: None,
            name: name.to_owned(),
            kind: "constant".to_owned(),
            change_type: "modified".to_owned(),
        };
        let old = items("const LIMIT: u8 = 1;\npub const SHARED: u8 = 1;\nenum Kind { Old }\n");
        let new = items(
            "pub(crate) const LIMIT: u16 = 1;\nconst SHARED: u8 = 1;\nenum Kind { New }\nconst ADDED: u8 = 1;\n",
        );
        let found = changed(
            &old,
            &new,
            &[
                affected("LIMIT"),
                affected("SHARED"),
                affected("Kind"),
                affected("ADDED"),
            ],
        );
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found["LIMIT"].restricted);
        assert_eq!(found["Kind"].members, names(["Old", "New"]));
        assert!(changed(&old, &new, &[]).is_empty());
    }
}
