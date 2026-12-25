//! Narrow proof for unchanged TS/JS references imported through named or star barrels.
//! Unknown module resolution and ambiguous exports keep the existing low-confidence route.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::engine::parser;
use crate::engine::symbols::js_module_exports::{self, ModuleExports};
use crate::language::LangId;

use super::FileContext;
mod object_reads;

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
enum OriginUse {
    Import,
    ObjectRead,
}

type OriginKey = (String, String, String, String, OriginUse);

#[derive(Default)]
pub(super) struct TsBarrelIndex {
    pub(super) ts_alias_references: Mutex<HashSet<(String, String)>>,
    index_reader: Option<Mutex<crate::commands::GitBlobBatch>>,
    unresolved_index: bool,
    /// 変えたファイルと、その番号。
    changed_files: HashMap<String, u32>,
    root: PathBuf,
    files: HashSet<String>,
    modules: Mutex<Modules>,
    memo: Mutex<HashMap<OriginKey, Origin>>,
    alias_modules: Mutex<HashMap<(String, String), Option<String>>>,
    object_sources: Mutex<HashMap<(String, String), Option<String>>>,
    proofs: Mutex<HashMap<(String, String, String), bool>>,
    reachability: Mutex<HashMap<(String, String), bool>>,
    object_reachability: Mutex<HashMap<(String, String), bool>>,
    paths: Vec<PathRule>,
    /// `extends` や `references` のある設定にも書いてある `paths`。
    declared_paths: Vec<PathRule>,
    import_sources: Mutex<HashMap<(String, String), Option<String>>>,
}

/// `paths` の 1 件。`*` の前と後ろ、置き換えた先、`*` が無いか。
type PathRule = (String, String, String, bool);

type Modules = HashMap<String, Option<Arc<Module>>>;

#[derive(Clone, Default)]
struct Module {
    possible_commonjs: bool,
    unproven_value_exports: bool,
    imports: HashMap<String, Vec<String>>,
    named: HashMap<String, Vec<(String, String)>>,
    stars: Vec<String>,
    local_exports: HashSet<String>,
    local_export_bindings: HashMap<String, String>,
    /// `export default` で公開した、名前のある宣言。
    default_local: Option<String>,
    /// `export * as 名前 from` の名前と、取り込む先。
    namespaces: HashMap<String, String>,
    /// import と `require` で受けた名前と、取り込む先と、その公開名。モジュール全体なら公開名は無い。
    import_bindings: HashMap<String, (String, Option<String>)>,
    /// CommonJS の公開名。
    common_js: HashMap<String, js_module_exports::Exported>,
    /// `module.exports` に入れたもの。
    whole: Option<js_module_exports::Exported>,
    /// 公開名をすべて引き継ぐ CommonJS のモジュール。
    spreads: Vec<String>,
    /// 公開する式の中に書いた名前。
    mentioned: HashSet<String>,
    /// 名前を持たない値を `export default` に入れた。
    has_default_value: bool,
    literal_exports: HashSet<String>,
    declared_functions: HashSet<String>,
    const_exports: HashSet<String>,
    dependencies: Vec<String>,
    opaque: bool,
}

/// 公開した名前をたどって着いたもの。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Exported {
    Declaration {
        file: String,
        /// `file` の中での名前。
        name: String,
    },
    /// モジュール全体。
    Module(String),
}

