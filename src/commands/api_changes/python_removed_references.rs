//! 識別子としては現れない Python の名前参照を、モジュール関数の削除判定に足す。

use std::cell::OnceCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use tree_sitter::Node;
use unicode_normalization::UnicodeNormalization;

use super::ApiSymbolCandidate;
use super::python_contract::{collect_binding_counts, collect_typing_names, subscript_parts};
use super::removed_attribution::path_lang;
use crate::engine::impact::{PythonImportRoots, PythonNamespaceCache, is_python_standard_library};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::engine::{bounded_read, parser, refs, symbols::python_module_export_policy};
use crate::language::LangId;
use crate::models::review::{NameLookupKind, NameLookupSite, NameLookups};
use crate::models::truncation::TruncationInfo;

mod lookup_name;
mod module_values;
mod receivers;

use lookup_name::{LookupName, UNKNOWN};
use module_values::{Exposure, ModuleNames, ModuleValues};
use receivers::ReceiverBindings;

const MAX_SOURCE: u64 = 2 * 1024 * 1024;
const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// 出力に載せる位置の数。どの関数も指しうる位置がこれだけ集まれば、残りのファイルを調べても判定は
/// 変わらないので走査を終える。
const MAX_SITES: usize = 5;

/// `patch` の対象を文字列で指すライブラリ (`mock`・`pytest_mock`・`asynctest`・`fudge`・`dingus`) と、
/// それを再公開しうるテスト用のモジュールの、名前に含まれる綴り。
const MOCK_LIBRARIES: [&str; 4] = ["mock", "test", "fudge", "dingus"];

/// 名前で引く式を調べるのに要る、差分の情報。
pub(crate) struct PythonRemovals {
    /// 直接の利用が改名に追随したモジュール関数。
    pub(crate) renames: Vec<ApiSymbolCandidate>,
    /// 差分で消した・移した Python のファイルの、変更前のパス。
    pub(crate) gone_files: Vec<PathBuf>,
}

/// 名前で引く式を理由に残した関数の (ファイル, 名前) ごとの、その位置。
pub(crate) type RemovedNameLookups = HashMap<(String, String), NameLookups>;

pub(super) fn module_function(candidate: &ApiSymbolCandidate) -> bool {
    candidate.kind == "function"
        && !candidate.name.contains('.')
        && path_lang(&candidate.file) == Some(LangId::Python)
}

pub(super) fn retain_referenced(
    dir: &str,
    gitlinks: &[PathBuf],
    removed: &mut Vec<ApiSymbolCandidate>,
    dead: &mut Vec<ApiSymbolCandidate>,
    PythonRemovals {
        renames,
        gone_files,
    }: PythonRemovals,
    notices: &mut Vec<TruncationInfo>,
) -> RemovedNameLookups {
    let mut uses = Uses::default();
    for c in dead.iter().filter(|c| module_function(c)).chain(&renames) {
        let file = Path::new(&c.file).with_extension("");
        let path = crate::git_support::normalize_workspace_separators(&file.to_string_lossy());
        let module = path
            .strip_suffix("/__init__")
            .unwrap_or(&path)
            .replace('/', ".");
        uses.wanted
            .entry(c.name.nfkc().collect())
            .or_default()
            .push((c.file.clone(), module));
    }
    let mut lookups = RemovedNameLookups::new();
    if uses.wanted.is_empty() {
        return lookups;
    }
    let scanned = uses.scan(Path::new(dir), gitlinks, gone_files);
    let unverified = scanned.is_err();
    notices.extend(scanned.err());
    let mut may_refer = |c: &ApiSymbolCandidate| {
        let found = uses.lookups(c);
        let referenced = unverified || found.is_some();
        if let Some(found) = found {
            lookups.insert((c.file.clone(), c.name.clone()), found);
        }
        referenced
    };
    let (live, unused) = std::mem::take(dead)
        .into_iter()
        .partition(|c| module_function(c) && may_refer(c));
    removed.extend(live);
    removed.extend(renames.into_iter().filter(|c| may_refer(c)));
    *dead = unused;
    lookups
}

/// 名前で引く式の位置 (ファイルと 0 始まりの行)。
type Site = (String, usize);

fn site(file: &str, line: usize) -> Site {
    (file.to_owned(), line)
}

/// 消した関数を指しうる、名前で引く式。
#[derive(Default)]
struct Names {
    /// 文字列リテラルの名前ごとの位置。
    literal: HashMap<String, BTreeSet<Site>>,
    /// 一部だけが決まっている名前 ([`LookupName::Partial`]) ごとの位置。
    partial: HashMap<String, BTreeSet<Site>>,
    /// 名前が実行時に決まり、どの関数も指しうる位置。
    dynamic: BTreeSet<Site>,
}

