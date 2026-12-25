//! Rust と Zig の別名。別名と同じ綴りの名前を全部、別名の利用とみなす。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::{ControlFlow, Range};
use std::rc::Rc;

use tree_sitter::{Node, Point};

use super::{Alias, AliasedUse, Aliases, ApiClosureCaches, Importer, Reach};
use crate::commands::api_changes::ref_index::{
    ImportSite, bare_name, import_site_at, parsed_ref_file_shared, ref_name_node, rust_member_site,
};
use crate::commands::api_changes::rust_ref_sites::{MemberSite, clean_tree};
use crate::engine::impact::import_aliases::zig_imported_as;
use crate::engine::refs::find_references_in_tree;
use crate::engine::rust_scope::is_value_expression_macro;
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::language::{LangId, normalize_identifier};
use crate::models::reference::{RefKind, SymbolReference};

/// ファイルの中の別名。構文エラーがあれば空。
pub(super) type FileAliases = HashMap<String, Local>;

pub(super) struct Local {
    reach: Reach,
    /// 別名の利用。別名に、さらに別名を付けていれば `None`。
    uses: Option<Vec<AliasedUse>>,
}

pub(super) fn collect(
    importer: &Importer<'_>,
    caches: &mut ApiClosureCaches,
    found: &mut Aliases,
) -> Option<()> {
    let path = importer.path;
    let aliases = match caches.import_aliases.by_spelling.get(path) {
        Some(aliases) => Rc::clone(aliases),
        None => {
            let aliases = Rc::new(file_aliases(importer, caches));
            let cache = &mut caches.import_aliases.by_spelling;
            cache.insert(path.to_owned(), Rc::clone(&aliases));
            aliases
        }
    };
    let (lang, source) = (importer.file.lang_id, &importer.file.source);
    let bare = bare_name(importer.input.name);
    let mut locals = BTreeSet::new();
    for import in &importer.imports {
        let name = importer.name(import)?;
        let ImportSite::Aliased(alias) = import_site_at(name, source, bare) else {
            return None;
        };
        // 別の関数の別名と、`use crate::convert::other as conv;` の `convert` は、直していなくてよい。
        let is_changed = if lang == LangId::Zig {
            let is_changed = importer.uses_of(import, caches).is_some();
            if !is_changed && importer.may_follow_old_place(caches) {
                return None;
            }
            is_changed
        } else {
            is_last_segment(name, alias)
        };
        if is_changed {
            let local = normalize_identifier(lang, alias.utf8_text(source).ok()?);
            locals.insert(local.into_owned());
        }
    }
    for local in locals {
        let alias = aliases.get(&local)?;
        found.uses.extend(alias.uses.as_ref()?.iter().cloned());
        found.names.push(Alias {
            path: path.to_owned(),
            local,
            reach: alias.reach,
        });
    }
    Some(())
}

/// ファイルの別名を全部探し、1 回の走査で利用を集める。
fn file_aliases(importer: &Importer<'_>, caches: &mut ApiClosureCaches) -> FileAliases {
    let (dir, path) = (importer.input.dir, importer.path);
    let (root, source, lang) = (
        importer.root(),
        &importer.file.source,
        importer.file.lang_id,
    );
    let mut locals: BTreeMap<String, Reach> = BTreeMap::new();
    let mut rust_imports = Vec::new();
    let outside_modules = if lang == LangId::Rust {
        modules_outside(root)
    } else {
        Vec::new()
    };
    if clean_tree(root) {
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
            let alias = match node.kind() {
                "use_declaration" => {
                    rust_imports.push(node.start_position()..node.end_position());
                    None
                }
                "use_as_clause" => node
                    .child_by_field_name("alias")
                    .map(|alias| (alias, rust_reach(alias, &outside_modules))),
                "field_expression" if lang == LangId::Zig => node
                    .child_by_field_name("member")
                    .and_then(|name| zig_imported_as(name, source))
                    .map(|alias| (alias, zig_reach(alias))),
                _ => None,
            };
            if let Some((alias, found)) = alias
                && let Ok(text) = alias.utf8_text(source)
            {
                let local = normalize_identifier(lang, text).into_owned();
                let reach = locals.entry(local).or_default();
                *reach = found.max(*reach);
            }
            ControlFlow::Continue(Walk::Descend)
        });
    }
    // `include!` で取り込むソースは、どの別名も使える。
    if lang == LangId::Rust && memchr::memmem::find(source, b"include!").is_some() {
        locals
            .values_mut()
            .for_each(|reach| *reach = Reach::Anywhere);
    }
    let names: Vec<_> = locals.keys().cloned().collect();
    let references =
        find_references_in_tree(&names, root, source, lang, camino::Utf8Path::new(path));
    let mut collected = HashMap::new();
    for ((local, reach), references) in locals.into_iter().zip(references) {
        let mut uses = Some(Vec::new());
        for reference in references {
            if reference.kind == Some(RefKind::Definition)
                || is_rust_method_call(dir, &reference, &local, caches)
            {
                continue;
            }
            match occurrence_site(importer, &reference, &local, &rust_imports) {
                ImportSite::Aliased(_) => uses = None,
                ImportSite::Plain => {}
                ImportSite::Outside => {
                    if let Some(uses) = &mut uses {
                        uses.push(AliasedUse {
                            local_name: local.clone(),
                            reference,
                        });
                    }
                }
            }
        }
        collected.insert(local, Local { reach, uses });
    }
    collected
}

