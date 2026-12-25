//! 変更した Python のモジュール直下の関数と、同じ名前の別の定義・参照を見分ける。
//!
//! 追随の対象から外すのは、別の定義を指すと証明できた参照だけにする。証明は `impact` と同じ import と
//! スコープの判定 ([`PythonImportIndex`]・[`PythonScopeIndex`]) で行い、決められない参照は変更した関数の
//! 参照かもしれないものとして残す。

use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use tree_sitter::{Node, Point};

use super::ref_index::{
    ApiClosureCaches, ApiRefIndex, ParsedRefFile, ReferenceOwner, parsed_ref_file_shared,
    ref_name_node,
};
use crate::engine::impact::{PythonImportIndex, python_names_are_written};
use crate::engine::lexical_binding::LexicalBinding;
use crate::engine::parser;
use crate::engine::python_scope::PythonScopeIndex;
use crate::engine::tree_walk::ancestors;
use crate::language::LangId;
use crate::models::reference::{RefKind, SymbolReference};

/// 1 回の検出の中で使い回す証拠。キーのファイルは `parsed_ref_file` のキーと同じパス文字列。
#[derive(Default)]
pub(crate) struct FunctionOwnerCache {
    /// 参照索引の全名。変更した関数の数によらず、ファイルの木の走査を 1 回で済ませる。
    names: Option<Rc<HashMap<String, usize>>>,
    files: HashMap<String, Option<Rc<FileBindings>>>,
    /// (参照のファイル, 変更した関数の別名) → その別名だけを調べた束縛。
    alias_files: HashMap<(String, String), Option<Rc<FileBindings>>>,
    /// ファイル → [`names_are_written`]。
    written_files: HashMap<String, bool>,
    /// ほかの言語の定義のファイル → Python へ公開しうるか。
    exposed: HashMap<String, bool>,
}

/// 参照のあるファイル 1 つの束縛の証拠。証拠が持つノードの id は `file` の木に固有。
struct FileBindings {
    file: Rc<ParsedRefFile>,
    /// 実体のパス。
    path: PathBuf,
    imports: Option<PythonImportIndex>,
    /// ファイル自身の変数と、呼び出しの引数の名前の位置。
    own_names: HashSet<Point>,
    scopes: OnceCell<Option<PythonScopeIndex>>,
}

impl FileBindings {
    fn load(
        names: &HashMap<String, usize>,
        dir: &str,
        path: &str,
        caches: &mut ApiClosureCaches,
    ) -> Option<Self> {
        let file = parsed_ref_file_shared(dir, path, caches)
            .filter(|file| file.lang_id == LangId::Python)?;
        // `dir` の内容 (作業ツリーか index の写し) を読むので、同じファイルの関数も証明に使える。
        let imports = PythonImportIndex::build(
            file.tree.root_node(),
            &file.source,
            dir,
            path,
            names,
            &caches.python_imports,
            true,
        );
        Some(Self {
            path: Path::new(dir).join(path).canonicalize().ok()?,
            imports,
            own_names: PythonImportIndex::own_names(file.tree.root_node(), &file.source, names),
            scopes: OnceCell::new(),
            file,
        })
    }

    fn is_function_local(&self, node: Node<'_>) -> bool {
        self.scopes
            .get_or_init(|| PythonScopeIndex::build(self.file.tree.root_node(), &self.file.source))
            .as_ref()
            .is_some_and(|scopes| {
                scopes.resolve(node, &ancestors(node), &self.file.source)
                    == LexicalBinding::FunctionLocal
            })
    }
}

fn file_bindings(
    index: &ApiRefIndex,
    dir: &str,
    path: &str,
    caches: &mut ApiClosureCaches,
) -> Option<Rc<FileBindings>> {
    if let Some(found) = caches.python_function_owners.files.get(path) {
        return found.clone();
    }
    let names = Rc::clone(caches.python_function_owners.names.get_or_insert_with(|| {
        let names = index.names().map(|name| (name.to_owned(), 0));
        Rc::new(names.collect())
    }));
    let bindings = FileBindings::load(&names, dir, path, caches).map(Rc::new);
    caches
        .python_function_owners
        .files
        .insert(path.to_owned(), bindings.clone());
    bindings
}

/// [`file_bindings`] と同じ証拠を、索引に無い別名 `alias` について調べる。
fn alias_file_bindings(
    dir: &str,
    path: &str,
    alias: &str,
    caches: &mut ApiClosureCaches,
) -> Option<Rc<FileBindings>> {
    let key = (path.to_owned(), alias.to_owned());
    if let Some(found) = caches.python_function_owners.alias_files.get(&key) {
        return found.clone();
    }
    let names = HashMap::from([(alias.to_owned(), 0)]);
    let bindings = FileBindings::load(&names, dir, path, caches).map(Rc::new);
    caches
        .python_function_owners
        .alias_files
        .insert(key, bindings.clone());
    bindings
}