/// 名前で引く式が届く関数の範囲。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach<'a> {
    Any,
    /// そのファイルの関数だけ。
    File(&'a str),
    /// `self`・`cls` の属性。関数が名前を書かずに入りうるときだけ、どのファイルの関数にも届く。
    Instance,
    /// このファイルの `sys.modules[__name__]` の属性。消した関数を取り込んでいたかもしれないとき
    /// だけ、ほかのファイルの関数にも届く。
    OwnModule(&'a Path),
}

#[derive(Default)]
struct Uses {
    // 関数の名前ごとの削除元ファイルと、パスから得た完全なモジュール名。
    wanted: HashMap<String, Vec<(String, String)>>,
    any: Names,
    /// 削除元のファイルごとの、そのファイルの関数だけを指しうるもの。
    local: HashMap<String, Names>,
    /// [`Reach::Instance`] の式。関数ごとに、削除元のファイルの `exposures` で数えるかを決める。
    instance: Names,
    /// [`Reach::OwnModule`] の式を、ファイルごとに持つ。数えるかは `instance` と同じように決める。
    own_module: HashMap<PathBuf, Names>,
    modules: ModuleValues,
    /// 削除元のファイルごとの、名前を書かずに関数を入れうる属性。走査を途中で止めたときは、残りの
    /// ファイルにある理由を含まない。関数は別の理由で残るので、確かでない位置を載せないだけになる。
    exposures: HashMap<String, Exposure>,
    /// import したモジュールの完全な名前と、そこから引いた名前ごとの位置。
    module_reads: HashMap<String, HashMap<String, BTreeSet<Site>>>,
    declarations: HashMap<String, HashSet<String>>,
    /// 途中で止めずに、全てのファイルを調べた。
    complete: bool,
}

fn failed(path: &str, reason: &str) -> TruncationInfo {
    TruncationInfo::source_analysis_failed(
        path,
        format!("Python string references for removed functions could not be verified: {reason}"),
    )
}

impl Uses {
    fn scan(
        &mut self,
        root: &Path,
        gitlinks: &[PathBuf],
        gone_files: Vec<PathBuf>,
    ) -> Result<(), TruncationInfo> {
        let root = root
            .canonicalize()
            .map_err(|_| failed(".", "workspace unavailable"))?;
        let inventory =
            refs::collect_files_scan(&root, None, refs::FileScanOptions::DEAD_CODE_REFERENCES)
                .map_err(|_| failed(".", "file inventory unavailable"))?;
        if inventory.unreadable_candidates != 0 {
            return Err(failed(
                ".",
                "could not determine the language of an unreadable file",
            ));
        }
        let mut files = inventory.files;
        // 隠しディレクトリ等にある、diff で明示された削除元ファイルも調べる。
        let mut extra = self
            .wanted
            .values()
            .flatten()
            .map(|(file, _)| PathBuf::from(file))
            .collect::<Vec<_>>();
        extra.sort_unstable();
        extra.dedup();
        refs::merge_extra_files(&mut files, &root, &extra);
        files.sort_unstable();
        extra.extend(gone_files);
        let workspace = Workspace {
            root,
            files,
            namespaces: PythonNamespaceCache::with_changed_files(
                extra.iter().filter_map(|path| path.to_str()),
            ),
            old_files: extra,
            module_symbols: OnceCell::new(),
        };
        let scanned = self.scan_files(&workspace, gitlinks);
        self.attribute_module_reads(&workspace.root);
        for (file, _) in self.wanted.values().flatten() {
            if !self.exposures.contains_key(file) {
                let exposure = self.modules.exposure(&workspace.root, Path::new(file));
                self.exposures.insert(file.clone(), exposure);
            }
        }
        scanned
    }

    fn scan_files(
        &mut self,
        workspace: &Workspace,
        gitlinks: &[PathBuf],
    ) -> Result<(), TruncationInfo> {
        let mut remaining = MAX_BYTES;
        for path in &workspace.files {
            let relative = path
                .strip_prefix(&workspace.root)
                .map_err(|_| failed(".", "file outside workspace"))?;
            if gitlinks.iter().any(|link| relative.starts_with(link)) {
                continue;
            }
            let language = refs::detect_source_lang(path);
            if language.is_some_and(|language| language != LangId::Python) {
                continue;
            }
            if self.any.dynamic.len() >= MAX_SITES {
                return Ok(());
            }
            if language.is_none() {
                return Err(failed(".", "file language unavailable"));
            }
            let file = crate::git_support::normalize_workspace_separators(
                relative
                    .to_str()
                    .ok_or_else(|| failed(".", "non-UTF-8 path"))?,
            );
            let source = bounded_read::read_utf8_file_limited(path, MAX_SOURCE.min(remaining))
                .ok_or_else(|| {
                    failed(
                        &file,
                        "source unreadable or exceeds the 2 MiB file or 64 MiB scan limit",
                    )
                })?;
            remaining -= source.len() as u64;
            let tree = parser::parse_source(source.as_bytes(), LangId::Python)
                .map_err(|_| failed(&file, "parse failed"))?;
            if tree.root_node().has_error() {
                return Err(failed(&file, "parse errors"));
            }
            self.scan_module(workspace, path, &file, tree.root_node(), source.as_bytes())
                .map_err(|reason| failed(&file, reason))?;
        }
        self.complete = true;
        Ok(())
    }

    /// import したモジュールからの読み取りのうち、別モジュールが同名関数を直接定義し、import 先を確定
    /// できたものだけを、そのモジュールに帰属させる。
    fn attribute_module_reads(&mut self, root: &Path) {
        for (module, names) in std::mem::take(&mut self.module_reads) {
            let owner = root
                .to_str()
                .and_then(|dir| super::python_module_path::resolve(dir, &module));
            for (name, sites) in names {
                let proven = owner.as_deref().filter(|file| {
                    self.declarations
                        .get(*file)
                        .is_some_and(|defs| defs.contains(&name))
                });
                // 走査を途中で止めたときは、まだ読んでいない同名の定義への読み取りかもしれない。
                // 関数は別の理由で残るので、確かでない位置は載せない。
                let unread = !self.complete
                    && proven.is_none()
                    && owner.as_ref().is_some_and(|owner| {
                        self.wanted[&name].iter().all(|(file, _)| file != owner)
                    });
                if unread {
                    continue;
                }
                self.names(proven.map_or(Reach::Any, Reach::File))
                    .literal
                    .entry(name)
                    .or_default()
                    .extend(sites);
            }
        }
    }

    /// `candidate` を指しうる、名前で引く式。見つけていなければ `None`。
    fn lookups(&self, candidate: &ApiSymbolCandidate) -> Option<NameLookups> {
        let name = candidate.name.nfkc().collect::<String>();
        let mut literal = BTreeSet::new();
        let mut dynamic = BTreeSet::new();
        let exposure = self.exposures.get(&candidate.file);
        let instance = exposure.filter(|exposure| exposure.instances);
        let own_modules = self.own_module.iter().filter_map(|(path, names)| {
            exposure
                .is_some_and(|exposure| exposure.reaches_module(path))
                .then_some(names)
        });
        for names in [
            Some(&self.any),
            self.local.get(&candidate.file),
            instance.map(|_| &self.instance),
        ]
        .into_iter()
        .flatten()
        .chain(own_modules)
        {
            literal.extend(names.literal.get(&name).into_iter().flatten());
            dynamic.extend(&names.dynamic);
            for (partial, sites) in &names.partial {
                if lookup_name::may_equal(partial, &name) {
                    dynamic.extend(sites);
                }
            }
        }
        let observed = literal.len() + dynamic.len();
        if observed == 0 {
            return None;
        }
        let kinds = [
            (NameLookupKind::Literal, literal),
            (NameLookupKind::Dynamic, dynamic),
        ];
        let sites: Vec<_> = kinds
            .into_iter()
            .flat_map(|(kind, sites)| {
                sites.into_iter().map(move |(file, line)| NameLookupSite {
                    file: file.clone(),
                    line: *line,
                    kind,
                })
            })
            .take(MAX_SITES)
            .collect();
        Some(NameLookups {
            observed,
            complete: self.complete,
            omitted: observed - sites.len(),
            sites,
        })
    }

    fn scan_module(
        &mut self,
        workspace: &Workspace,
        path: &Path,
        file: &str,
        root: Node<'_>,
        source: &[u8],
    ) -> Result<(), &'static str> {
        let mut defs = HashSet::new();
        let mut cursor = root.walk();
        let plain_module = root
            .named_children(&mut cursor)
            .all(|stmt| match stmt.kind() {
                "function_definition" => {
                    if let Some(name) = field_text(stmt, "name", source)
                        && self.wanted.contains_key(name)
                    {
                        defs.insert(name.to_owned());
                    }
                    true
                }
                "pass_statement" | "comment" => true,
                _ => false,
            });
        if plain_module && !defs.is_empty() {
            self.declarations.insert(file.to_owned(), defs);
        }
        let mut aliases: HashMap<&str, HashSet<Operation>> = HashMap::new();
        // 変数に入れた、名前空間の辞書を表しうる式。import を読み終えてから、辞書かどうかを決める。
        let mut stored = Vec::new();
        let mut bound_modules = ModuleNames::new(path);
        let mut wildcard_import = false;
        let mut dunder_all_line = None;
        let mut replaces_modules = false;
        let mut changes_search_path = false;
        let mut check_typing_bindings = memchr::memmem::find(source, b"typing").is_some();
        let checked = walk_preorder(root, Children::Named, |node, depth| {
            // 束縛数の補助解析は左辺や呼び出し先を再走査する。深く重なるときだけ
            // Literal / Annotated の除外を見送り、文字列参照の走査は最後まで続ける。
            if check_typing_bindings && depth > 192 && node.named_child_count() > 0 {
                let repeated_subtree = match node.kind() {
                    "case_pattern" => Some(node),
                    "call" => node.child_by_field_name("function"),
                    _ => node.child_by_field_name("left"),
                };
                if repeated_subtree.is_some_and(|n| n.named_child_count() > 0) {
                    check_typing_bindings = false;
                }
            }
            if node.kind() == "identifier"
                && let Ok(name) = node.utf8_text(source)
            {
                match name {
                    "__all__" => {
                        dunder_all_line.get_or_insert(node.start_position().row);
                    }
                    "modules"
                    | "meta_path"
                    | "path_hooks"
                    | "path_importer_cache"
                    | "__builtins__" => replaces_modules = true,
                    "sys" | "chdir" | "fchdir" | "import_module" => changes_search_path = true,
                    _ if !name.is_ascii() && !unicode_normalization::is_nfkc(name) => {
                        return ControlFlow::Break(
                            "identifier requires normalization for name lookup",
                        );
                    }
                    _ => {}
                }
            }
            wildcard_import |= node.kind() == "wildcard_import";
            if matches!(node.kind(), "import_statement" | "import_from_statement") {
                self.modules.import(node, source, &mut bound_modules);
            }
            if node.kind() == "aliased_import"
                && let Some(name) = field_text(node, "name", source)
                && let Some(op) = Operation::named(name.rsplit('.').next().unwrap_or(name))
                && let Some(alias) = field_text(node, "alias", source)
            {
                aliases.entry(alias).or_default().insert(op);
            }
            stored.extend(stored_value(node, source));
            ControlFlow::Continue(Walk::Descend)
        });
        if let ControlFlow::Break(reason) = checked {
            return Err(reason);
        }
        // `import *` のあるファイルの名前空間には、ほかのファイルの関数も入りうる。
        let own = if wildcard_import {
            Reach::Any
        } else {
            Reach::File(file)
        };
        let caller = Caller {
            file,
            path,
            source,
            workspace,
            root,
            own,
            import_roots: PythonImportRoots::new(&workspace.root, path, &workspace.namespaces),
            imports: stable_module_imports(root, source),
            bindings: OnceCell::new(),
            replaces_modules,
            changes_search_path,
        };
        let mut tables = Tables {
            aliases,
            variables: HashMap::new(),
        };
        for (name, value) in stored {
            tables.store(name, value, &caller, &bound_modules);
        }
        let metadata = if check_typing_bindings {
            typing_metadata(root, source)
        } else {
            HashMap::new()
        };
        let exports = python_module_export_policy(root, source);
        if let Some(line) = dunder_all_line {
            let at = &site(file, line);
            if exports.all_is_indeterminate() {
                self.record_lookup(own, &LookupName::Any, at);
            }
            for name in exports.static_names() {
                self.record(own, name, at);
            }
        }
        let mut annotation_end = 0;
        let mut metadata_args = HashSet::new();
        let mut metadata_end = 0;
        let mut ancestors: Vec<Node<'_>> = Vec::new();
        // 名前で引く式の受け手。モジュールを引いても、値として渡したことにはならない。
        let mut lookup_receivers = HashSet::new();
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
            ancestors.truncate(depth);
            if metadata_args.remove(&node.id()) {
                metadata_end = metadata_end.max(node.end_byte());
            }
            if !metadata.is_empty()
                && node.start_byte() < annotation_end
                && node.start_byte() >= metadata_end
                && matches!(node.kind(), "generic_type" | "subscript")
                && let Some((base, args)) = subscript_parts(node, source)
                && let Some(&skip) = metadata.get(&base)
            {
                metadata_args.extend(args.into_iter().skip(skip).map(|n| n.id()));
            }
            match node.kind() {
                "type" => annotation_end = annotation_end.max(node.end_byte()),
                "string" | "concatenated_string"
                    if node.start_byte() < annotation_end && node.start_byte() >= metadata_end =>
                {
                    self.observe(&caller, node, Form::Annotation);
                    return ControlFlow::Continue(Walk::Skip);
                }
                "call" => {
                    if let Some(function) = node.child_by_field_name("function")
                        && let Some(name) = leaf_name(function, source)
                        && let Some(args) = node.child_by_field_name("arguments")
                    {
                        let patches_object = name == "object"
                            && function
                                .child_by_field_name("object")
                                .and_then(|n| leaf_name(n, source))
                                .is_some_and(|n| {
                                    tables.operations(n).any(|op| op == Operation::Patch)
                                });
                        for op in tables
                            .operations(name)
                            .chain(patches_object.then_some(Operation::Attribute))
                        {
                            if matches!(op, Operation::Attribute | Operation::SetDelete) {
                                lookup_receivers.extend(receiver_id(first_argument(args)));
                            }
                            self.call(&caller, op, function, args);
                        }
                        if matches!(name, "get" | "pop" | "setdefault" | "__getitem__")
                            && let Some(table) = ungroup(function).child_by_field_name("object")
                            && let Some(key) = first_argument(args)
                        {
                            self.read(&caller, &tables, table, key, &mut lookup_receivers);
                        }
                        if runs_code(function, source) {
                            self.run(&caller, &tables, args);
                        }
                    }
                }
                "subscript" => {
                    if let (Some(value), Some(key)) = (
                        node.child_by_field_name("value"),
                        node.child_by_field_name("subscript"),
                    ) {
                        self.read(&caller, &tables, value, key, &mut lookup_receivers);
                    }
                }
                _ => {}
            }
            self.modules
                .visit(node, &ancestors, &bound_modules, &lookup_receivers, source);
            ancestors.push(node);
            ControlFlow::Continue(Walk::Descend)
        });
        Ok(())
    }

    fn names(&mut self, reach: Reach<'_>) -> &mut Names {
        match reach {
            Reach::Any => &mut self.any,
            Reach::File(file) => self.local.entry(file.to_owned()).or_default(),
            Reach::Instance => &mut self.instance,
            Reach::OwnModule(path) => self.own_module.entry(path.to_owned()).or_default(),
        }
    }

    /// 文字列リテラルの `name` で引く式を数える。
    fn record(&mut self, reach: Reach<'_>, name: &str, at: &Site) {
        if self.wanted.contains_key(name) {
            self.names(reach)
                .literal
                .entry(name.to_owned())
                .or_default()
                .insert(at.clone());
        }
    }

    /// `name` が、消した関数のどれかの名前になりうるか。
    fn may_name_removed(&self, name: &LookupName) -> bool {
        match name {
            LookupName::Literal(name) => self.wanted.contains_key(name),
            LookupName::Partial(partial) => self
                .wanted
                .keys()
                .any(|name| lookup_name::may_equal(partial, name)),
            LookupName::Any => true,
        }
    }

    /// `name` で引く式を、名前がどこまで決まっているかに応じて数える。
    fn record_lookup(&mut self, reach: Reach<'_>, name: &LookupName, at: &Site) {
        if !self.may_name_removed(name) {
            return;
        }
        match name {
            LookupName::Literal(name) => self.record(reach, name, at),
            LookupName::Partial(partial) => {
                let partial = partial.clone();
                let sites = self.names(reach).partial.entry(partial).or_default();
                sites.insert(at.clone());
            }
            LookupName::Any => {
                self.names(reach).dynamic.insert(at.clone());
            }
        }
    }

    /// `pkg.module.name` の形の `target` が指す関数を数える。
    fn record_path(&mut self, target: &str, at: &Site) {
        for (pos, _) in target.match_indices('.') {
            let qualifier = &target[..pos];
            let name = target[pos + 1..].split('.').next().unwrap_or_default();
            for (path, module) in self.wanted.get(name).into_iter().flatten() {
                if module_matches(module, qualifier) {
                    self.local
                        .entry(path.clone())
                        .or_default()
                        .literal
                        .entry(name.to_owned())
                        .or_default()
                        .insert(at.clone());
                }
            }
        }
    }

    /// 名前空間の辞書 `table` から `key` で引く式を数える。
    fn read(
        &mut self,
        caller: &Caller<'_>,
        tables: &Tables<'_>,
        table: Node<'_>,
        key: Node<'_>,
        lookup_receivers: &mut HashSet<usize>,
    ) {
        let table = ungroup(table);
        for (_, owner) in tables.resolve(table, caller) {
            lookup_receivers.insert(table.id());
            lookup_receivers.extend(receiver_id(owner));
        }
        for form in tables.forms(table, caller) {
            self.observe(caller, key, form);
        }
    }

    /// `eval`・`exec` で実行するコードが呼びうる関数を数える。名前空間を渡さなければ、呼び出したファイルの
    /// 名前を使う。渡した名前空間が `globals()` などの辞書でなければ、関数を入れる式の側で数える。
    fn run(&mut self, caller: &Caller<'_>, tables: &Tables<'_>, args: Node<'_>) {
        let mut cursor = args.walk();
        let mut values = args.named_children(&mut cursor).filter(|n| !n.is_extra());
        let Some(code) = values.next().map(ungroup) else {
            return;
        };
        let namespace = values.find_map(|arg| match arg.kind() {
            "keyword_argument" => (field_text(arg, "name", caller.source) == Some("globals"))
                .then(|| arg.child_by_field_name("value"))
                .flatten(),
            _ => Some(arg),
        });
        let forms = namespace.map_or_else(
            || vec![Form::Name(caller.own)],
            |namespace| tables.forms(namespace, caller),
        );
        let is_written = matches!(LookupName::of(code, caller.source), LookupName::Literal(_));
        for form in forms {
            if is_written {
                self.observe(caller, code, Form::Annotation);
            } else {
                let at = &site(caller.file, code.start_position().row);
                self.observe_name(caller, &LookupName::Any, at, form);
            }
        }
    }

    /// `expr` の値を名前にして引く式を数える。
    fn observe(&mut self, caller: &Caller<'_>, expr: Node<'_>, form: Form<'_>) {
        let expr = ungroup(expr);
        let at = &site(caller.file, expr.start_position().row);
        self.observe_name(caller, &LookupName::of(expr, caller.source), at, form);
    }

    fn observe_name(&mut self, caller: &Caller<'_>, name: &LookupName, at: &Site, form: Form<'_>) {
        match (form, name) {
            (Form::Name(reach), _) => self.record_lookup(reach, name, at),
            (Form::Member(Receiver::Module(module)), _) => {
                if !self.may_name_removed(name) || caller.proves_external(module) {
                    return;
                }
                let LookupName::Literal(name) = name else {
                    return self.record_lookup(Reach::Any, name, at);
                };
                self.module_reads
                    .entry(module.to_owned())
                    .or_default()
                    .entry(name.clone())
                    .or_default()
                    .insert(at.clone());
            }
            (Form::Member(Receiver::OwnModule), _) => {
                self.record_lookup(caller.own, name, at);
                self.record_lookup(Reach::OwnModule(caller.path), name, at);
            }
            (Form::Member(Receiver::Instance), _) => {
                self.record_lookup(Reach::Instance, name, at);
            }
            (Form::Member(Receiver::Unknown), _) => self.record_lookup(Reach::Any, name, at),
            (Form::Path, LookupName::Literal(target)) => self.record_path(target, at),
            (Form::Path, LookupName::Partial(target))
                if !caller.workspace.may_be_dotted_name(target) => {}
            (Form::Attributes, LookupName::Literal(path)) => {
                for name in path.split('.') {
                    self.record(Reach::Any, name, at);
                }
            }
            (Form::Annotation, LookupName::Literal(text)) => {
                let normalized = text.nfkc().collect::<String>();
                for name in normalized.split(|c: char| {
                    c.is_whitespace() || (c.is_ascii() && !c.is_ascii_alphanumeric() && c != '_')
                }) {
                    self.record(Reach::Any, name, at);
                }
            }
            // 分からない部分は点や空白も含みうるので、どの関数も指しうる。
            (Form::Path | Form::Attributes | Form::Annotation, _) => {
                self.record_lookup(Reach::Any, &LookupName::Any, at);
            }
        }
    }

    fn call(&mut self, caller: &Caller<'_>, op: Operation, function: Node<'_>, args: Node<'_>) {
        if matches!(op, Operation::Globals | Operation::Vars)
            || (op == Operation::Patch && caller.calls_unrelated_module(function))
        {
            return;
        }
        let source = caller.source;
        let mut cursor = args.walk();
        let mut position = 0;
        let mut dotted_target = false;
        for arg in args.named_children(&mut cursor).filter(|n| !n.is_extra()) {
            let keyword = (arg.kind() == "keyword_argument")
                .then(|| field_text(arg, "name", source))
                .flatten();
            let value = arg
                .child_by_field_name("value")
                .filter(|_| keyword.is_some())
                .unwrap_or(arg);
            let positional = keyword.is_none();
            let form = match op {
                Operation::Patch if (positional && position == 0) || keyword == Some("target") => {
                    Some(Form::Path)
                }
                Operation::SetDelete
                    if function.kind() == "attribute"
                        && position == 0
                        && (positional || keyword == Some("target"))
                        && is_text(value, source) =>
                {
                    dotted_target = true;
                    Some(Form::Path)
                }
                Operation::Attribute | Operation::SetDelete
                    if !dotted_target
                        && ((positional && position == 1)
                            || keyword == Some("name")
                            || (keyword == Some("attribute")
                                && leaf_name(function, source) == Some("object"))
                            || arg.kind() == "list_splat"
                            || arg.kind() == "dictionary_splat") =>
                {
                    Some(Form::Member(caller.receiver(first_argument(args))))
                }
                Operation::MethodCaller if positional && position == 0 => {
                    Some(Form::Name(Reach::Any))
                }
                Operation::AttrGetter if positional => Some(Form::Attributes),
                _ => None,
            };
            if let Some(form) = form {
                self.observe(caller, value, form);
            }
            position += usize::from(positional);
        }
    }
}