/// `local` の出現の、import の中の位置。`rust_imports` は `use` 文の範囲で、出現ごとに祖先を根までたどらないために使う。
fn occurrence_site<'a>(
    importer: &'a Importer<'_>,
    reference: &SymbolReference,
    local: &str,
    rust_imports: &[Range<Point>],
) -> ImportSite<'a> {
    let point = Point::new(reference.line, reference.column);
    let source = &importer.file.source;
    let next = rust_imports.partition_point(|import| import.end <= point);
    let is_in_use = rust_imports
        .get(next)
        .is_some_and(|import| import.contains(&point));
    match ref_name_node(&importer.file, local, point.row, point.column) {
        Some(name) if is_in_use || zig_imported_as(name, source).is_some() => {
            import_site_at(name, source, local)
        }
        _ => ImportSite::Outside,
    }
}

/// 別のファイルの `reference` が、別名 `local` を使うかもしれないか。`importers` は、その別名を付けたファイル。
pub(super) fn may_use(
    dir: &str,
    local: &str,
    reach: Reach,
    importers: &[&str],
    reference: &SymbolReference,
    caches: &mut ApiClosureCaches,
) -> bool {
    !is_rust_method_call(dir, reference, local, caches)
        && (reach == Reach::Anywhere
            || may_expand_elsewhere(dir, reference, local, caches)
            || importers
                .iter()
                .any(|importer| may_be_included(dir, importer, caches)))
}

/// マクロに書いた名前で、別のファイルに展開されうるか。
fn may_expand_elsewhere(
    dir: &str,
    reference: &SymbolReference,
    local: &str,
    caches: &mut ApiClosureCaches,
) -> bool {
    let Some(file) = parsed_ref_file_shared(dir, &reference.path, caches) else {
        return true;
    };
    let Some(name) = ref_name_node(&file, local, reference.line, reference.column) else {
        return true;
    };
    let mut owners = std::iter::successors(name.parent(), Node::parent);
    let Some(owner) = owners.find(|node| !node.kind().starts_with("token_")) else {
        return true;
    };
    // `println!` などの引数は、書いた所で展開する。
    let is_expanded_here = owner
        .child_by_field_name("macro")
        .and_then(|name| name.utf8_text(&file.source).ok())
        .is_some_and(is_value_expression_macro);
    Some(owner) != name.parent() && !is_expanded_here
}

/// Rust のファイル `path` を、`include!` で別のファイルに取り込みうるか。
fn may_be_included(dir: &str, path: &str, caches: &mut ApiClosureCaches) -> bool {
    let included = match &caches.import_aliases.rust_includes {
        Some(included) => included.clone(),
        None => {
            let included = rust_includes(dir, caches).map(Rc::new);
            caches.import_aliases.rust_includes = Some(included.clone());
            included
        }
    };
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    included.is_none_or(|included| included.iter().any(|arguments| arguments.contains(&name)))
}

/// Rust のファイルにある `include!` の引数。経路を文字列で書かないものか、読めないファイルがあれば `None`。
fn rust_includes(dir: &str, caches: &mut ApiClosureCaches) -> Option<Vec<String>> {
    const NAME: &str = "include";
    let mut found = Vec::new();
    let service = crate::service::AppService::new();
    let results = service.find_symbol_references_batch(&[NAME.to_owned()], dir, Some("**/*.rs"));
    for result in results.ok()? {
        if result.failed_files > 0 {
            return None;
        }
        for reference in &result.references {
            let file = parsed_ref_file_shared(dir, &reference.path, caches)?;
            let name = ref_name_node(&file, NAME, reference.line, reference.column)?;
            // `std::include!("daily.rs")`。
            let name = name
                .parent()
                .filter(|path| path.kind() == "scoped_identifier")
                .unwrap_or(name);
            // `use std::include as load;`
            if name.parent()?.kind().starts_with("use_") {
                return None;
            }
            let mark = name.next_sibling().filter(|mark| mark.kind() == "!");
            if let Some(arguments) = mark.and_then(|mark| mark.next_sibling()) {
                let arguments = arguments.utf8_text(&file.source).ok()?;
                if !arguments.contains('"') {
                    return None;
                }
                found.push(arguments.to_lowercase());
            }
        }
    }
    Some(found)
}

/// 自由関数の別名では書けない、Rust のメソッド呼び出し (`price.conv(1)`) か。
fn is_rust_method_call(
    dir: &str,
    reference: &SymbolReference,
    local: &str,
    caches: &mut ApiClosureCaches,
) -> bool {
    rust_member_site(dir, reference, local, caches) == Some(MemberSite::DirectMethodCall)
}