/// `path` のファイルに、名前を書かずに変数を読み書きできる書き方 (`import *`・`exec`・`globals()` など) が無いか。
pub(super) fn names_are_written(dir: &str, path: &str, caches: &mut ApiClosureCaches) -> bool {
    if let Some(found) = caches.python_function_owners.written_files.get(path) {
        return *found;
    }
    let found = parsed_ref_file_shared(dir, path, caches)
        .is_some_and(|file| python_names_are_written(file.tree.root_node(), &file.source));
    caches
        .python_function_owners
        .written_files
        .insert(path.to_owned(), found);
    found
}

/// 閉包判定で見る Python の定義と参照。
///
/// Python の定義を識別子で指せない言語の定義と参照は、同じ名前でも別物なので除く。ただし、除く定義の
/// ファイルが Python へ関数を公開しうるなら、Python の参照がその定義のものかもしれないので None。
pub(super) fn python_references<'a>(
    dir: &str,
    refs: &'a [SymbolReference],
    caches: &mut ApiClosureCaches,
) -> Option<Cow<'a, [SymbolReference]>> {
    let mut unrelated_files = HashMap::new();
    let mut kept = Vec::with_capacity(refs.len());
    for reference in refs {
        let path = reference.path.as_str();
        let unrelated = *unrelated_files.entry(path).or_insert_with(|| {
            crate::engine::refs::detect_source_lang(&Path::new(dir).join(path))
                .is_some_and(|lang| !lang.can_reference_definition_in(LangId::Python))
        });
        if !unrelated {
            kept.push(reference);
        } else if reference.kind == Some(RefKind::Definition)
            && may_expose_to_python(dir, path, caches)
        {
            return None;
        }
    }
    Some(if kept.len() == refs.len() {
        Cow::Borrowed(refs)
    } else {
        Cow::Owned(kept.into_iter().cloned().collect())
    })
}

/// `path` のファイルが、定義を Python へ公開しうるか。読めないファイルは公開しうるとする。
fn may_expose_to_python(dir: &str, path: &str, caches: &mut ApiClosureCaches) -> bool {
    *caches
        .python_function_owners
        .exposed
        .entry(path.to_owned())
        .or_insert_with(|| {
            camino::Utf8PathBuf::from_path_buf(Path::new(dir).join(path))
                .ok()
                .and_then(|path| parser::read_file(&path).ok())
                .is_none_or(|source| has_python_export_marker(&source))
        })
}

/// 拡張モジュールの生成や C ABI で、定義を Python から呼べるようにする印があるか。空白の入れ方に
/// よらないよう、空白を除いたソースで探す。
fn has_python_export_marker(source: &[u8]) -> bool {
    let Ok(source) = std::str::from_utf8(source) else {
        return true;
    };
    let compact: String = source.chars().filter(|c| !c.is_whitespace()).collect();
    [
        "pyo3",
        "pyfunction",
        "pymodule",
        "pymethods",
        "cpython",
        "Python.h",
        "pybind11",
        "nanobind",
        "boost/python",
        "PyMethodDef",
        "uniffi",
        "extern\"C\"",
        "no_mangle",
        "export_name",
        "cdecl",
    ]
    .iter()
    .any(|marker| compact.contains(marker))
}

/// 実装と対になる宣言だけを書く型スタブか。
pub(super) fn is_type_stub(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pyi"))
}

/// 変更した関数。
pub(super) struct ChangedFunction {
    /// 定義したファイルの実体のパス。
    path: PathBuf,
    /// 同じ名前で呼ばれうる Python の定義がほかにもあるか。
    has_competitors: bool,
}

impl ChangedFunction {
    /// `others` は、変更した関数のほかの同名の定義。型スタブの定義があれば、変更した関数そのものの宣言
    /// かもしれないので None。
    pub(super) fn resolve(
        dir: &str,
        path: &str,
        name: &str,
        others: &[&SymbolReference],
        caches: &mut ApiClosureCaches,
    ) -> Option<Self> {
        if others.iter().any(|other| is_type_stub(&other.path)) {
            return None;
        }
        Some(Self {
            path: Path::new(dir).join(path).canonicalize().ok()?,
            has_competitors: others
                .iter()
                .any(|other| !is_parameter(dir, name, other, caches)),
        })
    }

    /// 変更した関数に付けた別名 `alias` と同じ綴りの参照が、別名とは別のものを指すと証明できるか。別名には定義が
    /// 無いので、定義のあるファイルが分かれば別のもの。
    pub(super) fn is_unrelated_to_alias(
        dir: &str,
        alias: &str,
        reference: &SymbolReference,
        caches: &mut ApiClosureCaches,
    ) -> bool {
        let undefined = Self {
            path: PathBuf::new(),
            has_competitors: false,
        };
        let owner = alias_file_bindings(dir, &reference.path, alias, caches)
            .and_then(|bindings| undefined.prove(&bindings, dir, alias, reference, caches));
        matches!(owner, Some(ReferenceOwner::Other))
    }

