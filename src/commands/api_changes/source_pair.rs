//! api.mod 互換判定器の共通入力 (`CompatibleModSite`) と old/new ソースの遅延取得。
//!
//! 互換判定器は言語ごとに 6 個あり、いずれも同じ 9 項目
//! (`dir` / `base` / `old_path` / `new_path` / `name` / `kind` / `old_sig` / `new_sig` /
//! `lang_id`) を必要とする。位置引数で渡すと `old_path` / `new_path`、`old_sig` / `new_sig`
//! のように同型 `&str` が隣接し、取り違えてもコンパイルが通ってしまうため構造体で束ねる。

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::engine::callable_contract::Side;
use crate::engine::own_bindings::ChangedFunctions;
use crate::engine::parser;
use crate::engine::parser::SourceBuf;
use crate::language::LangId;
use crate::models::review::CompatibleApiModification;
use crate::models::symbol::Symbol;

use super::super::git_input::{GitBlobBatch, git_show_blob};
use super::js_names::{JsNames, JsTree};
use super::python_names::{PythonNames, PythonTree};

/// api.mod 候補 1 件の現場情報 (互換判定器の共通入力)。
pub(crate) struct CompatibleModSite<'a> {
    pub(crate) dir: &'a str,
    pub(crate) base: &'a str,
    pub(crate) old_path: &'a str,
    pub(crate) new_path: &'a str,
    pub(crate) name: &'a str,
    pub(crate) kind: &'a str,
    pub(crate) old_sig: &'a str,
    pub(crate) new_sig: &'a str,
    pub(crate) lang_id: Option<LangId>,
}

impl<'a> CompatibleModSite<'a> {
    /// 言語ゲート。`lang_id` が `allowed` に含まれればその言語を返す。
    /// 判定器ごとに対象言語が違う (TS/TSX のみ / +JS / Python) ため許可集合は引数で渡す。
    pub(crate) fn lang_in(&self, allowed: &[LangId]) -> Option<LangId> {
        self.lang_id.filter(|l| allowed.contains(l))
    }

    /// 互換変更 1 件を組み立てる。`file` は常に新側パス。
    pub(crate) fn compatible(&self, reason: &str) -> CompatibleApiModification {
        CompatibleApiModification {
            change_evidence: None,
            inline_module: None,
            name: self.name.to_string(),
            kind: self.kind.to_string(),
            file: self.new_path.to_string(),
            old_signature: Some(self.old_sig.to_string()),
            new_signature: Some(self.new_sig.to_string()),
            reason: reason.to_string(),
        }
    }

    /// old 側 (base リビジョン) と new 側 (working tree) のソースを取得する。
    /// 信頼境界外パスの再チェック → base 側 blob → working tree read の順で、
    /// いずれか失敗すれば `None` (= blocking 維持)。
    ///
    /// `blobs` は検出全体で共有する base 側の読み手。`None` (判定器を単体で呼ぶテスト) は
    /// 単発の `git show` で読む。どちらも同じ blob を返す。
    fn load_sources(&self, blobs: Option<&GitBlobBatch>) -> Option<OldNewSources> {
        // 信頼境界外のパスは多層防御で再チェックする。
        if !crate::engine::impact::is_safe_diff_path(self.old_path)
            || !crate::engine::impact::is_safe_diff_path(self.new_path)
        {
            return None;
        }
        let old = match blobs {
            Some(blobs) => blobs.read(self.old_path)?,
            None => git_show_blob(self.dir, self.base, self.old_path)?,
        };
        let new = load_new_source(self.dir, self.new_path)?;
        Some(OldNewSources::new(old, new))
    }
}

/// working tree 側だけを先に読み、old 側の `git show` が必要か安価に判定できるようにする。
pub(crate) fn load_new_source(dir: &str, new_path: &str) -> Option<SourceBuf> {
    if !crate::engine::impact::is_safe_diff_path(new_path) {
        return None;
    }
    let new_full = std::path::Path::new(dir).join(new_path);
    let new_utf8 = camino::Utf8Path::from_path(&new_full)?;
    parser::read_file(new_utf8).ok()
}