/// 走査するファイルと、import の先が workspace の中にありうるかを確かめるための情報。
struct Workspace {
    root: PathBuf,
    files: Vec<PathBuf>,
    /// 消した関数があったファイルと、差分で消した・移した Python のファイルの、変更前の相対パス。
    /// いまは無いファイルも、変更前には import できた。
    old_files: Vec<PathBuf>,
    namespaces: PythonNamespaceCache,
    /// Python のファイルとフォルダの名前に使われている文字。
    module_symbols: OnceCell<HashSet<char>>,
}

impl Workspace {
    /// workspace のどこかに、`name` のモジュールかパッケージがありうるか。`sys.path` は別のフォルダの
    /// 設定 (`conftest.py`・`PYTHONPATH` など) でも変わるので、置き場によらず名前だけで確かめる。
    fn may_define_module(&self, name: &str) -> bool {
        self.namespaces.may_define_module(&self.root, name)
    }

    /// 一部が決まっている `mock.patch` の対象が、`pkg.module.name` の形になりうるか。`:` は
    /// `pkg:module.name` と書ける。識別子に使えない文字は、その文字を名前に含むモジュール
    /// (`my-tool.py` など) を指すときだけ現れるので、`/` を含む URL は対象にならない。
    fn may_be_dotted_name(&self, partial: &str) -> bool {
        partial.chars().all(|c| {
            c == UNKNOWN
                || !c.is_ascii()
                || c.is_ascii_alphanumeric()
                || matches!(c, '_' | '.' | ':')
                || self.module_symbols().contains(&c)
        })
    }

    fn module_symbols(&self) -> &HashSet<char> {
        self.module_symbols.get_or_init(|| {
            self.files
                .iter()
                .filter_map(|path| path.strip_prefix(&self.root).ok())
                .chain(self.old_files.iter().map(PathBuf::as_path))
                .filter(|file| file.to_str().and_then(path_lang) == Some(LangId::Python))
                .flat_map(|file| file.parent().into_iter().flatten().chain(file.file_stem()))
                .flat_map(|name| name.to_string_lossy().chars().collect::<Vec<_>>())
                .collect()
        })
    }

    /// 変更前には、`caller` の import が探す場所に `name` のモジュールかパッケージがあったか。
    fn had_visible_module(&self, name: &str, caller: &str) -> bool {
        self.old_files.iter().any(|file| {
            file.with_extension("").ancestors().any(|module| {
                module
                    .file_name()
                    .is_some_and(|found| found.eq_ignore_ascii_case(name))
                    && module.parent().is_some_and(|dir| {
                        dir == Path::new("src") || Path::new(caller).starts_with(dir)
                    })
            })
        })
    }
}

/// 名前で引く式を調べているファイル。
struct Caller<'a> {
    file: &'a str,
    path: &'a Path,
    source: &'a [u8],
    workspace: &'a Workspace,
    root: Node<'a>,
    /// ファイル自身の名前空間から引く式が届く範囲。
    own: Reach<'a>,
    import_roots: PythonImportRoots<'a>,
    imports: HashMap<&'a str, &'a str>,
    bindings: OnceCell<ReceiverBindings>,
    /// `sys.modules` や import hook で、import の結果を差し替えうる。
    replaces_modules: bool,
    /// `sys.path` や作業ディレクトリで、import の探索先を変えうる。
    changes_search_path: bool,
}