/// `use crate::rates::convert as conv;` で、`name` が経路の最後の名前か。
fn is_last_segment(name: Node<'_>, alias: Node<'_>) -> bool {
    let path = alias
        .parent()
        .and_then(|clause| clause.child_by_field_name("path"));
    path.is_some_and(|path| path == name || path.child_by_field_name("name") == Some(name))
}

/// Rust の `use` の別名を使える所。`pub` を付けない別名は子のモジュールから、関数の中の別名はその中からだけ見える。
/// `outside_modules` は、そのファイルの [`modules_outside`]。
fn rust_reach(alias: Node<'_>, outside_modules: &[usize]) -> Reach {
    let mut ancestors = std::iter::successors(Some(alias), Node::parent);
    let statement = ancestors.find(|node| node.kind() == "use_declaration");
    let (Some(statement), Some(scope)) = (statement, ancestors.next()) else {
        return Reach::Anywhere;
    };
    let has_module_outside = || {
        let first = outside_modules.partition_point(|start| *start < scope.start_byte());
        outside_modules
            .get(first)
            .is_some_and(|start| *start < scope.end_byte())
    };
    let is_shared = scope.kind() != "block"
        && (has_child(statement, "visibility_modifier") || has_module_outside());
    if is_shared {
        Reach::Anywhere
    } else {
        Reach::Expansion
    }
}

fn zig_reach(alias: Node<'_>) -> Reach {
    if alias
        .parent()
        .is_none_or(|declaration| has_child(declaration, "pub"))
    {
        Reach::Anywhere
    } else {
        Reach::Nowhere
    }
}

/// 別のファイルに書いたモジュールの宣言と、それに展開されうるマクロの呼び出しの位置を、昇順に集める。関数の中の
/// マクロは、`println!` のように式を書くものがほとんどなので数えない。
fn modules_outside(root: Node<'_>) -> Vec<usize> {
    let mut starts = Vec::new();
    // 深さごとの、項目を並べるノードか。
    let mut holds_items: Vec<bool> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        holds_items.truncate(depth);
        let is_item = holds_items.last().copied().unwrap_or(true);
        match node.kind() {
            "mod_item" if node.child_by_field_name("body").is_none() => {
                starts.push(node.start_byte());
            }
            "macro_invocation" if is_item => starts.push(node.start_byte()),
            _ => {}
        }
        holds_items.push(
            is_item
                && matches!(
                    node.kind(),
                    "source_file" | "mod_item" | "declaration_list" | "expression_statement"
                ),
        );
        ControlFlow::Continue(Walk::Descend)
    });
    starts
}

fn has_child(node: Node<'_>, kind: &str) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|child| child.kind() == kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;

    fn reach(source: &str) -> Reach {
        let tree = parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
        assert!(!tree.root_node().has_error(), "{source}");
        let start = source.find("convert").unwrap();
        let name = tree
            .root_node()
            .descendant_for_byte_range(start, start + "convert".len())
            .unwrap();
        let ImportSite::Aliased(alias) = import_site_at(name, source.as_bytes(), "convert") else {
            panic!("no alias: {source}");
        };
        assert!(is_last_segment(name, alias), "{source}");
        rust_reach(alias, &modules_outside(tree.root_node()))
    }

    #[test]
    fn rust_aliases_reach_other_files_through_visibility_and_child_modules() {
        use Reach::{Anywhere, Expansion};
        for (rest, expected) in [
            ("pub fn show() { println!(\"{}\", conv(1)); }", Expansion),
            // 子のモジュールは、親の別名を `super::conv` で使える。
            ("mod daily;", Anywhere),
            ("mod week { mod daily; }", Anywhere),
            ("mod week { pub fn show() {} }", Expansion),
            ("cfg_if! { mod daily; }", Anywhere),
            // 関数の中に書いたモジュールの親も、このモジュールになる。
            ("fn run() { #[path = \"daily.rs\"] mod daily; }", Anywhere),
            ("impl Rate { cfg_if! { fn run() {} } }", Expansion),
        ] {
            let source = |visibility: &str| {
                format!("{visibility}use crate::rates::{{convert as conv}};\n{rest}\n")
            };
            assert_eq!(reach(&source("")), expected, "{rest}");
            assert_eq!(reach(&source("pub ")), Anywhere, "{rest}");
            assert_eq!(reach(&source("pub(crate) ")), Anywhere, "{rest}");
        }
        // 関数の中の別名は、`pub` を付けたモジュールからも、子のモジュールからも見えない。
        let source = "mod daily;\npub fn show() {\n    use crate::rates::convert as conv;\n}\n";
        assert_eq!(reach(source), Expansion);
    }

    #[test]
    fn rust_alias_node_kinds_exist_in_the_grammar() {
        let language = LangId::Rust.ts_language();
        for kind in [
            "block",
            "declaration_list",
            "expression_statement",
            "macro_invocation",
            "mod_item",
            "source_file",
            "use_as_clause",
            "use_declaration",
            "visibility_modifier",
        ] {
            assert_ne!(language.id_for_node_kind(kind, true), 0, "{kind}");
        }
        for field in ["alias", "body", "name", "path"] {
            assert!(language.field_id_for_name(field).is_some(), "{field}");
        }
    }
}
