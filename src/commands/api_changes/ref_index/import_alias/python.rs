//! Python の `from rates import convert as conv`。
//!
//! モジュールの直下で付けた別名は、`from report import conv` や `report.conv` で、ほかのファイルからも使える。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use tree_sitter::Node;
use unicode_normalization::is_nfkc;

use super::{Alias, AliasedUse, Aliases, ApiClosureCaches, Importer, Reach};
use crate::commands::api_changes::python_function_owner::{ChangedFunction, names_are_written};
use crate::commands::api_changes::ref_index::{
    ReferenceOwner, bare_name, parsed_ref_file_shared, ref_name_node,
};
use crate::engine::impact::{PythonImportIndex, visit_python_alias_reads};
use crate::models::reference::SymbolReference;

/// (モジュール, 元の名前) → 別名を付けた import。
pub(super) type FileAliases = HashMap<(String, String), Import>;

pub(super) struct Import {
    /// 取り込む関数の定義元のファイル ([`PythonImportIndex::imported_owners`])。
    owner: Option<Arc<Path>>,
    /// 別名を読む位置。
    uses: Vec<AliasedUse>,
}

/// `importer` の別名の利用を `found` に加える。`function` は、変えたのがモジュール直下の関数のとき。
pub(super) fn collect(
    importer: &Importer<'_>,
    function: Option<&ChangedFunction>,
    caches: &mut ApiClosureCaches,
    found: &mut Aliases,
) -> Option<()> {
    let (path, source) = (importer.path, &importer.file.source);
    let bare = bare_name(importer.input.name);
    if importer.root().has_error() || !is_nfkc(bare) {
        return None;
    }
    let aliases = match caches.import_aliases.python.get(path) {
        Some(aliases) => Rc::clone(aliases),
        None => {
            let aliases = Rc::new(file_aliases(importer, caches));
            let cache = &mut caches.import_aliases.python;
            cache.insert(path.to_owned(), Rc::clone(&aliases));
            aliases
        }
    };
    // 変えた関数を取り込みうるモジュール。
    let mut modules = BTreeSet::new();
    let mut locals = BTreeMap::new();
    for import in &importer.imports {
        let item = importer.name(import)?.parent()?.parent()?;
        let statement = item.parent()?;
        // `import rates.convert as c` が取り込むのは、モジュール。
        if statement.kind() == "import_statement" {
            continue;
        }
        let module = module_name(statement, source)?;
        let owner = &aliases.get(&(module.to_owned(), bare.to_owned()))?.owner;
        let is_changed = match (function, owner) {
            (Some(function), owner) => match function.classify_import(owner.as_deref()) {
                ReferenceOwner::Target => true,
                ReferenceOwner::Other => false,
                ReferenceOwner::Candidate | ReferenceOwner::Unknown => return None,
            },
            // メソッドは import できないので、定義元の分かる関数なら別のもの。
            (None, Some(_)) => false,
            (None, None) => return None,
        };
        if is_changed {
            let local = item.child_by_field_name("alias")?.utf8_text(source).ok()?;
            let reach = locals.entry(local).or_insert(Reach::Nowhere);
            *reach = reach_of(statement, source).max(*reach);
            modules.insert(module);
        }
    }
    if locals.is_empty() {
        return Some(());
    }
    if !names_are_written(importer.input.dir, path, caches)
        || !locals.keys().all(|local| is_nfkc(local))
    {
        return None;
    }
    for module in modules {
        let import = aliases.get(&(module.to_owned(), bare.to_owned()))?;
        found.uses.extend(import.uses.iter().cloned());
    }
    let names = locals.into_iter().map(|(local, reach)| Alias {
        path: path.to_owned(),
        local: local.to_owned(),
        reach,
    });
    found.names.extend(names);
    Some(())
}

/// ファイルの別名の import と、それを読む位置を、1 回の走査で全部集める。
fn file_aliases(importer: &Importer<'_>, caches: &ApiClosureCaches) -> FileAliases {
    let (root, source) = (importer.root(), &importer.file.source);
    let (dir, path) = (importer.input.dir, importer.path);
    let mut numbers = HashMap::new();
    let mut uses: HashMap<u32, Vec<AliasedUse>> = HashMap::new();
    visit_python_alias_reads(
        root,
        source,
        |module, name| {
            let next = numbers.len() as u32;
            let import = (module.to_owned(), name.to_owned());
            vec![(0, *numbers.entry(import).or_insert(next))]
        },
        |node, _, number| {
            let uses = uses.entry(number).or_default();
            uses.push(AliasedUse::new(path, node, source));
        },
    );
    // 差分に関わらない名前の import の先は、解決しない。
    let index = importer.input.index;
    numbers.retain(|(_, name), _| index.refs_for(name).is_some());
    let numbers: Vec<_> = numbers.into_iter().collect();
    let imports: Vec<_> = numbers
        .iter()
        .map(|((module, name), _)| (module.as_str(), name.as_str()))
        .collect();
    let resolver = &caches.python_imports;
    let owners = PythonImportIndex::imported_owners(root, source, dir, path, &imports, resolver);
    let imports = numbers.into_iter().zip(owners);
    imports
        .map(|((import, number), owner)| {
            let uses = uses.remove(&number).unwrap_or_default();
            (import, Import { owner, uses })
        })
        .collect()
}