/// 名前で引く式の受け手。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Receiver<'a> {
    /// import したモジュールの完全な名前。
    Module(&'a str),
    /// `sys.modules[__name__]`。
    OwnModule,
    /// メソッドの `self` か `cls`。
    Instance,
    Unknown,
}

impl<'a> Caller<'a> {
    fn receiver(&self, receiver: Option<Node<'_>>) -> Receiver<'a> {
        let Some(receiver) = receiver.map(ungroup) else {
            return Receiver::Unknown;
        };
        if let Some(module) = self.imported_module(receiver) {
            Receiver::Module(module)
        } else if receiver.kind() == "identifier" && self.bindings().is_instance(receiver) {
            Receiver::Instance
        } else if self.is_own_module(receiver) {
            Receiver::OwnModule
        } else {
            Receiver::Unknown
        }
    }

    /// `node` が、束縛し直さない import の束縛なら、そのモジュールの完全な名前。
    fn imported_module(&self, node: Node<'_>) -> Option<&'a str> {
        (node.kind() == "identifier")
            .then(|| self.imports.get(node.utf8_text(self.source).ok()?).copied())
            .flatten()
    }

    /// `node` が、このファイルのモジュールを指す `sys.modules[__name__]` か。
    fn is_own_module(&self, node: Node<'_>) -> bool {
        let field = |node: Node<'_>, name| field_text(node, name, self.source);
        node.kind() == "subscript"
            && field(node, "subscript") == Some("__name__")
            && node.child_by_field_name("value").is_some_and(|table| {
                let table = ungroup(table);
                field(table, "attribute") == Some("modules")
                    && table
                        .child_by_field_name("object")
                        .and_then(|sys| self.imported_module(ungroup(sys)))
                        == Some("sys")
            })
            && !self.bindings().rebinds_module_name
    }

    fn bindings(&self) -> &ReceiverBindings {
        self.bindings
            .get_or_init(|| ReceiverBindings::collect(self.root, self.source))
    }

    /// `requests.patch(url)` のように、`mock.patch` ではないと分かるモジュールの関数か。
    fn calls_unrelated_module(&self, function: Node<'_>) -> bool {
        let module = ungroup(function)
            .child_by_field_name("object")
            .and_then(|object| self.imported_module(ungroup(object)));
        module.is_some_and(|module| {
            let module = module.to_ascii_lowercase();
            let package = module.split('.').next().unwrap_or_default();
            !self.replaces_modules
                && !MOCK_LIBRARIES.iter().any(|name| module.contains(name))
                && !self.workspace.may_define_module(package)
        })
    }

    /// `module` が workspace の外のモジュールで、消した関数を持ちえないと証明できるか。
    fn proves_external(&self, module: &str) -> bool {
        let name = module.split('.').next().unwrap_or(module);
        // `__main__` は実行したファイルで、`builtins` には利用者が関数を足しうる。
        if name.starts_with('_') || name == "builtins" {
            return false;
        }
        let is_standard = is_python_standard_library(name);
        if self.replaces_modules || (self.changes_search_path && !is_standard) {
            return false;
        }
        self.import_roots.proves_external(module, None)
            && if is_standard {
                !self.workspace.had_visible_module(name, self.file)
            } else {
                !self.workspace.may_define_module(name)
            }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Operation {
    Globals,
    Vars,
    Attribute,
    SetDelete,
    MethodCaller,
    AttrGetter,
    Patch,
}

impl Operation {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "globals" => Self::Globals,
            "vars" => Self::Vars,
            "getattr" | "hasattr" => Self::Attribute,
            "setattr" | "delattr" => Self::SetDelete,
            "methodcaller" => Self::MethodCaller,
            "attrgetter" => Self::AttrGetter,
            "patch" => Self::Patch,
            _ => return None,
        })
    }
}

/// 走査中のファイルで、名前空間の辞書 (`globals()`・`vars(x)`・`x.__dict__`) を表す式を見分けるための情報。
struct Tables<'a> {
    /// import で付けた別名が指しうる操作。
    aliases: HashMap<&'a str, HashSet<Operation>>,
    /// 辞書を入れた変数 (`names = globals()`) から引く名前の届く範囲。スコープは区別しない。
    variables: HashMap<&'a str, Vec<Form<'a>>>,
}