/// 相対指定子が一意な TS/TSX の実装ファイルを指す場合に、そのソースを読む。
pub(super) fn relative_ts_source(
    dir: &str,
    path: &str,
    module: &str,
) -> Option<(SourceBuf, LangId)> {
    module.strip_prefix("./")?;
    let (target, lang) = relative_ts_source_path(dir, path, module)?;
    Some((load_new_source(dir, &target)?, lang))
}

pub(super) fn relative_ts_source_path(
    dir: &str,
    path: &str,
    module: &str,
) -> Option<(String, LangId)> {
    let file = module.strip_prefix("./").or_else(|| {
        module
            .strip_prefix("../")
            .map(|rest| rest.trim_start_matches("../"))
    })?;
    if file.is_empty()
        || file
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || file.contains(['\\', ':', '?', '#', '%'])
        || super::removed_attribution::relative_directory_has_manifest(dir, path, module)
    {
        return None;
    }
    let target = super::ref_index::resolved_relative_source(dir, path, module)?;
    if target == path || super::ts_module_paths::is_declaration_path(&target) {
        return None;
    }
    let lang = LangId::from_path(camino::Utf8Path::new(&target)).ok()?;
    if !matches!(lang, LangId::Typescript | LangId::Tsx) {
        return None;
    }
    Some((target, lang))
}

/// 先読み済みの working tree ソースと base 側 blob を組にする。
///
/// 両パスはここでも再検証する。呼び出し側の前段ゲートを信頼境界にしない。
pub(crate) fn load_old_source_with_new(
    base_blobs: &GitBlobBatch,
    old_path: &str,
    new_path: &str,
    new: SourceBuf,
) -> Option<OldNewSources> {
    if !crate::engine::impact::is_safe_diff_path(old_path)
        || !crate::engine::impact::is_safe_diff_path(new_path)
    {
        return None;
    }
    let old = base_blobs.read(old_path)?;
    Some(OldNewSources::new(old, new))
}

/// base 側 blob と working tree ソースの組。
///
/// TS の `stripInternal` が当たる側は、`old` / `new` を宣言ファイルの型のメンバーにしたソース
/// ([`OldNewSources::publish`]) にし、元のソースも持つ。宣言の形の比較は `old` / `new` で、
/// 読み込んだ内容の照合 (在庫と同じ版か) と、宣言の外を変えていないことの字面の比較は元のソース
/// ([`OldNewSources::original_old`] / [`OldNewSources::original_new`]) で行う。
pub(crate) struct OldNewSources {
    pub(crate) old: Vec<u8>,
    pub(crate) new: SourceBuf,
    /// `publish` で書き換える前の旧版。書き換えていなければ None。
    original_old: Option<Vec<u8>>,
    /// `publish` で書き換える前の新版。書き換えていなければ None。
    original_new: Option<SourceBuf>,
    /// 言語ごとの構文木の組 (`old` / `new` の解析結果。解析できなければ None)。
    trees: RefCell<Vec<(LangId, Option<TreePair>)>>,
    /// 組の全体を見て求めた値 ([`OldNewSources::fact`])。
    facts: RefCell<HashMap<(LangId, TypeId), Rc<dyn Any>>>,
}

type TreePair = (tree_sitter::Tree, tree_sitter::Tree);

impl OldNewSources {
    pub(crate) fn new(old: Vec<u8>, new: SourceBuf) -> Self {
        Self {
            old,
            new,
            original_old: None,
            original_new: None,
            trees: RefCell::default(),
            facts: RefCell::default(),
        }
    }

    /// 元の旧版 (`publish` で型のメンバーを除く前)。
    pub(crate) fn original_old(&self) -> &[u8] {
        self.original_old.as_deref().unwrap_or(&self.old)
    }

    /// 元の新版 (`publish` で型のメンバーを除く前)。
    pub(crate) fn original_new(&self) -> &[u8] {
        self.original_new.as_deref().unwrap_or(&self.new)
    }