/// 公開した名前の、このファイルに書いてある行き先。
enum Step<'a> {
    Declaration(&'a str),
    Module(&'a str),
    From(&'a str, &'a str),
    /// 宣言でも、別のモジュールでもない値。
    Value,
}

impl Module {
    fn step(&self, name: &str) -> Option<Step<'_>> {
        if name == "default"
            && let Some(local) = &self.default_local
        {
            return Some(self.local(local));
        }
        if let Some(specifier) = self.namespaces.get(name) {
            return Some(Step::Module(specifier));
        }
        if let Some(local) = self.local_export_bindings.get(name) {
            return Some(self.local(local));
        }
        if let Some(name) = self.local_exports.get(name) {
            return Some(Step::Declaration(name));
        }
        if let Some(exported) = self.common_js.get(name)
            && *exported != js_module_exports::Exported::Value
        {
            return Some(self.common_js_step(exported));
        }
        // `{ convert: wrap(convert) }`・`exports[name] = convert`。
        if let Some(name) = self.mentioned.get(name) {
            return Some(self.local(name));
        }
        if self.common_js.contains_key(name) {
            return Some(Step::Value);
        }
        match self.named.get(name)?.as_slice() {
            [(specifier, imported)] => Some(Step::From(specifier, imported)),
            _ => None,
        }
    }

    fn common_js_step<'a>(&'a self, exported: &'a js_module_exports::Exported) -> Step<'a> {
        match exported {
            js_module_exports::Exported::Local(name) => self.local(name),
            js_module_exports::Exported::Required(required) => match &required.name {
                Some(name) => Step::From(&required.specifier, name),
                None => Step::Module(&required.specifier),
            },
            js_module_exports::Exported::Value => Step::Value,
        }
    }

    /// 公開名をすべて引き継ぐモジュール。`export *` は既定の公開を運ばない。
    fn forwarded(&self, name: &str) -> impl Iterator<Item = &String> {
        let whole = match &self.whole {
            Some(js_module_exports::Exported::Required(whole)) if whole.name.is_none() => {
                Some(&whole.specifier)
            }
            _ => None,
        };
        let stars = self.stars.iter().filter(move |_| name != "default");
        whole.into_iter().chain(&self.spreads).chain(stars)
    }

    fn is_common_js(&self) -> bool {
        self.whole.is_some() || !self.common_js.is_empty() || !self.spreads.is_empty()
    }

    /// 手元の名前。import した名前なら、取り込む先。
    fn local<'a>(&'a self, name: &'a str) -> Step<'a> {
        match self.import_bindings.get(name) {
            Some((specifier, Some(imported))) => Step::From(specifier, imported),
            Some((specifier, None)) => Step::Module(specifier),
            None => Step::Declaration(name),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    Changed,
    Other,
    Absent,
    Unknown,
}

impl TsBarrelIndex {
    pub(super) fn build(dir: &Path, files: &[PathBuf], changes: &[FileContext]) -> Self {
        if !changes.iter().any(|change| is_ts(change.lang_id)) {
            return Self::default();
        }
        Self {
            root: dir.to_path_buf(),
            files: files
                .iter()
                .filter_map(|path| path.strip_prefix(dir).ok().and_then(Path::to_str))
                .map(crate::git_support::normalize_workspace_separators)
                .collect(),
            paths: read_paths(dir),
            declared_paths: config_source(dir).map_or_else(Vec::new, |raw| path_rules(&raw, false)),
            ..Self::default()
        }
    }

    pub(super) fn from_index(dir: &Path) -> anyhow::Result<Self> {
        let dir = dir.to_str().ok_or_else(|| {
            anyhow::anyhow!("Cannot read staged module paths from a non-UTF-8 directory")
        })?;
        let (files, resolves) = crate::commands::index_module_paths(dir).ok_or_else(|| {
            anyhow::anyhow!("Cannot enumerate staged module paths within the 64 MiB metadata limit")
        })?;
        let mut index = Self {
            root: dir.into(),
            files,
            index_reader: Some(Mutex::new(crate::commands::GitBlobBatch::index(dir))),
            unresolved_index: !resolves,
            ..Self::default()
        };
        let configs = CONFIG_FILES.into_iter();
        let raw = configs
            .filter_map(|config| index.index_source(config))
            .next();
        if let Some(raw) = raw.and_then(|raw| String::from_utf8(raw).ok()) {
            index.declared_paths = path_rules(&raw, false);
        }
        Ok(index)
    }

    pub(super) fn snapshot_paths(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(String::as_str)
    }
    pub(super) fn omits_index_path(&self, path: &str) -> bool {
        self.index_reader.is_some() && !self.files.contains(path)
    }

    pub(super) fn index_source(&self, path: &str) -> Option<Vec<u8>> {
        if !self.files.contains(path) {
            return None;
        }
        self.index_reader
            .as_ref()?
            .lock()
            .ok()?
            .read_limited(path, crate::commands::MAX_INPUT_SIZE)
    }

    pub(super) fn index_changes(&mut self, changes: &[FileContext]) {
        let changes = changes.iter().zip(0..);
        self.changed_files = changes
            .filter(|(ctx, _)| is_ts(ctx.lang_id) && !ctx.cross_file_symbol_keys.is_empty())
            .map(|(ctx, fc)| (ctx.new_path.clone(), fc))
            .collect();
    }

    pub(super) fn has_changes(&self) -> bool {
        !self.changed_files.is_empty()
    }

    pub(super) fn changed_file(&self, path: &str) -> Option<u32> {
        self.changed_files.get(path).copied()
    }

    /// `caller` が `specifier` から `name` で取り込むもの。`name` が無ければ、モジュール全体。
    pub(super) fn imported(
        &self,
        caller: &str,
        specifier: &str,
        name: Option<&str>,
    ) -> Option<Exported> {
        let file = self.import_source(caller, specifier)?;
        match name {
            Some(name) => self.exported(&file, name),
            None => Some(Exported::Module(file)),
        }
    }

    /// `file` が `name` で公開するもの。行き先が 1 つに決まらなければ `None`。
    pub(super) fn exported(&self, file: &str, name: &str) -> Option<Exported> {
        let mut found = None;
        let mut visited = HashSet::new();
        let mut pending = vec![(file.to_owned(), name.to_owned())];
        while let Some((file, name)) = pending.pop() {
            if !visited.insert((file.clone(), name.clone())) {
                continue;
            }
            let Some(module) = self.module(&file) else {
                continue;
            };
            let next = match module.step(&name) {
                Some(Step::From(specifier, imported)) => {
                    let source = self.import_source(&file, specifier);
                    pending.extend(source.map(|source| (source, imported.to_owned())));
                    continue;
                }
                Some(Step::Module(specifier)) => {
                    self.import_source(&file, specifier).map(Exported::Module)
                }
                Some(Step::Declaration(local)) => Some(Exported::Declaration {
                    name: local.to_owned(),
                    file,
                }),
                Some(Step::Value) => continue,
                None => {
                    let sources = module.forwarded(&name);
                    let sources =
                        sources.filter_map(|specifier| self.import_source(&file, specifier));
                    pending.extend(sources.map(|source| (source, name.clone())));
                    // CommonJS のモジュールを既定の公開で受けると、モジュール全体になる。
                    let has_members = module.is_common_js() || module.has_default_value;
                    let is_whole = name == "default" && has_members;
                    is_whole.then_some(Exported::Module(file))
                }
            };
            if next.is_some() && found.is_some() && next != found {
                return None;
            }
            found = found.or(next);
        }
        found
    }

    /// モジュール全体として受けた値が、そのまま指す宣言 (`module.exports = convert`)。
    pub(super) fn whole(&self, file: &str) -> Option<Exported> {
        let mut file = file.to_owned();
        let mut visited = HashSet::new();
        while visited.insert(file.clone()) {
            let module = self.module(&file)?;
            match module.common_js_step(module.whole.as_ref()?) {
                Step::Declaration(name) => {
                    let name = name.to_owned();
                    return Some(Exported::Declaration { file, name });
                }
                Step::From(specifier, name) => {
                    return self.exported(&self.import_source(&file, specifier)?, name);
                }
                Step::Module(specifier) => file = self.import_source(&file, specifier)?,
                Step::Value => return None,
            }
        }
        None
    }

    /// import の先のファイル。設定を読み切れず (`extends` など) 証明できなければ、書いてあるとおりの
    /// パスにあるファイルとみなす。
    fn import_source(&self, from: &str, specifier: &str) -> Option<String> {
        if self.root.as_os_str().is_empty() {
            return None;
        }
        let directory = Path::new(from).parent()?.to_str()?.to_owned();
        let key = (directory, specifier.to_owned());
        if let Some(found) = self.import_sources.lock().ok()?.get(&key) {
            return found.clone();
        }
        let found = self.object_read_source(from, specifier).or_else(|| {
            self.resolve_with(from, specifier, &self.declared_paths)
                .filter(|found| !self.has_platform_variant(found))
        });
        let mut sources = self.import_sources.lock().ok()?;
        sources.insert(key, found.clone());
        found
    }

    /// `values.ts` の隣に `values.ios.ts` があると、`moduleSuffixes` でそちらに変わることがある。
    fn has_platform_variant(&self, path: &str) -> bool {
        let Some((stem, _)) = path.rsplit_once('.') else {
            return false;
        };
        ["ios", "android", "native", "web", "windows", "macos"]
            .iter()
            .flat_map(|platform| ["ts", "tsx", "js", "jsx"].map(|ext| (platform, ext)))
            .any(|(platform, ext)| self.files.contains(&format!("{stem}.{platform}.{ext}")))
    }

    pub(super) fn proves_origin(&self, caller: &str, name: &str, changed: &str) -> bool {
        // `export *` never forwards a default export.
        if name == "default" {
            return false;
        }
        let key = (caller.to_owned(), name.to_owned(), changed.to_owned());
        if let Ok(proofs) = self.proofs.lock()
            && let Some(&result) = proofs.get(&key)
        {
            return result;
        }
        let result = self.proves_origin_uncached(caller, name, changed);
        if let Ok(mut proofs) = self.proofs.lock() {
            proofs.insert(key, result);
        }
        result
    }

    /// `caller` の import に書いた `specifier` が指すファイル。
    pub(super) fn imported_file(&self, caller: &str, specifier: &str) -> Option<String> {
        self.resolve_for::<false>(caller, specifier)
    }

    /// `file` が `exported` の名前で公開するものが、`changed` (ファイルと名前) の宣言か。再公開を
    /// たどれなければ `None`。
    pub(super) fn exports_declaration(
        &self,
        file: &str,
        exported: &str,
        changed: (&str, &str),
    ) -> Option<bool> {
        let mut visiting = HashSet::new();
        match self.origin(
            OriginUse::Import,
            file,
            exported,
            changed.0,
            changed.1,
            &mut visiting,
        ) {
            Origin::Changed => Some(true),
            Origin::Other => Some(false),
            Origin::Absent | Origin::Unknown => None,
        }
    }

    /// 直接のオブジェクトなら問い合わせたパスを比較し、独立なリテラルなら影響しない。
    /// 再輸出や変数経由の別名では、オブジェクトがパスの途中に現れる可能性も残す。
    pub(super) fn query_observes_change(
        &self,
        caller: &str,
        specifier: &str,
        exported: Option<&str>,
        changed: &str,
        name: &str,
        member_unchanged: bool,
    ) -> bool {
        let Some(target) = self.resolve(caller, specifier) else {
            return true;
        };
        if target == changed && exported == Some(name) {
            return !member_unchanged;
        }
        !exported
            .zip(self.module(&target))
            .is_some_and(|(export, module)| {
                !module.opaque && module.literal_exports.contains(export)
            })
            && self.module_may_reach(&target, changed)
    }

    pub(super) fn module_may_reach(&self, from: &str, changed: &str) -> bool {
        self.reaches::<false>(from, changed, None, &self.reachability)
    }

    fn reaches<const WRITE: bool>(
        &self,
        from: &str,
        changed: &str,
        overrides: Option<&Modules>,
        cache: &Mutex<HashMap<(String, String), bool>>,
    ) -> bool {
        let key = (from.to_owned(), changed.to_owned());
        if let Some(result) = cache.lock().ok().and_then(|cache| cache.get(&key).copied()) {
            return result;
        }
        let mut seen = HashSet::new();
        let mut pending = vec![from.to_owned()];
        let result = 'search: loop {
            let Some(path) = pending.pop() else {
                break false;
            };
            if path == changed {
                break true;
            }
            if !seen.insert(path.clone()) {
                continue;
            }
            let Some(module) = self.module_with_overrides(&path, overrides) else {
                break true;
            };
            if module.opaque || WRITE && module.possible_commonjs {
                break true;
            }
            for specifier in &module.dependencies {
                let Some(target) = self.resolve_for::<WRITE>(&path, specifier) else {
                    break 'search true;
                };
                pending.push(target);
            }
        };
        if let Ok(mut cache) = cache.lock() {
            cache.insert(key, result);
        }
        result
    }

    fn module_with_overrides(
        &self,
        path: &str,
        overrides: Option<&Modules>,
    ) -> Option<Arc<Module>> {
        overrides
            .and_then(|o| o.get(path))
            .cloned()
            .unwrap_or_else(|| self.module(path))
    }

    fn proves_origin_uncached(&self, caller: &str, name: &str, changed: &str) -> bool {
        let Some(module) = self.module(caller) else {
            return false;
        };
        let Some(specifiers) = module.imports.get(name) else {
            return false;
        };
        // Multiple import bindings or unresolved module candidates cannot prove ownership.
        if specifiers.len() != 1 {
            return false;
        }
        let Some(path) = self.resolve(caller, &specifiers[0]) else {
            return false;
        };
        let mut visiting = HashSet::new();
        self.origin(OriginUse::Import, &path, name, changed, name, &mut visiting) == Origin::Changed
    }

    fn module(&self, path: &str) -> Option<Arc<Module>> {
        if !self.files.contains(path) {
            return None;
        }
        if let Some(cached) = self.modules.lock().ok()?.get(path).cloned() {
            return cached;
        }
        let parsed = self.parse_module(path);
        self.modules
            .lock()
            .ok()?
            .entry(path.to_owned())
            .or_insert_with(|| parsed.clone())
            .clone()
    }

    fn parse_module(&self, path: &str) -> Option<Arc<Module>> {
        let lang = LangId::from_path(camino::Utf8Path::new(path)).ok()?;
        if !is_ts(lang) {
            return None;
        }
        let source = if self.index_reader.is_some() {
            self.index_source(path)?
        } else {
            crate::engine::bounded_read::read_input_file(&self.root.join(path))?
        };
        module_from_source(&source, lang)
    }

    fn origin(
        &self,
        usage: OriginUse,
        path: &str,
        name: &str,
        changed: &str,
        changed_name: &str,
        visiting: &mut HashSet<(String, String)>,
    ) -> Origin {
        let memo_key = (
            path.to_owned(),
            name.to_owned(),
            changed.to_owned(),
            changed_name.to_owned(),
            usage,
        );
        if let Ok(memo) = self.memo.lock()
            && let Some(&result) = memo.get(&memo_key)
        {
            return result;
        }
        let visit_key = (path.to_owned(), name.to_owned());
        if !visiting.insert(visit_key.clone()) {
            return Origin::Unknown;
        }
        let result = self.origin_inner(usage, path, name, changed, changed_name, visiting);
        visiting.remove(&visit_key);
        if result != Origin::Unknown
            && let Ok(mut memo) = self.memo.lock()
        {
            memo.insert(memo_key, result);
        }
        result
    }

    fn origin_inner(
        &self,
        usage: OriginUse,
        path: &str,
        name: &str,
        changed: &str,
        changed_name: &str,
        visiting: &mut HashSet<(String, String)>,
    ) -> Origin {
        let Some(module) = self.module(path) else {
            return Origin::Unknown;
        };
        if module.opaque {
            return Origin::Unknown;
        }
        if usage == OriginUse::ObjectRead && module.unproven_value_exports {
            return Origin::Unknown;
        }
        if module.local_exports.contains(name) {
            return if path == changed && name == changed_name {
                Origin::Changed
            } else {
                Origin::Other
            };
        }
        let resolve = |specifier: &str| match usage {
            OriginUse::Import => self.resolve_for::<false>(path, specifier),
            OriginUse::ObjectRead => self.object_read_source(path, specifier),
        };
        if let Some(edges) = module.named.get(name) {
            if edges.len() != 1 {
                return Origin::Unknown;
            }
            let (specifier, source_name) = &edges[0];
            let Some(target) = resolve(specifier) else {
                return Origin::Unknown;
            };
            return self.origin(usage, &target, source_name, changed, changed_name, visiting);
        }
        let mut found = Origin::Absent;
        for specifier in &module.stars {
            let Some(target) = resolve(specifier) else {
                return Origin::Unknown;
            };
            match self.origin(usage, &target, name, changed, changed_name, visiting) {
                Origin::Unknown => return Origin::Unknown,
                Origin::Absent => {}
                result if found == Origin::Absent => found = result,
                _ => return Origin::Unknown,
            }
        }
        found
    }

    fn path_alias_bases(
        &self,
        from: &str,
        specifier: &str,
        rules: &[PathRule],
    ) -> Option<Vec<String>> {
        if !self.root_config_applies(from) {
            return None;
        }
        let mut best = 0;
        let mut matches = Vec::new();
        for (prefix, suffix, replacement, exact) in rules {
            if *exact && specifier != prefix {
                continue;
            }
            let Some(rest) = specifier
                .strip_prefix(prefix)
                .and_then(|s| s.strip_suffix(suffix))
            else {
                continue;
            };
            let specificity = if *exact { usize::MAX } else { prefix.len() };
            if specificity > best {
                best = specificity;
                matches.clear();
            }
            if specificity == best {
                matches.push(replacement.replace('*', rest));
            }
        }
        Some(matches)
    }

    fn resolve_for<const CONST_ALIAS: bool>(&self, from: &str, specifier: &str) -> Option<String> {
        if self.unresolved_index {
            return None;
        }
        if self.index_reader.is_some() {
            if !specifier.starts_with('.') || specifier.contains(['?', '#', '\\']) {
                return None;
            }
            let here = Path::new(from).parent()?.join(specifier);
            let base = normalize(here.to_str()?)?;
            if self.files.contains(&format!("{base}/package.json")) {
                return None;
            }
            if crate::commands::ts_const_rebinding::directory_specifier(specifier) {
                if base.is_empty() {
                    return None;
                }
                return self.resolve(from, &format!("{specifier}/index"));
            }
            return self.resolve(from, specifier);
        }
        if !CONST_ALIAS {
            return self.resolve(from, specifier);
        }
        // 同じディレクトリの import は相対パス・設定・package.json の証明を共用する。
        let key = (
            Path::new(from).parent()?.to_str()?.to_owned(),
            specifier.to_owned(),
        );
        if let Some(cached) = self.alias_modules.lock().ok()?.get(&key).cloned() {
            return cached;
        }
        let result = (|| {
            let mapped;
            let relative = if specifier.starts_with('.') {
                specifier
            } else {
                let bases = self.path_alias_bases(from, specifier, &self.paths)?;
                let [base] = bases.as_slice() else {
                    return None;
                };
                // paths の置換先はプロジェクトのルート基準。参照ファイル基準へ戻し、
                // 拡張子・package.json・設定を相対 import と同じ条件で確認する。
                let up = "../".repeat(Path::new(from).parent()?.components().count());
                mapped = format!("./{up}{base}");
                &mapped
            };
            crate::commands::ts_const_rebinding::resolved_const_import(
                self.root.to_str()?,
                from,
                relative,
            )
        })();
        self.alias_modules.lock().ok()?.insert(key, result.clone());
        result
    }

    fn resolve(&self, from: &str, specifier: &str) -> Option<String> {
        self.resolve_with(from, specifier, &self.paths)
    }

    fn resolve_with(&self, from: &str, specifier: &str, rules: &[PathRule]) -> Option<String> {
        if specifier.contains('?') || specifier.contains('#') || specifier.contains('\\') {
            return None;
        }
        let bases: Vec<String> = if specifier == "."
            || specifier == ".."
            || specifier.starts_with("./")
            || specifier.starts_with("../")
        {
            let parent = Path::new(from).parent()?.to_str()?;
            vec![if parent.is_empty() {
                specifier.to_owned()
            } else {
                format!("{parent}/{specifier}")
            }]
        } else {
            self.path_alias_bases(from, specifier, rules)?
        };
        let mut found = None;
        for base in bases {
            let base = normalize(&base)?;
            let stem = Path::new(&base);
            let ext = stem.extension().and_then(|ext| ext.to_str());
            let (direct, index): (Vec<String>, Vec<String>) = if matches!(
                ext,
                Some("ts" | "tsx" | "js" | "jsx" | "mts" | "cts" | "mjs" | "cjs")
            ) {
                let root = stem.with_extension("").to_string_lossy().into_owned();
                let mut candidates = vec![base.clone()];
                if matches!(ext, Some("js" | "jsx" | "mjs" | "cjs")) {
                    for mapped in ["ts", "tsx", "mts", "cts"] {
                        candidates.push(format!("{root}.{mapped}"));
                    }
                }
                (candidates, Vec::new())
            } else {
                let direct = ["ts", "tsx", "d.ts", "js", "jsx", "mts", "cts", "mjs", "cjs"]
                    .iter()
                    .map(|ext| format!("{base}.{ext}"))
                    .collect();
                let index = ["ts", "tsx", "d.ts", "js", "jsx"]
                    .iter()
                    .map(|ext| format!("{base}/index.{ext}"))
                    .collect();
                (direct, index)
            };
            let direct_hit = self.unique_existing(direct)?;
            let candidate = if direct_hit.is_some() {
                direct_hit
            } else {
                self.unique_existing(index)?
            };
            if let Some(candidate) = candidate {
                if found.is_some() {
                    return None;
                }
                found = Some(candidate);
            }
        }
        found
    }

    fn unique_existing(&self, candidates: Vec<String>) -> Option<Option<String>> {
        let mut found = None;
        for candidate in candidates {
            if self.has_file(&candidate) {
                if found.is_some() {
                    return None;
                }
                found = Some(candidate);
            }
        }
        Some(found)
    }

    fn has_file(&self, path: &str) -> bool {
        if self.index_reader.is_some() {
            self.files.contains(path)
        } else {
            self.root.join(path).is_file()
        }
    }

    fn root_config_applies(&self, from: &str) -> bool {
        let Some(mut dir) = Path::new(from).parent() else {
            return false;
        };
        while !dir.as_os_str().is_empty() {
            let Some(path) = dir.to_str() else {
                return false;
            };
            let path = crate::git_support::normalize_workspace_separators(path);
            if CONFIG_FILES
                .iter()
                .any(|config| self.has_file(&format!("{path}/{config}")))
            {
                return false;
            }
            let Some(parent) = dir.parent() else {
                return false;
            };
            dir = parent;
        }
        true
    }
}

pub(super) struct WriteOrigins<'a> {
    index: &'a TsBarrelIndex,
    versions: Modules,
    resolution_changed: bool,
    reachability: Mutex<HashMap<(String, String), bool>>,
}

