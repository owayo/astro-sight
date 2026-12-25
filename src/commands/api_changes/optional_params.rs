//! 末尾に省略できる引数を足した変更を、リポジトリの中の使い方と合わせて決める。

use std::rc::Rc;

use tree_sitter::Point;

use super::ref_index::{
    is_line_updated, is_same_file, own_bindings_of, parsed_ref_file_shared,
    ref_is_pass_through_reexport,
};
use super::*;
use crate::engine::optional_params::{
    self, ExtendedFunctions, Sites, changed_types, may_declare_types,
};
use crate::engine::own_bindings::ChangedFunctions;
use crate::language::LangId;
use crate::models::impact::DiffFile;
use crate::models::reference::{RefKind, SymbolReference};

/// 引数の並びのほかが同じで、末尾に省略できる引数を足しただけの関数は、リポジトリの中の使い方がどれも、足した
/// 引数に届かない直接の呼び出しなら互換とする。TypeScript と Python は、宣言だけで決める判定が別にある。
pub(crate) fn detect_trailing_optional_params_by_uses(
    index: &ApiRefIndex,
    site: &CompatibleModSite<'_>,
    sources: &mut SignatureSourceCache<'_>,
    caches: &mut ApiClosureCaches,
    diff_files: &[DiffFile],
    public_name_differs: bool,
) -> Option<CompatibleApiModification> {
    let lang = site.lang_in(&[
        LangId::Cpp,
        LangId::CSharp,
        LangId::Javascript,
        LangId::Kotlin,
        LangId::Ruby,
        LangId::Swift,
    ])?;
    let name = bare_name(site.name);
    let change = Change::read(index, site, sources)?;
    if public_name_differs
        || lang == LangId::Javascript && embedded_js_sources_may_mention(site.dir, &[name], caches)
    {
        return None;
    }
    let references = index.complete_refs_for(name)?;
    let mut references = references.iter();
    (references.all(|reference| change.is_unaffected(reference, caches))
        && !change.names_changed_types(lang, site, sources, diff_files))
    .then(|| site.compatible("trailing_optional_params"))
}

/// TypeScript: `rows.map(convert)` のように、足した引数に値を渡す標準のメソッドへ関数を渡した行が残っているか。
pub(crate) fn passes_added_parameters(
    index: &ApiRefIndex,
    site: &CompatibleModSite<'_>,
    sources: &mut SignatureSourceCache<'_>,
    caches: &mut ApiClosureCaches,
    diff_files: &[crate::models::impact::DiffFile],
) -> bool {
    let Some(change) = Change::read(index, site, sources) else {
        return false;
    };
    let name = bare_name(site.name);
    let references = index.refs_for(name).unwrap_or_default();
    references.iter().any(|reference| {
        let at = Point::new(reference.line, reference.column);
        change
            .sites(&reference.path, caches)
            .is_some_and(|sites| sites.reaches_added_parameters(&change.extended, name, at))
            && !change.is_own_name(reference, caches)
            && !is_line_updated(site.dir, site.base, reference, diff_files, caches)
    })
}

/// 末尾に省略できる引数を足した変更 1 件。
struct Change<'a> {
    index: &'a ApiRefIndex,
    dir: &'a str,
    path: &'a str,
    name: &'a str,
    extended: ExtendedFunctions,
    functions: Option<Rc<ChangedFunctions>>,
}

impl<'a> Change<'a> {
    fn read(
        index: &'a ApiRefIndex,
        site: &CompatibleModSite<'a>,
        sources: &mut SignatureSourceCache<'_>,
    ) -> Option<Self> {
        let lang = site.lang_id?;
        let pair = sources.get(site)?;
        let trees = pair.parse_pair(lang)?;
        let symbols = pair.symbols(lang)?;
        let (old, new) = pair.sides((&trees.0, &trees.1), &symbols);
        let name = bare_name(site.name);
        let container = site.name.rsplit_once('.').map(|(container, _)| container);
        let changed = new
            .symbols
            .iter()
            .filter(|symbol| symbol.name == name && symbol.container.as_deref() == container);
        let extended = ExtendedFunctions::of(lang, new, changed, || Some(old));
        extended.get(name)?;
        Some(Self {
            index,
            dir: site.dir,
            path: site.new_path,
            name,
            extended,
            functions: pair.changed_functions(lang),
        })
    }