    /// `stripInternal` の当たる側を、宣言ファイルの型のメンバーにする (位置は変えない。元の
    /// ソースは残す。Issue #274)。
    pub(crate) fn publish(
        &mut self,
        strip_internal: &super::ts_strip_internal::StripInternal,
        old_path: &str,
        new_path: &str,
        lang: LangId,
    ) {
        // 旧版は base の版の設定で判定する (Issue #287)。
        if let Some(published) = strip_internal.published_old(old_path, lang, &self.old) {
            self.original_old = Some(std::mem::replace(&mut self.old, published));
        }
        if let Some(published) = strip_internal.published(new_path, lang, &self.new) {
            self.original_new = Some(std::mem::replace(&mut self.new, SourceBuf::Vec(published)));
        }
        self.trees.get_mut().clear();
        self.facts.get_mut().clear();
    }

    /// old / new を同一言語で parse したツリー組を返す。解析は言語ごとに 1 回だけで、返す組は
    /// 節を共有する複製 (参照カウントだけ)。
    pub(crate) fn parse_pair(&self, lang: LangId) -> Option<TreePair> {
        let mut trees = self.trees.borrow_mut();
        if let Some((_, pair)) = trees.iter().find(|(parsed, _)| *parsed == lang) {
            return pair.clone();
        }
        let pair = parser::parse_source(&self.old, lang)
            .ok()
            .and_then(|old| Some((old, parser::parse_source(&self.new, lang).ok()?)));
        trees.push((lang, pair.clone()));
        pair
    }

    /// 組の全体を見て求める値を、型ごとに 1 度だけ求めて共有する。同じ組を比べる宣言ごとに
    /// ファイル全体を見直さないために使う。`lang` は値を求める構文木の言語。
    pub(super) fn fact<T: 'static>(&self, lang: LangId, build: impl FnOnce() -> T) -> Rc<T> {
        let key = (lang, TypeId::of::<T>());
        let known = self.facts.borrow().get(&key).cloned();
        if let Some(value) = known.and_then(|value| value.downcast::<T>().ok()) {
            return value;
        }
        let value = Rc::new(build());
        self.facts
            .borrow_mut()
            .insert(key, Rc::clone(&value) as Rc<dyn Any>);
        value
    }

    /// 旧新のファイルのシンボル。
    pub(super) fn symbols(&self, lang: LangId) -> Option<Rc<PairSymbols>> {
        let (old, new) = self.parse_pair(lang)?;
        let symbols = |tree: &tree_sitter::Tree, source: &[u8]| {
            let root = tree.root_node();
            crate::engine::symbols::extract_symbols_without_complexity(root, source, lang)
                .unwrap_or_default()
        };
        Some(self.fact(lang, || PairSymbols {
            old: symbols(&old, &self.old),
            new: symbols(&new, &self.new),
        }))
    }

    /// 旧新の両方で、関数かメソッドの名前。
    pub(super) fn changed_functions(&self, lang: LangId) -> Option<Rc<ChangedFunctions>> {
        let (old, new) = self.parse_pair(lang)?;
        let symbols = self.symbols(lang)?;
        Some(self.fact(lang, || {
            let (old, new) = self.sides((&old, &new), &symbols);
            ChangedFunctions::of(lang, new, new.symbols, || Some(old))
        }))
    }

    /// 旧新のファイルの両側。
    pub(super) fn sides<'t>(
        &'t self,
        (old, new): (&'t tree_sitter::Tree, &'t tree_sitter::Tree),
        symbols: &'t PairSymbols,
    ) -> (Side<'t>, Side<'t>) {
        let side = |tree: &'t tree_sitter::Tree, source, symbols| Side {
            root: tree.root_node(),
            source,
            symbols,
        };
        (
            side(old, &self.old, &symbols.old),
            side(new, &self.new, &symbols.new),
        )
    }

    /// 旧新の JS/TS の構文木と、それぞれの名前の索引。
    pub(super) fn js_pair(&self, lang: LangId) -> Option<IndexedPair<'_, JsNames>> {
        self.indexed_pair(lang)
    }

    /// 旧版を `old`、新版を `new` として読んだ JS/TS の構文木と、それぞれの名前の索引。
    pub(super) fn js_pair_of(&self, old: LangId, new: LangId) -> Option<JsPairOf<'_>> {
        Some(JsPairOf(self.js_pair(old)?, self.js_pair(new)?))
    }

    /// 旧新の Python の構文木と、それぞれの名前の索引。
    pub(super) fn python_pair(&self, lang: LangId) -> Option<IndexedPair<'_, PythonNames>> {
        self.indexed_pair(lang)
    }

    fn indexed_pair<N: Default + 'static>(&self, lang: LangId) -> Option<IndexedPair<'_, N>> {
        Some(IndexedPair {
            sources: self,
            trees: self.parse_pair(lang)?,
            names: self.fact(lang, <(N, N)>::default),
        })
    }
}