impl<'a> WriteOrigins<'a> {
    pub(super) fn new(index: &'a TsBarrelIndex) -> Self {
        Self {
            index,
            versions: Modules::new(),
            resolution_changed: false,
            reachability: Mutex::default(),
        }
    }
    pub(super) fn observe_change(&mut self, path: &str, old: impl FnOnce() -> Option<Vec<u8>>) {
        if let Ok(lang) = LangId::from_path(camino::Utf8Path::new(path))
            && is_ts(lang)
        {
            // どちらかの版で依存するモジュールを辿る。独立した公開値は両版での証明が要る。
            let summary = old()
                .and_then(|s| module_from_source(&s, lang))
                .zip(self.index.module(path))
                .map(|(old, new)| {
                    let mut combined = Arc::unwrap_or_clone(old);
                    combined
                        .dependencies
                        .extend(new.dependencies.iter().cloned());
                    combined.dependencies.sort_unstable();
                    combined.dependencies.dedup();
                    combined
                        .literal_exports
                        .retain(|name| new.literal_exports.contains(name));
                    combined
                        .declared_functions
                        .retain(|name| new.declared_functions.contains(name));
                    combined.opaque |= new.opaque;
                    combined.possible_commonjs |= new.possible_commonjs;
                    Arc::new(combined)
                });
            self.versions.insert(path.to_owned(), summary);
        } else if path.ends_with("package.json") || path.ends_with("config.json") {
            self.resolution_changed = true;
        }
    }
    pub(super) fn may_call(
        &self,
        caller: &str,
        module: &str,
        called: &str,
        file: &str,
        getter: &str,
    ) -> bool {
        if !self.resolution_changed
            && let Some(path) = self.index.resolve_for::<true>(caller, module)
            && path == file
            && called != getter
            && self
                .index
                .module_with_overrides(&path, Some(&self.versions))
                .is_some_and(|m| {
                    !m.opaque && !m.possible_commonjs && m.declared_functions.contains(called)
                })
        {
            return false;
        }
        self.may_target(caller, module, Some(called), file, getter)
    }