    /// 見出しに書いた型を、ほかのファイルで変えたか。読めないファイルは、変えたとみなす。
    fn names_changed_types(
        &self,
        lang: LangId,
        site: &CompatibleModSite<'_>,
        sources: &SignatureSourceCache<'_>,
        diff_files: &[DiffFile],
    ) -> bool {
        const MISSING: &str = "/dev/null";
        let Some(extended) = self.extended.get(self.name) else {
            return true;
        };
        diff_files.iter().any(|file| {
            let path = if file.new_path == MISSING {
                &file.old_path
            } else {
                &file.new_path
            };
            if path == self.path || !may_declare_types(lang, path) {
                return false;
            }
            let old = match file.old_path.as_str() {
                MISSING => Some(Vec::new()),
                path => sources.read_base(site, path),
            };
            let new = match file.new_path.as_str() {
                MISSING => Some(Vec::new()),
                path => load_new_source(self.dir, path).map(|source| source.to_vec()),
            };
            let changed = old.zip(new);
            changed
                .and_then(|(old, new)| changed_types(path, &old, &new))
                .is_none_or(|changed| !changed.is_disjoint(&extended.mentions))
        })
    }

    /// `reference` が、足した引数に届かない使い方か、変えた関数と関わりのない名前か。
    fn is_unaffected(&self, reference: &SymbolReference, caches: &mut ApiClosureCaches) -> bool {
        let at = Point::new(reference.line, reference.column);
        let is_definition = reference.kind == Some(RefKind::Definition);
        let is_target = is_same_file(self.path, &reference.path, self.dir, caches);
        if is_definition && is_target || self.is_own_name(reference, caches) {
            return true;
        }
        let Some(sites) = self.sites(&reference.path, caches) else {
            return false;
        };
        if is_definition {
            return !sites
                .rivals(&self.extended, self.name)
                .any(|rival| rival == at);
        }
        sites.is_unaffected(&self.extended, self.name, at)
            || matches!(
                ref_import_role(self.dir, reference, self.name, caches),
                Some(RefImportRole::Plain)
            )
            || ref_is_pass_through_reexport(self.dir, reference, self.name, caches)
    }

    /// 変えたファイルのほかで、そのファイル自身の変数・メンバー・関数を指す名前か。
    fn is_own_name(&self, reference: &SymbolReference, caches: &mut ApiClosureCaches) -> bool {
        let function = self
            .functions
            .as_ref()
            .and_then(|functions| functions.get(self.name));
        let at = Point::new(reference.line, reference.column);
        function.is_some_and(|function| {
            !is_same_file(self.path, &reference.path, self.dir, caches)
                && own_bindings_of(self.index, self.dir, &reference.path, caches)
                    .is_some_and(|own| own.excludes(function, at))
        })
    }

    fn sites(&self, path: &str, caches: &mut ApiClosureCaches) -> Option<Rc<Sites>> {
        if let Some(sites) = caches.optional_sites.get(path) {
            return sites.clone();
        }
        let sites = parsed_ref_file_shared(self.dir, path, caches).map(|file| {
            let is_wanted = |name: &str| self.index.refs_for(name).is_some();
            let root = file.tree.root_node();
            Rc::new(optional_params::read(
                root,
                &file.source,
                file.lang_id,
                &is_wanted,
            ))
        });
        caches.optional_sites.insert(path.to_owned(), sites.clone());
        sites
    }
}