/// `statement` の import の別名は、関数の変数でなければ、モジュールかクラスの属性としても使える。
fn reach_of(statement: Node<'_>, source: &[u8]) -> Reach {
    let scope = std::iter::successors(statement.parent(), Node::parent)
        .find(|scope| matches!(scope.kind(), "function_definition" | "class_definition"));
    let is_variable = scope.is_some_and(|scope| scope.kind() == "function_definition")
        && memchr::memmem::find(source, b"global").is_none();
    if is_variable {
        Reach::Nowhere
    } else {
        Reach::Anywhere
    }
}

/// `reference` が、別名 `local` を、[`collect`] で集めた利用のほかで使うかもしれないか。`is_importer` は、その別名を付けた
/// ファイルの参照か。
pub(super) fn may_use(
    dir: &str,
    local: &str,
    is_importer: bool,
    reference: &SymbolReference,
    caches: &mut ApiClosureCaches,
) -> bool {
    let Some(file) = parsed_ref_file_shared(dir, &reference.path, caches)
        .filter(|file| !file.tree.root_node().has_error())
    else {
        return true;
    };
    let Some(name) = ref_name_node(&file, local, reference.line, reference.column) else {
        return true;
    };
    let may_be_alias = match Role::of(name) {
        Role::Label => false,
        Role::Imported(statement) => {
            let Some(module) = module_name(statement, &file.source) else {
                return true;
            };
            let owners = PythonImportIndex::imported_owners(
                file.tree.root_node(),
                &file.source,
                dir,
                &reference.path,
                &[(module, local)],
                &caches.python_imports,
            );
            return owners[0].is_none();
        }
        Role::Attribute => true,
        // 別名を import しないファイルの変数は、`import *` などが無ければ、別名を持ちえない。
        Role::Variable => !is_importer && !names_are_written(dir, &reference.path, caches),
    };
    may_be_alias && !ChangedFunction::is_unrelated_to_alias(dir, local, reference, caches)
}

/// 別名と同じ綴りの名前の役割。
enum Role<'tree> {
    /// `from report import conv` の、取り込む名前。
    Imported(Node<'tree>),
    /// `report.conv` の、属性の名前。
    Attribute,
    /// モジュールの名前、import で付けた別名、引数の名前。
    Label,
    Variable,
}

impl<'tree> Role<'tree> {
    fn of(name: Node<'tree>) -> Self {
        let Some(parent) = name.parent() else {
            return Self::Variable;
        };
        let is = |field: &str| parent.child_by_field_name(field) == Some(name);
        match parent.kind() {
            "attribute" if is("attribute") => Self::Attribute,
            "keyword_argument" if is("name") => Self::Label,
            "aliased_import" => Self::Label,
            "dotted_name" => Self::of_dotted(name, parent),
            _ => Self::Variable,
        }
    }

    fn of_dotted(name: Node<'tree>, dotted: Node<'tree>) -> Self {
        let mut item = dotted;
        while let Some(parent) = item.parent() {
            match parent.kind() {
                "aliased_import" => item = parent,
                "import_from_statement"
                    if parent.child_by_field_name("module_name") != Some(item) =>
                {
                    return Self::Imported(parent);
                }
                "import_from_statement"
                | "import_statement"
                | "relative_import"
                | "future_import_statement" => return Self::Label,
                _ => break,
            }
        }
        // `case report.conv:` の `conv`。
        if dotted.named_child(0) == Some(name) {
            Self::Variable
        } else {
            Self::Attribute
        }
    }
}

fn module_name<'a>(statement: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    let module = statement.child_by_field_name("module_name")?;
    module.utf8_text(source).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::parser;
    use crate::language::LangId;

    /// `conv` の出現の役割を、書いた順に並べる。
    fn roles(source: &str) -> Vec<&'static str> {
        let tree = parser::parse_source(source.as_bytes(), LangId::Python).unwrap();
        assert!(!tree.root_node().has_error(), "{source}");
        source
            .match_indices("conv")
            .map(|(start, name)| {
                let node = tree
                    .root_node()
                    .descendant_for_byte_range(start, start + name.len())
                    .unwrap();
                match Role::of(node) {
                    Role::Imported(_) => "imported",
                    Role::Attribute => "attribute",
                    Role::Label => "label",
                    Role::Variable => "variable",
                }
            })
            .collect()
    }

    #[test]
    fn python_alias_names_have_a_role_in_every_syntax() {
        for (source, expected) in [
            ("from report import conv\n", &["imported"][..]),
            ("from .report import conv as due, other\n", &["imported"]),
            ("from rates import total as conv\n", &["label"]),
            (
                "import conv, shop.conv, shop.rates as conv\n",
                &["label"; 3],
            ),
            (
                "from conv import total\nfrom .conv import total\n",
                &["label"; 2],
            ),
            ("report.conv(1)\nreport.conv.cache = 1\n", &["attribute"; 2]),
            (
                "conv.cache(conv, apply(conv=1))\n",
                &["variable", "variable", "label"],
            ),
            (
                "match rate:\n    case report.conv: pass\n    case conv: pass\n",
                &["attribute", "variable"],
            ),
            ("def show(conv): return conv\n", &["variable"; 2]),
        ] {
            assert_eq!(roles(source), expected, "{source}");
        }
    }
}