    pub(super) fn may_target(
        &self,
        caller: &str,
        specifier: &str,
        exported: Option<&str>,
        file: &str,
        name: &str,
    ) -> bool {
        if self.resolution_changed {
            return true;
        }
        let Some(path) = self.index.resolve_for::<true>(caller, specifier) else {
            return true;
        };
        if path == file && exported == Some(name) {
            return true;
        }
        if let Some(export) = exported
            && self
                .index
                .module_with_overrides(&path, Some(&self.versions))
                .is_some_and(|m| {
                    !m.opaque && !m.possible_commonjs && m.literal_exports.contains(export)
                })
        {
            return false;
        }
        self.index
            .reaches::<true>(&path, file, Some(&self.versions), &self.reachability)
    }
}

fn module_from_source(source: &[u8], lang: LangId) -> Option<Arc<Module>> {
    let tree = parser::parse_source(source, lang).ok()?;
    if tree.root_node().has_error() {
        return None;
    }
    let mut module = Module {
        possible_commonjs: [b"exports".as_slice(), br"\u"]
            .into_iter()
            .any(|word| memchr::memmem::find(source, word).is_some()),
        dependencies: crate::engine::imports::extract_imports(tree.root_node(), source, lang)
            .ok()?
            .into_iter()
            .map(|edge| edge.source)
            .collect(),
        opaque: source
            .windows(b"module.exports".len())
            .any(|window| window == b"module.exports")
            || source
                .windows(b"exports.".len())
                .any(|window| window == b"exports."),
        ..Module::default()
    };
    let bindings = &mut module.import_bindings;
    super::ts_const_aliases::module_imports(
        tree.root_node(),
        source,
        |specifier, local, imported, _, _| {
            let imported = imported.map(|name| name.into_owned());
            bindings.insert(local.into_owned(), (specifier.to_owned(), imported));
        },
    );
    let exports = ModuleExports::collect(tree.root_node(), source);
    let required = exports.required.into_iter();
    bindings.extend(required.map(|(local, from)| (local, (from.specifier, from.name))));
    // 名前の無い `export default (value) => value` も、シンボルの名前で指す。
    let unnamed_default = match &exports.default {
        Some(js_module_exports::Exported::Local(name)) => Some(name.clone()),
        _ => None,
    };
    module.has_default_value = exports.default.is_some() && unnamed_default.is_none();
    module.mentioned = exports.mentioned;
    module.common_js = exports.names;
    module.whole = exports.whole;
    module.spreads = exports.spreads;
    let mut cursor = tree.root_node().walk();
    for node in tree.root_node().named_children(&mut cursor) {
        match node.kind() {
            "import_statement" => collect_import(node, source, &mut module),
            "export_statement" => collect_export(node, source, &mut module),
            _ => {}
        }
    }
    module.default_local = module.default_local.or(unnamed_default);
    module.dependencies.sort_unstable();
    module.dependencies.dedup();
    Some(Arc::new(module))
}