    /// 参照 1 件の帰属。
    ///
    /// ほかに同じ名前の Python の定義があるときは、直した呼び出しが別の定義のものかもしれない。変更した
    /// 関数のものと証明できない参照は、追随を求めるだけで、閉じる証拠には数えない。
    pub(super) fn classify(
        &self,
        index: &ApiRefIndex,
        dir: &str,
        name: &str,
        reference: &SymbolReference,
        caches: &mut ApiClosureCaches,
    ) -> ReferenceOwner {
        file_bindings(index, dir, &reference.path, caches)
            .and_then(|bindings| self.prove(&bindings, dir, name, reference, caches))
            .unwrap_or(if self.has_competitors {
                ReferenceOwner::Candidate
            } else {
                ReferenceOwner::Target
            })
    }

    /// 別名を付けた import の帰属。`owner` は、import の先の関数を定義したファイル。決められないときに、同じ名前の
    /// 定義がほかに無ければ、変更した関数のものとみなす。
    pub(super) fn classify_import(&self, owner: Option<&Path>) -> ReferenceOwner {
        match owner {
            Some(owner) if owner == self.path => ReferenceOwner::Target,
            Some(_) => ReferenceOwner::Other,
            None if self.has_competitors => ReferenceOwner::Unknown,
            None => ReferenceOwner::Target,
        }
    }

    /// 変更した関数への参照か、別の定義への参照かを証明する。どちらとも決められなければ None。
    fn prove(
        &self,
        bindings: &FileBindings,
        dir: &str,
        name: &str,
        reference: &SymbolReference,
        caches: &mut ApiClosureCaches,
    ) -> Option<ReferenceOwner> {
        let node = ref_name_node(&bindings.file, name, reference.line, reference.column)?;
        let in_changed_file = bindings.path == self.path;
        if let Some(imports) = &bindings.imports {
            if let Some(owner) = imports.owner(node, &bindings.file.source) {
                return Some(if owner == self.path {
                    ReferenceOwner::Target
                } else {
                    ReferenceOwner::Other
                });
            }
            // 裸の名前なら同じファイルの関数の呼び出しで、変更したファイルでは変更した関数そのもの。
            if imports.is_non_method_site(node) && (is_attribute_name(node) || !in_changed_file) {
                return Some(ReferenceOwner::Other);
            }
        }
        if bindings.is_function_local(node)
            || !in_changed_file && bindings.own_names.contains(&node.start_position())
        {
            return Some(ReferenceOwner::Other);
        }
        (in_changed_file
            && super::python_call_arity::calls_function_of_same_file(
                dir,
                &reference.path,
                name,
                node,
                caches,
            ))
        .then_some(ReferenceOwner::Target)
    }
}

/// 参照の一覧が定義に数える、関数の引数の名前 (`def summary(total):`) か。関数の外からは呼べない。
fn is_parameter(
    dir: &str,
    name: &str,
    definition: &SymbolReference,
    caches: &mut ApiClosureCaches,
) -> bool {
    parsed_ref_file_shared(dir, &definition.path, caches).is_some_and(|file| {
        !file.tree.root_node().has_error()
            && ref_name_node(&file, name, definition.line, definition.column)
                .and_then(|node| node.parent())
                .is_some_and(|parent| parent.kind() == "parameters")
    })
}

/// `node` が属性の名前 (`receiver.name` の `name`) か。
fn is_attribute_name(node: Node<'_>) -> bool {
    node.parent().is_some_and(|parent| {
        parent.kind() == "attribute"
            && parent
                .child_by_field_name("attribute")
                .is_some_and(|name| name.id() == node.id())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_export_markers_ignore_spacing_and_unreadable_text() {
        for source in [
            "#[pyfunction]\nfn total(x: u32) -> u32 { x }\n",
            "#[unsafe(no_mangle)]\npub extern \"C\" fn total() {}\n",
            "extern  \"C\"\n{\nint total(int count);\n}\n",
            "#include <Python.h>\n",
            "@_cdecl(\"total\")\npublic func total() {}\n",
        ] {
            assert!(has_python_export_marker(source.as_bytes()), "{source}");
        }
        assert!(has_python_export_marker(&[0xff]));
        for source in [
            "fn total(x: u32) -> u32 { x }\n",
            "export function total(cart) { return cart.length; }\n",
            "static int total(int count) { return count; }\n",
        ] {
            assert!(!has_python_export_marker(source.as_bytes()), "{source}");
        }
    }
}