impl<'a> Tables<'a> {
    fn operations(&self, name: &str) -> impl Iterator<Item = Operation> + '_ {
        Operation::named(name)
            .into_iter()
            .chain(self.aliases.get(name).into_iter().flatten().copied())
    }

    /// `name = value` の `value` が、モジュールの名前空間の辞書なら覚える。`args = vars(parser.parse_args())` の
    /// ように、モジュールとは分からないものの辞書は除く。
    fn store(
        &mut self,
        name: &'a str,
        value: Node<'_>,
        caller: &Caller<'a>,
        modules: &ModuleNames<'_>,
    ) {
        for (form, owner) in self.resolve(value, caller) {
            let is_unknown = matches!(form, Form::Member(Receiver::Unknown))
                && owner
                    .map(ungroup)
                    .is_some_and(|owner| !modules.binds(owner, caller.source));
            if !is_unknown {
                let forms = self.variables.entry(name).or_default();
                if !forms.contains(&form) {
                    forms.push(form);
                }
            }
        }
    }

    /// 辞書 `table` から引く名前の届く範囲。
    fn forms(&self, table: Node<'_>, caller: &Caller<'a>) -> Vec<Form<'a>> {
        let resolved = self.resolve(table, caller).into_iter();
        resolved.map(|(form, _)| form).collect()
    }

    /// 辞書 `table` から引く名前の届く範囲と、`table` に書いた `vars(x)`・`x.__dict__` の `x`。
    /// `dict(globals())` のように写した辞書は、元の辞書と同じに扱う。
    fn resolve<'tree>(
        &self,
        table: Node<'tree>,
        caller: &Caller<'a>,
    ) -> Vec<(Form<'a>, Option<Node<'tree>>)> {
        let source = caller.source;
        let member = |owner| (Form::Member(caller.receiver(owner)), owner);
        let mut found = Vec::new();
        let mut pending = vec![table];
        while let Some(table) = pending.pop().map(ungroup) {
            match table.kind() {
                "identifier" => {
                    let name = table.utf8_text(source).unwrap_or_default();
                    let forms = self.variables.get(name).into_iter().flatten();
                    found.extend(forms.map(|form| (*form, None)));
                }
                "attribute" if field_text(table, "attribute", source) == Some("__dict__") => {
                    found.push(member(table.child_by_field_name("object")));
                }
                "binary_operator" if field_text(table, "operator", source) == Some("|") => {
                    pending.extend(table.child_by_field_name("left"));
                    pending.extend(table.child_by_field_name("right"));
                }
                "dictionary" => pending.extend(splat_values(table)),
                "call" => {
                    let Some(function) = table.child_by_field_name("function").map(ungroup) else {
                        continue;
                    };
                    let args = table.child_by_field_name("arguments");
                    let argument = args.and_then(first_argument);
                    let name = leaf_name(function, source).unwrap_or_default();
                    match name {
                        "dict" => {
                            pending.extend(argument);
                            pending.extend(args.into_iter().flat_map(splat_values));
                        }
                        "copy" => {
                            pending.extend(function.child_by_field_name("object"));
                            pending.extend(argument);
                        }
                        _ => {}
                    }
                    for op in self.operations(name) {
                        match op {
                            Operation::Globals => found.push((Form::Name(caller.own), None)),
                            Operation::Vars => found.push(member(argument)),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        found
    }
}

/// `node` の直下に書いた `**value` の `value`。
fn splat_values(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|item| item.kind() == "dictionary_splat")
        .filter_map(|item| item.named_child(0))
        .collect()
}

/// `name = value` の形で変数に入れた、辞書を表しうる式。
fn stored_value<'a, 'tree>(node: Node<'tree>, source: &'a [u8]) -> Option<(&'a str, Node<'tree>)> {
    let (name, value) = match node.kind() {
        "assignment" => ("left", "right"),
        "named_expression" | "default_parameter" | "typed_default_parameter" => ("name", "value"),
        _ => return None,
    };
    let name = node.child_by_field_name(name)?;
    let value = ungroup(node.child_by_field_name(value)?);
    let may_be_table = matches!(
        value.kind(),
        "attribute" | "binary_operator" | "call" | "dictionary"
    );
    (name.kind() == "identifier" && may_be_table)
        .then(|| Some((name.utf8_text(source).ok()?, value)))
        .flatten()
}

/// 渡したコードを実行する組み込み関数か。`model.eval()` のようなメソッドは数えない。
fn runs_code(function: Node<'_>, source: &[u8]) -> bool {
    let function = ungroup(function);
    let is_builtin = function.kind() == "identifier"
        || field_text(function, "object", source) == Some("builtins");
    is_builtin && matches!(leaf_name(function, source), Some("eval" | "exec"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Form<'a> {
    Name(Reach<'a>),
    Member(Receiver<'a>),
    Path,
    Attributes,
    Annotation,
}

// sys.path による別 root と祖先パッケージからの再公開を含め、完全なセグメントだけを比べる。
fn module_matches(owner: &str, qualifier: &str) -> bool {
    if qualifier.is_empty() {
        return false;
    }
    if owner == "__init__" {
        return true;
    }
    let mut starts = std::iter::once(0).chain(owner.match_indices('.').map(|(pos, _)| pos + 1));
    if starts.any(|pos| {
        owner[pos..]
            .strip_prefix(qualifier)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    }) {
        return true;
    }
    // --dir 自体がパッケージ内なら、完全修飾名の先頭は相対パスに現れない。
    let mut ends = owner
        .match_indices('.')
        .map(|(pos, _)| pos)
        .chain(std::iter::once(owner.len()));
    ends.any(|pos| {
        qualifier
            .strip_suffix(&owner[..pos])
            .is_some_and(|rest| rest.ends_with('.'))
    })
}

/// 文字列リテラルか、文字列リテラルを含む `+` の連結か。
fn is_text(expr: Node<'_>, source: &[u8]) -> bool {
    matches!(ungroup(expr).kind(), "string" | "concatenated_string")
        || !matches!(LookupName::of(expr, source), LookupName::Any)
}

fn receiver_id(receiver: Option<Node<'_>>) -> Option<usize> {
    receiver.map(|receiver| ungroup(receiver).id())
}

fn first_argument(args: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = args.walk();
    args.named_children(&mut cursor).find(|n| !n.is_extra())
}

// module 直下で import し、出現がその宣言・引数の読み取り・属性の受け手に限られる名前。
fn stable_module_imports<'a>(root: Node<'_>, source: &'a [u8]) -> HashMap<&'a str, &'a str> {
    let mut names = HashMap::new();
    let mut declarations = HashSet::new();
    let mut cursor = root.walk();
    for stmt in root
        .named_children(&mut cursor)
        .filter(|n| n.kind() == "import_statement")
    {
        let mut cursor = stmt.walk();
        for import in stmt.children_by_field_name("name", &mut cursor) {
            if let Some(path) = import.child_by_field_name("name") {
                let mut cursor = path.walk();
                declarations.extend(path.named_children(&mut cursor).map(|n| n.id()));
            }
            let (name, module) = match import.kind() {
                "aliased_import" => (
                    import.child_by_field_name("alias"),
                    field_text(import, "name", source),
                ),
                "dotted_name" if import.named_child_count() == 1 => {
                    (import.named_child(0), import.utf8_text(source).ok())
                }
                _ => continue,
            };
            if let (Some(binding), Some(module)) = (name, module)
                && let Ok(name) = binding.utf8_text(source)
            {
                if !names.contains_key(name) {
                    declarations.insert(binding.id());
                }
                names.insert(name, module);
            }
        }
    }
    if names.is_empty() {
        return names;
    }
    let mut ancestors: Vec<Node<'_>> = Vec::new();
    let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, depth| {
        ancestors.truncate(depth);
        let rebinds_by_name = node.kind() == "wildcard_import"
            || (node.kind() == "identifier"
                && match node.utf8_text(source) {
                    // コードの評価と、名前空間の辞書への書き込みは追えない。
                    Ok(
                        "exec" | "eval" | "globals" | "locals" | "__globals__" | "f_globals"
                        | "f_locals",
                    ) => true,
                    // 引数の無い `vars()` はモジュールの名前空間を返す。値として渡した `vars` も同じ。
                    Ok("vars") => !ancestors.last().is_some_and(|call| {
                        call.kind() == "call"
                            && call
                                .child_by_field_name("arguments")
                                .is_some_and(|args| first_argument(args).is_some())
                    }),
                    _ => false,
                });
        if rebinds_by_name {
            names.clear();
            return ControlFlow::Break(());
        }
        if node.kind() == "identifier"
            && !declarations.contains(&node.id())
            && let Ok(name) = node.utf8_text(source)
            && names.contains_key(name)
            && !ancestors.last().is_some_and(|parent| {
                parent.kind() == "argument_list"
                    || (parent.kind() == "attribute"
                        && parent
                            .child_by_field_name("object")
                            .is_some_and(|object| object.id() == node.id()))
            })
        {
            names.remove(name);
        }
        ancestors.push(node);
        ControlFlow::Continue(Walk::Descend)
    });
    names
}

fn typing_metadata(root: Node<'_>, source: &[u8]) -> HashMap<String, usize> {
    let mut result = HashMap::new();
    let bindings = std::cell::LazyCell::new(|| collect_binding_counts(root, source));
    for (name, type_args) in [("Literal", 0), ("Annotated", 1)] {
        if let Some(names) = collect_typing_names(root, source, name) {
            result.extend(
                names
                    .iter()
                    .filter(|n| n.is_provable(&bindings, name))
                    .map(|n| (n.base_text(name), type_args)),
            );
        }
    }
    result
}

fn field_text<'a>(node: Node<'_>, field: &str, source: &'a [u8]) -> Option<&'a str> {
    node.child_by_field_name(field)?.utf8_text(source).ok()
}

fn leaf_name<'a>(node: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    let node = ungroup(node);
    match node.kind() {
        "identifier" => node.utf8_text(source).ok(),
        "attribute" => field_text(node, "attribute", source),
        _ => None,
    }
}

fn ungroup(mut node: Node<'_>) -> Node<'_> {
    while node.kind() == "parenthesized_expression" {
        let mut cursor = node.walk();
        let Some(inner) = node.named_children(&mut cursor).find(|n| !n.is_extra()) else {
            break;
        };
        node = inner;
    }
    node
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classify(dir: &Path) -> (bool, Vec<TruncationInfo>) {
        let (kept, notices) = retained(dir, &[("pkg/api.py", "total")], &[]);
        (kept[0].is_some(), notices)
    }

    /// `functions` (ファイルと名前) を消し、`gone_files` を消した差分で、`api.rm` に残る関数に添える位置。
    /// 残らない関数は `None`、位置を添えずに残る関数は空文字列。
    fn retained(
        dir: &Path,
        functions: &[(&str, &str)],
        gone_files: &[&str],
    ) -> (Vec<Option<String>>, Vec<TruncationInfo>) {
        let mut dead: Vec<_> = functions
            .iter()
            .map(|(file, name)| ApiSymbolCandidate {
                file: (*file).into(),
                name: (*name).into(),
                kind: "function".into(),
                inline_module: None,
                signature: String::new(),
            })
            .collect();
        let mut live = vec![];
        let mut notices = vec![];
        let lookups = retain_referenced(
            dir.to_str().unwrap(),
            &[],
            &mut live,
            &mut dead,
            PythonRemovals {
                renames: Vec::new(),
                gone_files: gone_files.iter().map(PathBuf::from).collect(),
            },
            &mut notices,
        );
        let kept = functions
            .iter()
            .map(|(file, name)| {
                live.iter().find(|c| c.file == *file && c.name == *name)?;
                let found = lookups.get(&((*file).to_owned(), (*name).to_owned()));
                Some(found.map(describe).unwrap_or_default())
            })
            .collect();
        (kept, notices)
    }

    /// 例: `2/3 partial: a.py:0 literal, b.py:4 dynamic` (載せた数/見つけた数)。
    fn describe(lookups: &NameLookups) -> String {
        assert_eq!(lookups.sites.len() + lookups.omitted, lookups.observed);
        let sites: Vec<_> = lookups
            .sites
            .iter()
            .map(|site| {
                let kind = serde_json::to_value(site.kind).unwrap();
                format!("{}:{} {}", site.file, site.line, kind.as_str().unwrap())
            })
            .collect();
        format!(
            "{}/{}{}: {}",
            sites.len(),
            lookups.observed,
            if lookups.complete { "" } else { " partial" },
            sites.join(", ")
        )
    }

    #[test]
    fn dynamic_name_positions_distinguish_names_from_arguments_and_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("caller.py");
        for (source, expected) in [
            ("hasattr(module, 'total')", true),
            ("setattr(module, 'other', 'total')", false),
            ("delattr(module, 'total')", true),
            (
                "from operator import attrgetter as read\nread('child.total')",
                true,
            ),
            (
                "from operator import methodcaller as call\ncall('other', 'total')",
                false,
            ),
            (
                "from unittest.mock import patch as edit\nedit.object(module, attribute='total')",
                true,
            ),
            ("monkeypatch.setattr(module, 'total', replacement)", true),
            ("getattr(module, 't' r'ota' '\\x6c')", true),
            (
                "print(globals()['other'], 'total', records['total'])",
                false,
            ),
            ("globals()['total']", false),
            ("from pkg.api import *\nglobals()['total']", true),
            ("getattr(unknown, dynamic_name)", true),
            (
                "from unittest.mock import patch\npatch('elsewhere.api.total')",
                false,
            ),
            (
                "from unittest.mock import patch\npatch('pkg.api.total.__doc__')",
                true,
            ),
        ] {
            std::fs::write(&path, source).unwrap();
            assert_eq!(classify(tmp.path()), (expected, vec![]), "{source}");
        }
    }

    fn write_files(dir: &Path, files: &[(&str, &str)]) {
        for (file, source) in files {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, source).unwrap();
        }
    }

    /// 外部モジュールの属性や辞書を名前で引く式は、名前がリテラルでも変数でも数えない。
    #[test]
    fn names_looked_up_on_external_modules_are_not_counted() {
        for source in [
            "import math\ngetattr(math, kind)",
            "import math\ngetattr(math, 'total')",
            "import math\nhasattr(math, kind)",
            "import math as m\ngetattr(m, kind)",
            "import os.path as p\ngetattr(p, name)",
            "import os\nsetattr(os, name, value)\ndelattr(os, name)",
            "import os\nmonkeypatch.setattr(os, name, value)\nmonkeypatch.delattr(os, name)",
            "import os\nfrom unittest import mock\nmock.patch.object(os, name)",
            "import math\nvars(math)[kind]",
            "import math\nmath.__dict__[kind]",
            "import math\nvars(math).get(kind)",
            "import math\nmath.__dict__.get('total')",
            "import math\nnames = vars(math)\nnames[kind]",
            // 探索先の変更は、標準ライブラリでない名前の証明だけを止める。
            "import sys\nimport logging\nsys.path.insert(0, 'lib')\ngetattr(logging, level)",
            "import numpy as np\ngetattr(np, kind)",
        ] {
            let tmp = tempfile::tempdir().unwrap();
            write_files(tmp.path(), &[("app/caller.py", source)]);
            assert_eq!(classify(tmp.path()), (false, vec![]), "{source}");
        }
    }

    /// 受け手が外部モジュールと証明できなければ、名前が実行時に決まる式は消した関数を指しうる。
    #[test]
    fn dynamic_names_on_unproven_receivers_keep_the_removal() {
        for source in [
            "getattr(math, kind)",
            "from os import path\ngetattr(path, kind)",
            "import os\ngetattr(os.path, kind)",
            "import pkg.api as api\ngetattr(api, kind)",
            "import builtins\ngetattr(builtins, kind)",
            "import __main__\ngetattr(__main__, kind)",
            "import math\nmath = load()\ngetattr(math, kind)",
            "import math\ndef read(math, kind):\n    return getattr(math, kind)",
            "def read(kind):\n    import math\n    return getattr(math, kind)",
            "import math\nimport sys\nsys.modules['math'] = other\ngetattr(math, kind)",
            "import math\nimport sys\nsys.meta_path.insert(0, finder)\ngetattr(math, kind)",
            "import math\nimport sys\nsys.path_hooks.append(hook)\ngetattr(math, kind)",
            "import math\nimport sys\nsys.path_importer_cache.clear()\ngetattr(math, kind)",
            "import math\n__builtins__['__import__'] = load\ngetattr(math, kind)",
            "import math\nvars()['math'] = other\ngetattr(math, kind)",
            "import sys\nimport numpy\ngetattr(numpy, kind)",
            "import os\nimport numpy\nos.chdir('lib')\ngetattr(numpy, kind)",
            "import os\nimport numpy\nos.fchdir(fd)\ngetattr(numpy, kind)",
            "from importlib import import_module\nimport numpy\ngetattr(numpy, kind)",
        ] {
            let tmp = tempfile::tempdir().unwrap();
            write_files(tmp.path(), &[("app/caller.py", source)]);
            assert_eq!(classify(tmp.path()), (true, vec![]), "{source}");
        }
    }

    /// 標準ライブラリの名前は呼び出し側から見える場所だけ、ほかの名前は workspace の全体で、同名の
    /// モジュールが無いことを確かめる。
    #[test]
    fn same_named_workspace_modules_limit_the_external_proof() {
        for (module, other, expected) in [
            ("math", "math.py", true),
            ("math", "app/math.py", true),
            ("math", "src/math/__init__.py", true),
            ("math", "lib/math.py", false),
            ("numpy", "lib/numpy.py", true),
            ("numpy", "lib/NumPy.pyi", true),
            ("numpy", "lib/numpy/core.py", true),
            ("numpy", "lib/numpy.pyd", true),
            ("numpy", "lib/numpy_extra.py", false),
            ("numpy", "web/numpy.js", false),
            ("numpy", "web/numpy/index.js", false),
            ("math", "pyproject.toml", false),
            ("numpy", "pyproject.toml", true),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let caller = format!("import {module}\ngetattr({module}, kind)");
            write_files(tmp.path(), &[("app/caller.py", &caller), (other, "")]);
            assert_eq!(
                classify(tmp.path()),
                (expected, vec![]),
                "{module}, {other}"
            );
        }
    }

    /// 差分で消したモジュールは、いまの workspace に無くても外部とみなさない。
    #[test]
    fn modules_deleted_in_the_diff_are_not_external() {
        for (module, function_file, gone, expected) in [
            ("ledger", "ledger.py", "ledger.py", true),
            ("ledger", "tools/ledger.py", "tools/ledger.py", true),
            // 別のファイルの関数を `import *` で再公開していたかもしれないモジュール。
            ("compat", "ledger.py", "compat.py", true),
            ("other", "ledger.py", "ledger.py", false),
            // 標準ライブラリと同名のモジュールは、呼び出し側から見える場所にあったものだけ。
            ("calendar", "calendar.py", "calendar.py", true),
            ("calendar", "app/calendar.py", "app/calendar.py", true),
            (
                "calendar",
                "src/calendar/days.py",
                "src/calendar/days.py",
                true,
            ),
            ("calendar", "lib/calendar.py", "lib/calendar.py", false),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let caller = format!("import {module}\ngetattr({module}, name)");
            write_files(tmp.path(), &[("app/caller.py", &caller)]);
            let (kept, _) = retained(tmp.path(), &[(function_file, "total")], &[gone]);
            let site = expected.then(|| "1/1: app/caller.py:1 dynamic".to_owned());
            assert_eq!(kept, [site], "{module}, {gone}");
        }
    }

    /// `--dir` がパッケージの中なら、上のフォルダの名前で自分のモジュールを import する。
    #[test]
    fn modules_named_from_above_the_workspace_are_not_external() {
        let tmp = tempfile::tempdir().unwrap();
        write_files(
            tmp.path(),
            &[
                ("shop/api.py", ""),
                ("shop/use.py", "import shop.compat as c\ngetattr(c, name)"),
            ],
        );
        let (kept, _) = retained(&tmp.path().join("shop"), &[("api.py", "total")], &[]);
        assert_eq!(kept, [Some("1/1: use.py:1 dynamic".to_owned())]);
    }

    #[test]
    fn name_lookup_kinds_follow_the_expression_that_names_the_function() {
        let tmp = tempfile::tempdir().unwrap();
        for (source, expected) in [
            ("\ngetattr(x, 'total')", "1/1: caller.py:1 literal"),
            // 名前の引数の行を示す。
            (
                "getattr(\n    x,\n    'total',\n)",
                "1/1: caller.py:2 literal",
            ),
            ("getattr(x, f'{a}al')", "1/1: caller.py:0 dynamic"),
            ("getattr(x, 'to' + 'tal')", "1/1: caller.py:0 literal"),
            ("vars(x)[\n    name\n]", "1/1: caller.py:1 dynamic"),
            ("mock.patch('pkg.api.total')", "1/1: caller.py:0 literal"),
            ("mock.patch(target)", "1/1: caller.py:0 dynamic"),
            ("\n\nattrgetter('child.total')", "1/1: caller.py:2 literal"),
            ("def f(x: 'api.total'): pass", "1/1: caller.py:0 literal"),
            // 同じ行の同じ種類は 1 件にまとめる。
            (
                "getattr(x, a) or getattr(y, 'total') or getattr(z, b)",
                "2/2: caller.py:0 literal, caller.py:0 dynamic",
            ),
        ] {
            write_files(tmp.path(), &[("caller.py", source)]);
            let (kept, notices) = retained(tmp.path(), &[("pkg/api.py", "total")], &[]);
            assert_eq!((kept, notices), (vec![Some(expected.to_owned())], vec![]));
        }
    }

    /// リテラルを先に並べて先頭の 5 件を載せる。実行時に決まる名前が 5 件集まったファイルで走査を終え、
    /// Python のファイルが残っていれば、途中までの結果だと示す。
    #[test]
    fn name_lookups_stop_after_enough_dynamic_names() {
        let first = "getattr(x, n)\n".repeat(3);
        let second = "getattr(x, 'total')\ngetattr(x, n)\ngetattr(x, n)\n";
        let sites =
            "b.py:0 literal, a.py:0 dynamic, a.py:1 dynamic, a.py:2 dynamic, b.py:1 dynamic";
        for (rest, partial) in [
            (("z.js", "x['total']"), ""),
            (("z.py", "getattr(x, 'total')"), " partial"),
            // 判定に要らない残りのファイルは読まないので、解析の失敗も申告しない。
            (("z.py", "def unfinished("), " partial"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            write_files(tmp.path(), &[("a.py", &first), ("b.py", second), rest]);
            let (kept, notices) = retained(tmp.path(), &[("pkg/api.py", "total")], &[]);
            assert_eq!(kept, [Some(format!("5/6{partial}: {sites}"))], "{rest:?}");
            assert_eq!(notices, []);
        }
        // 4 件までなら、残りのファイルも調べる。
        let tmp = tempfile::tempdir().unwrap();
        let four = "getattr(x, n)\n".repeat(4);
        write_files(
            tmp.path(),
            &[("a.py", &four), ("z.py", "getattr(x, 'total')")],
        );
        let (kept, _) = retained(tmp.path(), &[("pkg/api.py", "total")], &[]);
        assert_eq!(
            kept,
            [Some(
                "5/5: z.py:0 literal, a.py:0 dynamic, a.py:1 dynamic, a.py:2 dynamic, a.py:3 dynamic"
                    .to_owned()
            )]
        );
    }

    /// 途中で止めた走査では、読んでいないモジュールが定義する同名の関数への読み取りを載せない。
    #[test]
    fn partial_name_lookups_skip_reads_that_may_belong_to_another_module() {
        let dynamic = "getattr(x, n)\n".repeat(5);
        for (module, expected) in [
            ("pkg.other", "5/5 partial: a.py:2 dynamic"),
            ("pkg.api", "5/6 partial: a.py:1 literal"),
            ("missing", "5/6 partial: a.py:1 literal"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let caller = format!("import {module} as m\ngetattr(m, 'total')\n{dynamic}");
            write_files(
                tmp.path(),
                &[
                    ("a.py", &caller),
                    ("pkg/__init__.py", ""),
                    ("pkg/api.py", ""),
                    ("pkg/other.py", "def total(): pass"),
                    ("lib/missing/core.py", ""),
                ],
            );
            let (kept, _) = retained(tmp.path(), &[("pkg/api.py", "total")], &[]);
            let shown = kept[0].as_deref().unwrap();
            assert!(shown.starts_with(expected), "{module}: {shown}");
        }
    }

    /// そのファイルの中だけに効く理由は、そのファイルから消した関数にだけ添える。
    #[test]
    fn same_file_name_lookups_belong_to_functions_removed_from_that_file() {
        for (source, expected) in [
            ("\nglobals()[name]", "1/1: pkg/api.py:1 dynamic"),
            ("\nglobals()['total']", "1/1: pkg/api.py:1 literal"),
            ("\nglobals()[f'to{name}']", "1/1: pkg/api.py:1 dynamic"),
            (
                "import sys\ngetattr(sys.modules[__name__], name)",
                "1/1: pkg/api.py:1 dynamic",
            ),
            (
                "import sys as s\nhasattr((s.modules[__name__]), 'total')",
                "1/1: pkg/api.py:1 literal",
            ),
            (
                "import sys\nsetattr(sys.modules[__name__], name, value)",
                "1/1: pkg/api.py:1 dynamic",
            ),
            (
                "import sys\nvars(sys.modules[__name__])[name]",
                "1/1: pkg/api.py:1 dynamic",
            ),
            (
                "import sys\nsys.modules[__name__].__dict__['to' + name]",
                "1/1: pkg/api.py:1 dynamic",
            ),
            (
                "import os\n__all__ = [\n    'keep',\n    'total',\n]",
                "1/1: pkg/api.py:1 literal",
            ),
            (
                "import os\n__all__ = ['keep']\n__all__ += names()",
                "1/1: pkg/api.py:1 dynamic",
            ),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            write_files(tmp.path(), &[("pkg/api.py", source), ("pkg/other.py", "")]);
            let removed = [("pkg/api.py", "total"), ("pkg/other.py", "total")];
            let (kept, _) = retained(tmp.path(), &removed, &[]);
            assert_eq!(kept, [Some(expected.to_owned()), None], "{source}");
        }
    }

    /// 自分のファイルの名前空間は、辞書のメソッド・辞書を入れた変数・`eval` からも名前で引ける。
    #[test]
    fn own_namespaces_are_read_by_methods_variables_and_evaluated_code() {
        for (source, kind) in [
            ("import os\nglobals().get(name)", "dynamic"),
            ("import os\nglobals().get('total', None)", "literal"),
            ("import os\n(globals().get)(f'to{name}')", "dynamic"),
            ("import os\nglobals().get(*names)", "dynamic"),
            ("import os\nglobals().pop('total')", "literal"),
            ("import os\nglobals().setdefault(name, None)", "dynamic"),
            ("import os\nglobals().__getitem__(name)", "dynamic"),
            (
                "from builtins import globals as scope\nscope().get(name)",
                "dynamic",
            ),
            (
                "import sys\nsys.modules[__name__].__dict__.get(name)",
                "dynamic",
            ),
            (
                "import sys\nvars(sys.modules[__name__]).get('total')",
                "literal",
            ),
            ("names = globals()\nnames[name]", "dynamic"),
            ("names: dict = (globals())\nnames.get('total')", "literal"),
            ("if names := globals():\n    names.get(name)", "dynamic"),
            (
                "def pick(name, names=globals()):\n    return names[name]",
                "dynamic",
            ),
            (
                "def pick(name, names: dict = globals()):\n    return names[name]",
                "dynamic",
            ),
            ("import os\neval(name)", "dynamic"),
            ("import os\neval(f'to{name}(1)')", "dynamic"),
            ("import builtins\nbuiltins.eval(name)", "dynamic"),
            ("import os\nexec(compile(text, path, 'exec'))", "dynamic"),
            ("import os\nexec(text, globals())", "dynamic"),
            ("import os\neval(name, globals=globals())", "dynamic"),
            ("names = globals()\neval(name, names)", "dynamic"),
            ("import os\ndict(globals(), x=1).get(name)", "dynamic"),
            ("import os\ndict(x=1, **globals())['total']", "literal"),
            ("import os\nglobals().copy()[name]", "dynamic"),
            ("import copy\ncopy.copy(globals())[name]", "dynamic"),
            ("import os\n(extra | globals()).get(name)", "dynamic"),
            ("import os\neval(text, {**globals(), 'x': 1})", "dynamic"),
            (
                "names = {**globals(), 'x': 1}\nexec(text, names)",
                "dynamic",
            ),
            (
                "names = globals().copy(); copied = dict(names)\ncopied[name]",
                "dynamic",
            ),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            write_files(tmp.path(), &[("pkg/api.py", source), ("pkg/other.py", "")]);
            let removed = [("pkg/api.py", "total"), ("pkg/other.py", "total")];
            let (kept, _) = retained(tmp.path(), &removed, &[]);
            let expected = format!("1/1: pkg/api.py:1 {kind}");
            assert_eq!(kept, [Some(expected), None], "{source}");
        }
    }

    /// 実行するコードに書いた名前は、import したモジュールの関数も指しうる。
    #[test]
    fn names_written_in_evaluated_code_are_counted() {
        for (source, settle, opening) in [
            ("eval('settle(1)')", true, false),
            ("exec('import ledger; ledger.opening()')", false, true),
            ("eval('settle' + '(1)', globals())", true, false),
            ("eval('unsettled')", false, false),
            ("eval('settle', {'settle': 1})", false, false),
        ] {
            let site = |kept: bool| kept.then(|| "1/1: menu.py:0 literal".to_owned());
            assert_eq!(
                ledger_lookups(&[("menu.py", source)]),
                [site(settle), site(opening)],
                "{source}"
            );
        }
    }

    /// 普通の辞書・名前空間を渡した `eval`・同名のメソッドは、消した関数を引かない。
    #[test]
    fn ordinary_dictionaries_and_methods_do_not_read_namespaces() {
        for source in [
            "{'settle': run}.get('settle')",
            "handlers.get('settle')",
            "handlers = dict()\nhandlers.get(name)\nhandlers['settle']",
            "args = vars(parser.parse_args())\nargs[name]\nargs.get('settle')",
            "options = args.__dict__\noptions[name]",
            "options = {**vars(args), 'x': 1}\noptions[name]",
            "options = dict(x=1) | {'settle': 2}\noptions[name]",
            "names = globals()\nitems.get(name)",
            "globals().get('close')",
            "globals().get(name)",
            "eval(name)",
            "eval(name, {'x': 1})",
            "exec(text, scope)",
            "eval()",
            "model.eval(name)",
            "import ast\nast.literal_eval(name)",
        ] {
            assert_eq!(
                ledger_lookups(&[("menu.py", source)]),
                [None, None],
                "{source}"
            );
        }
    }

    /// `ledger.py` から `settle` と `opening` を消したときの、それぞれに添える位置。
    fn ledger_lookups(files: &[(&str, &str)]) -> [Option<String>; 2] {
        let tmp = tempfile::tempdir().unwrap();
        write_files(tmp.path(), files);
        let removed = [("ledger.py", "settle"), ("ledger.py", "opening")];
        let (kept, notices) = retained(tmp.path(), &removed, &[]);
        assert_eq!(notices, [], "{files:?}");
        kept.try_into().unwrap()
    }

    /// `source` の 1 行目の式が、`settle` と `opening` のそれぞれを指しうるか。
    fn assert_menu_reaches(source: &str, [settle, opening]: [bool; 2]) {
        let site = |kept: bool| kept.then(|| "1/1: menu.py:0 dynamic".to_owned());
        assert_eq!(
            ledger_lookups(&[("menu.py", source)]),
            [site(settle), site(opening)],
            "{source}"
        );
    }

    /// 名前の一部が決まっている式は、その部分と合う関数だけを指しうる。
    #[test]
    fn partly_written_names_keep_only_the_functions_they_can_spell() {
        for (source, settle, opening) in [
            ("getattr(x, f'set{y}')", true, false),
            ("getattr(x, f'{y}tle')", true, false),
            ("getattr(x, 'open' + y)", false, true),
            ("getattr(x, y + 'ing')", false, true),
            ("getattr(x, f'on_{y}')", false, false),
            ("getattr(x, 'on_' + y)", false, false),
            ("hasattr(x, f'set{y}')", true, false),
            ("setattr(x, f'set{y}', z)", true, false),
            ("delattr(x, f'set{y}')", true, false),
            ("monkeypatch.setattr(x, f'set{y}', z)", true, false),
            ("mock.patch.object(x, attribute=f'set{y}')", true, false),
            ("vars(x)[f'set{y}']", true, false),
            ("x.__dict__['set' + y]", true, false),
            ("vars(x).get(f'set{y}')", true, false),
            ("x.__dict__.pop('open' + y, None)", false, true),
            ("{**vars(x), 'a': 1}[f'set{y}']", true, false),
            (
                "import ledger; names = vars(ledger); names['open' + y]",
                false,
                true,
            ),
            (
                "from . import ledger; names = ledger.__dict__; names.get(f'set{y}')",
                true,
                false,
            ),
            ("methodcaller(f'set{y}')(x)", true, false),
        ] {
            assert_menu_reaches(source, [settle, opening]);
        }
    }

    /// 決まっている部分が合うか、決まっている部分を読めない名前は、どの関数も指しうる。
    #[test]
    fn names_that_may_spell_every_function_keep_all_removals() {
        for source in [
            "getattr(x, f'{y}e{z}')",
            "getattr(x, f'{y}')",
            "getattr(x, y + z)",
            "getattr(x, 'on_%s' % y)",
            "getattr(x, 'on_{}'.format(y))",
            "getattr(x, '_'.join(['on', y]))",
            "getattr(x, f'ON_{y}'.lower())",
            "getattr(x, 'on_' + y if z else y)",
            "getattr(x, '\\N{LATIN SMALL LETTER O}n_' + y)",
            // 点を含む値は、別の属性の名前まで続く。
            "attrgetter(f'on_{y}')(x)",
        ] {
            assert_menu_reaches(source, [true; 2]);
        }
    }

    /// 一部の関数だけを指しうる位置がいくつあっても、残りのファイルを調べる。
    #[test]
    fn partly_written_names_do_not_stop_the_scan() {
        let settle = "getattr(x, f'set{y}')\n".repeat(MAX_SITES + 1);
        let files = [("a.py", &*settle), ("b.py", "getattr(x, f'open{y}')")];
        let sites: Vec<_> = (0..MAX_SITES)
            .map(|line| format!("a.py:{line} dynamic"))
            .collect();
        assert_eq!(
            ledger_lookups(&files),
            [
                Some(format!("5/6: {}", sites.join(", "))),
                Some("1/1: b.py:0 dynamic".to_owned()),
            ]
        );
    }

    /// `mock.patch` の対象は `ledger.settle` のように点でつないだ名前なので、URL は関数を指さない。
    #[test]
    fn patch_targets_that_cannot_be_dotted_names_are_not_counted() {
        for source in [
            "client.patch(f'/items/{item}')",
            "client.patch(base + '/items')",
            "client.patch(path=item, target=f'{url}?force=1')",
            "client.patch(f'{host} {path}')",
            "@router.patch(f'/{PREFIX}/items')\ndef update(): pass",
            "monkeypatch.setattr(f'my-tool.{name}', value)",
        ] {
            assert_menu_reaches(source, [false; 2]);
        }
    }

    #[test]
    fn patch_targets_that_may_be_dotted_names_keep_the_removal() {
        for source in [
            "mock.patch(f'ledger.{name}')",
            "mock.patch('ledger.' + name)",
            "mock.patch(target=f'pkg:ledger.{name}')",
            // `task` が `ledger.settle` なら、消した関数の属性を差し替える。
            "mock.patch(f'{task}.delay')",
            "monkeypatch.setattr(f'ledger.{name}', value)",
            "monkeypatch.setattr('ledger.' + name, value)",
            // 受け手の分からない `patch` は、`mocker.patch` と区別できない。
            "mocker.patch(target)",
            "client.patch(url)",
            "client.patch('/items/%s' % item)",
        ] {
            assert_menu_reaches(source, [true; 2]);
        }
        // 識別子に使えない文字を含むモジュールも、文字列でなら指せる。
        let files = [
            ("menu.py", "monkeypatch.setattr(f'my-tool.{name}', value)"),
            ("my-tool.py", ""),
        ];
        assert!(ledger_lookups(&files)[0].is_some());
    }

    /// 連結した対象も、差し替える値ではなく対象の側を見る。
    #[test]
    fn monkeypatch_targets_built_by_concatenation_are_read_as_paths() {
        assert_menu_reaches("monkeypatch.setattr('ledger.' + name, 'value')", [true; 2]);
        assert_eq!(
            ledger_lookups(&[("menu.py", "monkeypatch.setattr('ledger.' + 'settle', name)")]),
            [Some("1/1: menu.py:0 literal".to_owned()), None]
        );
    }

    /// `requests.patch(url)` は HTTP の PATCH で、`mock.patch` ではない。
    #[test]
    fn patch_functions_of_unrelated_external_modules_are_not_counted() {
        for (source, other) in [
            ("import requests\nrequests.patch(url)", "a.py"),
            ("import requests as r\nr.patch(url)", "a.py"),
            ("import requests\n(requests.patch)(url)", "pyproject.toml"),
            ("import httpx._api as api\napi.patch(url)", "a.py"),
        ] {
            let kept = ledger_lookups(&[("menu.py", source), (other, "")]);
            assert_eq!(kept, [None, None], "{source}, {other}");
        }
    }

    #[test]
    fn patch_functions_that_may_be_mock_patch_keep_the_removal() {
        for (source, other) in [
            ("import requests\nrequests.patch(url)", "requests.py"),
            (
                "import requests\nrequests.patch(url)",
                "lib/requests/api.py",
            ),
            ("import mock as requests\nrequests.patch(url)", "a.py"),
            ("import unittest.mock as m\nm.patch(target)", "a.py"),
            ("import asynctest\nasynctest.patch(target)", "a.py"),
            (
                "import requests\nrequests = load()\nrequests.patch(url)",
                "a.py",
            ),
            ("import requests\nrequests.api.patch(url)", "a.py"),
            ("from app import requests\nrequests.patch(url)", "a.py"),
            (
                "import requests\nimport sys\nsys.modules['requests'] = stub\nrequests.patch(url)",
                "a.py",
            ),
        ] {
            let [settle, _] = ledger_lookups(&[("menu.py", source), (other, "")]);
            assert!(settle.is_some(), "{source}, {other}");
        }
    }

    fn menu_method_reaches_settle(method: &str) -> bool {
        let source = format!("class Menu:\n    {method}\n");
        ledger_lookups(&[("menu.py", &source)])[0].is_some()
    }

    /// `self` と `cls` はインスタンスとクラスなので、名前がリテラルでも変数でも数えない。
    #[test]
    fn names_looked_up_on_instances_are_not_counted() {
        for method in [
            "def run(self, name): return getattr(self, name)",
            "def run(self): return getattr(self, 'settle')",
            "def run(self, name): return getattr(self, f'set{name}')",
            "def run(self, key, value): setattr(self, key, value)",
            "def run(self, name): return hasattr(self, name) and delattr(self, name)",
            "def run(self, name): return vars(self)[name], self.__dict__[name]",
            "def run(self, name): return mock.patch.object(self, name)",
            "def run(self, names): return [getattr(self, n) for n in names]",
            "@classmethod\n    def run(cls, name): return getattr(cls, name)",
        ] {
            assert!(!menu_method_reaches_settle(method), "{method}");
        }
    }

    #[test]
    fn receivers_that_may_not_be_instances_keep_the_removal() {
        for method in [
            "def run(self, name): return getattr(self.target, name)",
            "def run(self, name): return getattr(type(self), name)",
            "def run(self, target, name): return getattr(target, name)",
            "@staticmethod\n    def run(self, name): return getattr(self, name)",
            "def run(self, name):\n        self = load()\n        return getattr(self, name)",
        ] {
            assert!(menu_method_reaches_settle(method), "{method}");
        }
    }

    const MENU: &str = "class Menu:\n    def run(self, name): return getattr(self, name)\n    def close(self): return getattr(self, 'settle')\n";

    /// インスタンスがモジュールになる式や、消した関数のモジュールを値として渡す式が別のファイルに
    /// あれば、`self` から引く式も数える。
    #[test]
    fn instances_that_may_hold_the_removed_function_keep_the_removal() {
        for other in [
            "import types\nclass Lazy(types.ModuleType): pass",
            "import sys\nclass Lazy(type(sys)): pass",
            "import sys\nsys.modules[__name__].__class__ = Lazy",
            "import ledger\nMenu().__dict__.update(vars(ledger))",
            "import ledger\nMenu.run(ledger, name)",
            "from ledger import *\nMenu().__dict__.update(globals())",
            // 変数に入れた辞書は、名前で引いた後でも別の所へ渡せる。
            "from ledger import *\ndef read(): return names.get('LIMIT')\nnames = globals()",
            "import importlib\nload(importlib.import_module(name))",
        ] {
            for path in ["a.py", "z.py"] {
                assert_eq!(
                    ledger_lookups(&[("menu.py", MENU), (path, other)]),
                    [
                        Some("2/2: menu.py:2 literal, menu.py:1 dynamic".to_owned()),
                        Some("1/1: menu.py:1 dynamic".to_owned()),
                    ],
                    "{path}: {other}"
                );
            }
        }
    }

    #[test]
    fn instances_that_cannot_hold_the_removed_function_are_not_counted() {
        for other in [
            "import ledger\nledger.opening()\ngetattr(ledger, 'LIMIT')",
            "import ledger\nvars(ledger).get('LIMIT')\nledger.__dict__.get('LIMIT')",
            "import config\nload(config)",
            "import sys\nsys.modules['config'] = stub",
            "class Point(namedtuple('Point', 'x y')): pass",
        ] {
            for path in ["a.py", "z.py"] {
                let kept = ledger_lookups(&[("menu.py", MENU), (path, other)]);
                assert_eq!(kept, [None, None], "{path}: {other}");
            }
        }
    }

    /// 走査を途中で止めたら、`self` に届くと分かった位置だけを載せる。
    #[test]
    fn partial_name_lookups_skip_unproven_instance_reads() {
        let relay = "getattr(x, n)\n".repeat(MAX_SITES);
        for (lazy, expected) in [
            ("z.py", "5/5 partial: c.py:0 dynamic, "),
            (
                "a.py",
                "5/7 partial: b.py:2 literal, b.py:1 dynamic, c.py:0 dynamic, ",
            ),
        ] {
            let [settle, _] = ledger_lookups(&[
                (lazy, "class Lazy(types.ModuleType): pass"),
                ("b.py", MENU),
                ("c.py", &relay),
                ("d.py", ""),
            ]);
            let settle = settle.unwrap();
            assert!(settle.starts_with(expected), "{lazy}: {settle}");
        }
    }

    /// `sys.modules[__name__]` がこのファイルのモジュールと言えなければ、どの関数も指しうる。
    #[test]
    fn own_module_lookups_that_may_reach_other_files_keep_the_removal() {
        for source in [
            "import sys\nfrom ledger import *\ngetattr(sys.modules[__name__], name)",
            "import sys\n__name__ = other\ngetattr(sys.modules[__name__], name)",
            // ほかのモジュールの中身を、名前を書かずに自分のモジュールへ入れる。
            "import sys, ledger\nsys.modules[__name__] = ledger\ngetattr(sys.modules[__name__], name)",
            "import sys, ledger\ndef __getattr__(name): return vars(ledger).get(name)\ngetattr(sys.modules[__name__], name)",
            "import sys, ledger\nfor key, value in vars(ledger).items(): setattr(sys.modules[__name__], key, value)",
            // 消した関数も import していて、関数と同じ差分でその import を消したかもしれない。
            "import sys\nfrom ledger import LIMIT\ngetattr(sys.modules[__name__], name)",
            "import sys\nsys = other\ngetattr(sys.modules[__name__], name)",
            "import sys\ngetattr(sys.modules[other], name)",
            "def pick(sys, name): return getattr(sys.modules[__name__], name)",
        ] {
            let [settle, opening] = ledger_lookups(&[("menu.py", source)]);
            assert!(settle.is_some() && opening.is_some(), "{source}");
        }
    }

    /// 別のファイルがモジュールの中身を移せば、自分のモジュールから引く式も消した関数に届く。
    #[test]
    fn own_module_lookups_follow_modules_passed_in_other_files() {
        let menu = (
            "menu.py",
            "import sys\ngetattr(sys.modules[__name__], name)",
        );
        for (wire, expected) in [
            (
                "import ledger, menu\nmenu.__dict__.update(vars(ledger))",
                true,
            ),
            ("import ledger, menu\nmenu.total = ledger.opening()", false),
        ] {
            let [settle, _] = ledger_lookups(&[menu, ("wire.py", wire)]);
            assert_eq!(settle.is_some(), expected, "{wire}");
        }
    }

    /// 走査に失敗したら全ての候補を残して理由を申告し、それまでに見つけた位置を添える。
    #[test]
    fn failed_scans_keep_the_name_lookups_found_before_the_failure() {
        for (source, expected) in [
            ("getattr(x, 'total')", ["1/1 partial: a.py:0 literal", ""]),
            (
                "getattr(x, name)",
                ["1/1 partial: a.py:0 dynamic", "1/1 partial: a.py:0 dynamic"],
            ),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            write_files(tmp.path(), &[("a.py", source), ("b.py", "def unfinished(")]);
            let removed = [("pkg/api.py", "total"), ("pkg/api.py", "count")];
            let (kept, notices) = retained(tmp.path(), &removed, &[]);
            assert_eq!(kept, expected.map(|text| Some(text.to_owned())), "{source}");
            assert_eq!(notices.len(), 1);
            assert_eq!(notices[0].path.as_deref(), Some("b.py"));
        }
    }

    #[test]
    fn unreadable_or_incomplete_python_sources_keep_the_removal_and_report_coverage() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("caller.py");
        std::fs::write(&path, "print('total')").unwrap();
        assert_eq!(classify(tmp.path()), (false, vec![]));
        for source in [b"def unfinished(".as_slice(), &[0xff]] {
            std::fs::write(&path, source).unwrap();
            let (live, notices) = classify(tmp.path());
            assert!(live);
            assert_eq!(notices.len(), 1);
            assert_eq!(notices[0].path.as_deref(), Some("caller.py"));
        }
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_SOURCE + 1)
            .unwrap();
        let (live, notices) = classify(tmp.path());
        assert!(live && notices[0].message.contains("2 MiB"));
    }

    #[test]
    fn deep_expressions_preserve_later_string_name_lookups() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("pkg")).unwrap();
        let path = tmp.path().join("pkg/api.py");
        let grouped = format!("{}1{}", "(".repeat(50_000), ")".repeat(50_000));
        let sum = format!("{}1", "1 + ".repeat(2_000));
        for (expression, label) in [(grouped, "total"), (sum, "label")] {
            for (key, expected) in [("subtotal", false), ("total", true)] {
                let source = format!(
                    "from typing import Literal\nv = {expression}\nkind: Literal['{label}']\nresult = globals()['{key}']\n"
                );
                std::fs::write(&path, source).unwrap();
                assert_eq!(classify(tmp.path()), (expected, vec![]), "{key}, {label}");
            }
        }
    }
}