fn is_ts(lang: LangId) -> bool {
    matches!(lang, LangId::Typescript | LangId::Tsx | LangId::Javascript)
}

fn normalize(path: &str) -> Option<String> {
    let mut parts = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => parts.push(part.to_str()?.to_owned()),
            Component::ParentDir => {
                parts.pop()?;
            }
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

fn source_specifier(node: tree_sitter::Node<'_>, source: &[u8]) -> Option<String> {
    let string = node.child_by_field_name("source")?;
    let raw = string.utf8_text(source).ok()?;
    let inner = raw.strip_prefix(['\'', '"'])?.strip_suffix(['\'', '"'])?;
    (!inner.is_empty()).then(|| inner.to_owned())
}

fn collect_import(node: tree_sitter::Node<'_>, source: &[u8], module: &mut Module) {
    let Some(specifier) = source_specifier(node, source) else {
        return;
    };
    let mut cursor = node.walk();
    for clause in node.named_children(&mut cursor) {
        if clause.kind() != "import_clause" {
            continue;
        }
        let mut cc = clause.walk();
        for group in clause.named_children(&mut cc) {
            if group.kind() != "named_imports" {
                continue;
            }
            let mut gc = group.walk();
            for binding in group.named_children(&mut gc) {
                if binding.kind() != "import_specifier" {
                    continue;
                }
                let Ok(text) = binding.utf8_text(source) else {
                    continue;
                };
                // refs searches the imported spelling; aliases require a separate name map.
                if is_plain_name(text) {
                    module
                        .imports
                        .entry(text.to_owned())
                        .or_default()
                        .push(specifier.clone());
                }
            }
        }
    }
}

fn collect_export(node: tree_sitter::Node<'_>, source: &[u8], module: &mut Module) {
    module.unproven_value_exports |= node.children(&mut node.walk()).any(|c| c.kind() == "type");
    let mut token_cursor = node.walk();
    if node
        .children(&mut token_cursor)
        .any(|child| child.kind() == "default")
    {
        let declaration = node.child_by_field_name("declaration");
        let value = node.child_by_field_name("value");
        let name = declaration
            .and_then(|declaration| declaration.child_by_field_name("name"))
            .or(value.filter(|value| value.kind() == "identifier"));
        module.default_local = name
            .and_then(|name| name.utf8_text(source).ok())
            .map(str::to_owned);
        return;
    }
    let specifier = source_specifier(node, source);
    module.dependencies.extend(specifier.iter().cloned());
    let mut cursor = node.walk();
    let clause = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == "export_clause");
    if let Some(clause) = clause {
        let mut cc = clause.walk();
        for binding in clause.named_children(&mut cc) {
            if binding.kind() != "export_specifier" {
                continue;
            }
            module.unproven_value_exports |= binding
                .children(&mut binding.walk())
                .any(|c| c.kind() == "type");
            let Some(name) = binding.child_by_field_name("name") else {
                continue;
            };
            let Ok(name) = name.utf8_text(source) else {
                continue;
            };
            let exported = binding
                .child_by_field_name("alias")
                .and_then(|alias| alias.utf8_text(source).ok())
                .unwrap_or(name);
            if !is_plain_name(name) || !is_plain_name(exported) {
                module.unproven_value_exports = true;
                continue;
            }
            if let Some(specifier) = &specifier {
                module
                    .named
                    .entry(exported.to_owned())
                    .or_default()
                    .push((specifier.clone(), name.to_owned()));
            } else {
                module
                    .local_export_bindings
                    .insert(exported.to_owned(), name.to_owned());
                module.local_exports.insert(exported.to_owned());
            }
        }
    } else if let Some(specifier) = specifier {
        let mut nc = node.walk();
        if let Some(namespace) = node
            .named_children(&mut nc)
            .find(|child| child.kind() == "namespace_export")
        {
            if let Some(alias) = namespace.named_child(0)
                && let Ok(name) = alias.utf8_text(source)
            {
                module.local_exports.insert(name.to_owned());
                module.namespaces.insert(name.to_owned(), specifier);
            }
            return;
        }
        let Ok(statement) = node.utf8_text(source) else {
            return;
        };
        let tail = statement
            .trim_start()
            .strip_prefix("export")
            .map(str::trim_start);
        let tail = tail.and_then(|tail| {
            tail.strip_prefix("type")
                .map(str::trim_start)
                .or(Some(tail))
        });
        if tail.is_some_and(|tail| {
            tail.strip_prefix('*')
                .is_some_and(|tail| tail.trim_start().starts_with("from"))
        }) {
            module.stars.push(specifier);
        } else {
            module.opaque = true;
        }
    } else if let Some(declaration) = node.child_by_field_name("declaration") {
        // Only declaration names take precedence over a star. The initializer, parameter list,
        // and function body may contain unrelated identifiers, even in the changed file.
        if matches!(
            declaration.kind(),
            "lexical_declaration" | "variable_declaration"
        ) {
            let mut dc = declaration.walk();
            for declarator in declaration.named_children(&mut dc) {
                if declarator.kind() != "variable_declarator" {
                    continue;
                }
                if let Some(pattern) = declarator.child_by_field_name("name") {
                    if pattern.kind() == "identifier"
                        && declarator.child_by_field_name("type").is_none()
                        && declarator
                            .child_by_field_name("value")
                            .is_some_and(super::object_members::type_queries::independent_literal)
                        && let Ok(name) = pattern.utf8_text(source)
                    {
                        module.literal_exports.insert(name.to_owned());
                    }
                    let _ = crate::engine::js_binding_pattern::visit_pattern_bindings(
                        pattern,
                        &mut |binding| {
                            if let Ok(name) = binding.utf8_text(source) {
                                if declaration
                                    .child_by_field_name("kind")
                                    .is_some_and(|kind| kind.kind() == "const")
                                {
                                    module.const_exports.insert(name.to_owned());
                                }
                                module.local_exports.insert(name.to_owned());
                            }
                            ControlFlow::Continue(())
                        },
                    );
                }
            }
        } else if let Some(name) = declaration.child_by_field_name("name")
            && let Ok(name) = name.utf8_text(source)
        {
            if declaration.kind() == "function_declaration" {
                module.declared_functions.insert(name.to_owned());
            }
            module.local_exports.insert(name.to_owned());
        } else {
            module.opaque = true;
        }
    } else {
        module.opaque = true;
    }
}