/// 旧新のファイルのシンボル。
pub(super) struct PairSymbols {
    pub(super) old: Vec<Symbol>,
    pub(super) new: Vec<Symbol>,
}

/// 旧新の構文木と、それぞれの木の索引 `N`。
pub(super) struct IndexedPair<'s, N> {
    sources: &'s OldNewSources,
    trees: TreePair,
    names: Rc<(N, N)>,
}

impl IndexedPair<'_, JsNames> {
    pub(super) fn old_tree(&self) -> JsTree<'_> {
        JsTree::new(self.trees.0.root_node(), &self.sources.old, &self.names.0)
    }

    pub(super) fn new_tree(&self) -> JsTree<'_> {
        JsTree::new(self.trees.1.root_node(), &self.sources.new, &self.names.1)
    }
}

/// [`OldNewSources::js_pair_of`] の組。旧版の木は前者、新版の木は後者から取る。
pub(super) struct JsPairOf<'s>(IndexedPair<'s, JsNames>, IndexedPair<'s, JsNames>);

impl JsPairOf<'_> {
    pub(super) fn old_tree(&self) -> JsTree<'_> {
        self.0.old_tree()
    }

    pub(super) fn new_tree(&self) -> JsTree<'_> {
        self.1.new_tree()
    }
}

impl IndexedPair<'_, PythonNames> {
    pub(super) fn old_tree(&self) -> PythonTree<'_> {
        PythonTree::new(self.trees.0.root_node(), &self.sources.old, &self.names.0)
    }

    pub(super) fn new_tree(&self) -> PythonTree<'_> {
        PythonTree::new(self.trees.1.root_node(), &self.sources.new, &self.names.1)
    }
}

/// 直前に比べたファイルの組のソースと構文木。
///
/// 1 つのファイルで変えた宣言は続けて判定するので、直前の組だけを持てば、読み込みと構文解析は
/// 宣言の数によらず組ごとに 1 回で済む。差分のファイルの数に比例してメモリを使うこともない。
#[derive(Default)]
pub(crate) struct SharedSourcePair(RefCell<Option<(PairKey, Option<Rc<OldNewSources>>)>>);

/// 旧パス・新パス・`stripInternal` を当てる言語。
type PairKey = (String, String, Option<LangId>);

impl SharedSourcePair {
    fn get_or_load(
        &self,
        site: &CompatibleModSite<'_>,
        load: impl FnOnce() -> Option<OldNewSources>,
    ) -> Option<Rc<OldNewSources>> {
        if let Some(((old, new, lang), pair)) = &*self.0.borrow()
            && old == site.old_path
            && new == site.new_path
            && *lang == site.lang_id
        {
            return pair.clone();
        }
        // 次の組を読む前に、前の組を放す。
        self.clear();
        let pair = load().map(Rc::new);
        let key = (
            site.old_path.to_owned(),
            site.new_path.to_owned(),
            site.lang_id,
        );
        *self.0.borrow_mut() = Some((key, pair.clone()));
        pair
    }

    /// 組を放す。
    pub(crate) fn clear(&self) {
        *self.0.borrow_mut() = None;
    }
}

/// `OldNewSources` の遅延取得 + メモ化。
///
/// 1 シンボルにつき互換判定器が最大 6 個走り、いずれも同じ `(base:old_path, worktree:new_path)`
/// を読む。旧実装は判定器ごとに `git show` を起動していたため 1 件の api.mod で最大 6 プロセスを
/// spawn していた。ここで 1 度だけ取得して使い回す。
///
/// 遅延にするのは、言語ゲートや安価な pre-gate で全判定器が弾かれる場合 (Rust の api.mod 等) に
/// base 側 blob を 1 度も読まない現行挙動を保つため。
///
/// base 側は検出全体で共有する常駐の読み手 (`with_base_blobs`) から読む。シンボルごとに
/// `git show` を起動していた旧実装は、TS 関数 1000 ファイルの引数追加で API 差分フェーズの
/// 大半を占めていた。
///
/// TS の `stripInternal` が当たる側は、宣言ファイルから消える型のメンバーを除いたソースにする
/// ([`OldNewSources::publish`])。判定器は宣言ファイルを使う利用者から見た型を比べる。
///
/// 読み込んだ組は [`SharedSourcePair`] に置き、同じファイルの組を比べるほかのシンボルと共有する。
#[derive(Default)]
pub(crate) struct SignatureSourceCache<'b> {
    /// base 側 blob の読み手。`None` (判定器を単体で呼ぶテストの既定値) は単発の `git show`。
    base_blobs: Option<&'b GitBlobBatch>,
    /// TS の `stripInternal` の設定。`None` (テストの既定値) は当てない。
    strip_internal: Option<&'b super::ts_strip_internal::StripInternal>,
    /// ほかのシンボルと共有する組。`None` (テストの既定値) はこのキャッシュだけで使う。
    shared: Option<&'b SharedSourcePair>,
    /// 外 `None` = 未取得、内 `None` = 取得失敗 (再試行しない)。
    loaded: Option<Option<Rc<OldNewSources>>>,
}

impl<'b> SignatureSourceCache<'b> {
    pub(crate) fn with_base_blobs(
        base_blobs: &'b GitBlobBatch,
        strip_internal: &'b super::ts_strip_internal::StripInternal,
        shared: &'b SharedSourcePair,
    ) -> Self {
        Self {
            base_blobs: Some(base_blobs),
            strip_internal: Some(strip_internal),
            shared: Some(shared),
            loaded: None,
        }
    }

    pub(crate) fn for_inputs(inputs: &super::DetectionInputs<'b>) -> Self {
        Self::with_base_blobs(inputs.base_blobs, inputs.strip_internal, inputs.source_pair)
    }

    pub(crate) fn get(&mut self, site: &CompatibleModSite<'_>) -> Option<&OldNewSources> {
        let base_blobs = self.base_blobs;
        let strip_internal = self.strip_internal;
        let load = || {
            let mut sources = site.load_sources(base_blobs)?;
            if let (Some(strip_internal), Some(lang)) = (strip_internal, site.lang_id) {
                sources.publish(strip_internal, site.old_path, site.new_path, lang);
            }
            Some(sources)
        };
        let shared = self.shared;
        self.loaded
            .get_or_insert_with(|| match shared {
                Some(shared) => shared.get_or_load(site, load),
                None => load().map(Rc::new),
            })
            .as_deref()
    }