fn is_plain_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c == '_' || c == '$' || c.is_alphabetic())
        && chars.all(|c| c == '_' || c == '$' || c.is_alphanumeric())
}

const CONFIG_FILES: [&str; 2] = ["tsconfig.json", "jsconfig.json"];

fn read_paths(dir: &Path) -> Vec<PathRule> {
    config_source(dir).map_or_else(Vec::new, |raw| path_rules(&raw, true))
}

fn config_source(dir: &Path) -> Option<String> {
    let mut configs = CONFIG_FILES.iter().map(|config| dir.join(config));
    std::fs::read_to_string(configs.find(|config| config.is_file())?).ok()
}

/// 設定 `raw` の `paths`。`is_proof` なら、ほかの設定を読まないと意味の決まらないものを除く。
fn path_rules(raw: &str, is_proof: bool) -> Vec<PathRule> {
    let Some(json) = jsonc_to_json(raw.trim_start_matches('\u{feff}')) else {
        return Vec::new();
    };
    let Ok(config) = serde_json::from_str::<serde_json::Value>(&json) else {
        return Vec::new();
    };
    // Inherited baseUrl/paths can change the meaning of a target path. This index does not
    // resolve extends, so only standalone configs can provide positive evidence.
    if is_proof && (config.get("extends").is_some() || config.get("references").is_some()) {
        return Vec::new();
    }
    let Some(options) = config.get("compilerOptions") else {
        return Vec::new();
    };
    if options.get("rootDirs").is_some() || options.get("moduleSuffixes").is_some() {
        return Vec::new();
    }
    let base = options
        .get("baseUrl")
        .and_then(|value| value.as_str())
        .unwrap_or(".");
    if Path::new(base).is_absolute()
        || base.starts_with('/')
        || base.contains('\\')
        || base.contains(':')
    {
        return Vec::new();
    }
    let Some(paths) = options.get("paths").and_then(|value| value.as_object()) else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    for (pattern, values) in paths {
        let (prefix, suffix, exact) = match pattern.split_once('*') {
            Some((prefix, suffix)) => (prefix, suffix, false),
            None => (pattern.as_str(), "", true),
        };
        if suffix.contains('*') {
            continue;
        }
        let Some(values) = values.as_array() else {
            continue;
        };
        for value in values {
            if let Some(target) = value.as_str() {
                if Path::new(target).is_absolute()
                    || target.starts_with('/')
                    || target.contains('\\')
                    || target.contains(':')
                {
                    continue;
                }
                rules.push((
                    prefix.to_owned(),
                    suffix.to_owned(),
                    format!("{base}/{target}"),
                    exact,
                ));
            }
        }
    }
    rules
}

fn jsonc_to_json(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut quoted = false;
    while i < bytes.len() {
        let byte = bytes[i];
        if quoted {
            out.push(byte);
            if byte == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i]);
            } else if byte == b'"' {
                quoted = false;
            }
        } else if byte == b'"' {
            quoted = true;
            out.push(byte);
        } else if byte == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        } else if byte == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 == bytes.len() {
                return None;
            }
            i += 2;
            continue;
        } else {
            out.push(byte);
        }
        i += 1;
    }
    if quoted {
        return None;
    }
    let mut clean = Vec::with_capacity(out.len());
    let mut i = 0;
    let mut quoted = false;
    while i < out.len() {
        let byte = out[i];
        if byte == b'"'
            && (i == 0 || out[..i].iter().rev().take_while(|&&b| b == b'\\').count() % 2 == 0)
        {
            quoted = !quoted;
        }
        if !quoted && byte == b',' {
            let mut next = i + 1;
            while next < out.len() && out[next].is_ascii_whitespace() {
                next += 1;
            }
            if matches!(out.get(next), Some(b']' | b'}')) {
                i += 1;
                continue;
            }
        }
        clean.push(byte);
        i += 1;
    }
    String::from_utf8(clean).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_file_only_owns_its_explicit_export_names() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("real.ts"), "export const LIMIT = 1;\n").unwrap();
        std::fs::write(
            dir.path().join("barrel.ts"),
            "export * from './real';\nexport function f() { const LIMIT = 2; return LIMIT; }\nexport default function LIMIT() {}\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("destructured.ts"),
            "export * from './real';\nexport const { LIMIT } = source;\n",
        )
        .unwrap();
        let index = TsBarrelIndex {
            root: dir.path().to_path_buf(),
            files: ["real.ts", "barrel.ts", "destructured.ts"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            ..TsBarrelIndex::default()
        };
        assert_eq!(
            index.origin(
                OriginUse::Import,
                "barrel.ts",
                "LIMIT",
                "barrel.ts",
                "LIMIT",
                &mut HashSet::new()
            ),
            Origin::Other
        );
        assert_eq!(
            index.origin(
                OriginUse::Import,
                "destructured.ts",
                "LIMIT",
                "real.ts",
                "LIMIT",
                &mut HashSet::new()
            ),
            Origin::Other
        );
    }

    #[test]
    fn path_alias_proof_requires_a_local_relative_config() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("tsconfig.json"),
            r#"{"references":[{"path":"./app"}],"compilerOptions":{"paths":{"@/*":["src/*"]}}}"#,
        )
        .unwrap();
        assert!(read_paths(dir.path()).is_empty());
        std::fs::write(
            dir.path().join("tsconfig.json"),
            r#"{"compilerOptions":{"paths":{"@/*":["/outside/*"]}}}"#,
        )
        .unwrap();
        assert!(read_paths(dir.path()).is_empty());
    }
}