    /// 同じ diff のほかのファイル `path` の、base 側の中身。信頼境界の外のパスと、読めない
    /// ときは None。
    pub(crate) fn read_base(&self, site: &CompatibleModSite<'_>, path: &str) -> Option<Vec<u8>> {
        if !crate::engine::impact::is_safe_diff_path(path) {
            return None;
        }
        match self.base_blobs {
            Some(blobs) => blobs.read(path),
            None => git_show_blob(site.dir, site.base, path),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn site<'a>(path: &'a str, name: &'a str, lang: LangId) -> CompatibleModSite<'a> {
        CompatibleModSite {
            dir: ".",
            base: "HEAD",
            old_path: path,
            new_path: path,
            name,
            kind: "function",
            old_sig: "",
            new_sig: "",
            lang_id: Some(lang),
        }
    }

    fn sources(old: &str, new: &str) -> OldNewSources {
        OldNewSources::new(old.into(), SourceBuf::Vec(new.into()))
    }

    /// 同じファイルの組は 1 度だけ読み、別の組・別の言語・放した後は読み直す。読めなかった組も、
    /// 読めた組と同じく 1 度だけ試す。
    #[test]
    fn shared_pair_keeps_only_the_last_pair_of_files() {
        let shared = SharedSourcePair::default();
        let loads = Cell::new(0);
        let get = |path: &str, name: &str, lang: LangId, readable: bool| {
            let pair = shared.get_or_load(&site(path, name, lang), || {
                loads.set(loads.get() + 1);
                readable.then(|| sources(path, name))
            });
            (pair, loads.get())
        };
        let (first, count) = get("a.ts", "one", LangId::Typescript, true);
        assert_eq!((first.is_some(), count), (true, 1));
        // 同じ組なら、名前が違っても同じ値を共有する。
        let (second, count) = get("a.ts", "two", LangId::Typescript, true);
        assert_eq!(count, 1);
        assert!(Rc::ptr_eq(&first.unwrap(), &second.unwrap()));
        assert_eq!(get("a.ts", "one", LangId::Tsx, true).1, 2);
        let (missing, count) = get("b.ts", "one", LangId::Typescript, false);
        assert_eq!((missing.is_none(), count), (true, 3));
        let (missing, count) = get("b.ts", "two", LangId::Typescript, true);
        assert_eq!((missing.is_none(), count), (true, 3));
        assert_eq!(get("a.ts", "one", LangId::Typescript, true).1, 4);
        shared.clear();
        assert_eq!(get("a.ts", "one", LangId::Typescript, true).1, 5);
    }

    /// 使い回す構文木・索引・値は、毎回作り直したものと同じ。言語と型ごとに分け、`publish` で
    /// ソースを差し替えたら捨てる。
    #[test]
    fn shared_trees_and_facts_match_fresh_ones() {
        let (old, new) = ("function f(a) {}\n", "function f(a, b) {}\nf(1);\n");
        let pair = sources(old, new);
        for lang in [LangId::Javascript, LangId::Typescript, LangId::Tsx] {
            let fresh = sources(old, new);
            let (shared, fresh) = (pair.js_pair(lang).unwrap(), fresh.js_pair(lang).unwrap());
            for (shared, fresh) in [
                (shared.old_tree(), fresh.old_tree()),
                (shared.new_tree(), fresh.new_tree()),
            ] {
                assert_eq!(shared.root.to_sexp(), fresh.root.to_sexp(), "{lang:?}");
                let starts = |tree: JsTree<'_>, name: &str| -> Vec<usize> {
                    let nodes = tree.identifiers_named(name);
                    nodes.iter().map(|node| node.start_byte()).collect()
                };
                for name in ["f", "a", "b", "missing"] {
                    assert_eq!(starts(shared, name), starts(fresh, name), "{lang:?} {name}");
                }
            }
            // 後から取った組の節も、先に作った索引で引ける。
            let again = pair.js_pair(lang).unwrap();
            assert_eq!(again.new_tree().identifiers_named("f").len(), 2, "{lang:?}");
        }

        let builds = Cell::new(0);
        let count = |pair: &OldNewSources, lang: LangId| {
            *pair.fact(lang, || {
                builds.set(builds.get() + 1);
                builds.get()
            })
        };
        assert_eq!(count(&pair, LangId::Javascript), 1);
        assert_eq!(count(&pair, LangId::Javascript), 1);
        assert_eq!(count(&pair, LangId::Typescript), 2);
        assert_eq!(
            *pair.fact(LangId::Javascript, || "other type"),
            "other type"
        );
        assert_eq!(count(&sources(old, new), LangId::Javascript), 3);
    }
}
