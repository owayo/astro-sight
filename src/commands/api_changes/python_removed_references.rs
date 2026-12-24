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
use super::removed_scope::python_string_value;
use crate::engine::impact::{PythonImportRoots, PythonNamespaceCache, is_python_standard_library};
use crate::engine::tree_walk::{Children, Walk, walk_preorder};
use crate::engine::{bounded_read, parser, refs, symbols::python_module_export_policy};
use crate::language::LangId;
use crate::models::review::{NameLookupKind, NameLookupSite, NameLookups};
use crate::models::truncation::TruncationInfo;

const MAX_SOURCE: u64 = 2 * 1024 * 1024;
const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// 出力に載せる位置の数。どの関数も指しうる位置がこれだけ集まれば、残りのファイルを調べても判定は
/// 変わらないので走査を終える。
const MAX_SITES: usize = 5;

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

fn site((file, line): (&str, usize)) -> Site {
    (file.to_owned(), line)
}

/// 消した関数を指しうる、名前で引く式。
#[derive(Default)]
struct Names {
    /// 文字列リテラルの名前ごとの位置。
    literal: HashMap<String, BTreeSet<Site>>,
    /// 名前が実行時に決まり、どの関数も指しうる位置。
    dynamic: BTreeSet<Site>,
}

#[derive(Default)]
struct Uses {
    // 関数の名前ごとの削除元ファイルと、パスから得た完全なモジュール名。
    wanted: HashMap<String, Vec<(String, String)>>,
    any: Names,
    /// 削除元のファイルごとの、そのファイルの関数だけを指しうるもの。
    local: HashMap<String, Names>,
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
            old_files: extra,
            namespaces: PythonNamespaceCache::default(),
            module_names: OnceCell::new(),
        };
        let scanned = self.scan_files(&workspace, gitlinks);
        self.attribute_module_reads(&workspace.root);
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
                self.names(proven)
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
        for names in [Some(&self.any), self.local.get(&candidate.file)]
            .into_iter()
            .flatten()
        {
            literal.extend(names.literal.get(&name).into_iter().flatten());
            dynamic.extend(&names.dynamic);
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
            if node.kind() == "aliased_import"
                && let Some(name) = field_text(node, "name", source)
                && let Some(op) = Operation::named(name.rsplit('.').next().unwrap_or(name))
                && let Some(alias) = field_text(node, "alias", source)
            {
                aliases.entry(alias).or_default().insert(op);
            }
            ControlFlow::Continue(Walk::Descend)
        });
        if let ControlFlow::Break(reason) = checked {
            return Err(reason);
        }
        let caller = Caller {
            file,
            source,
            workspace,
            import_roots: PythonImportRoots::new(&workspace.root, path, &workspace.namespaces),
            imports: stable_module_imports(root, source),
            replaces_modules,
            changes_search_path,
        };
        let metadata = if check_typing_bindings {
            typing_metadata(root, source)
        } else {
            HashMap::new()
        };
        let local = (!wildcard_import).then_some(file);
        let exports = python_module_export_policy(root, source);
        if let Some(line) = dunder_all_line {
            if exports.all_is_indeterminate() {
                self.names(local).dynamic.insert(site((file, line)));
            }
            for name in exports.static_names() {
                self.record(local, name, (file, line));
            }
        }
        let mut annotation_end = 0;
        let mut metadata_args = HashSet::new();
        let mut metadata_end = 0;
        let _: ControlFlow<()> = walk_preorder(root, Children::Named, |node, _| {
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
                    self.observe(&caller, node, None, Form::Annotation);
                    return ControlFlow::Continue(Walk::Skip);
                }
                "call" => {
                    if let Some(function) = node.child_by_field_name("function")
                        && let Some(name) = leaf_name(function, source)
                        && let Some(args) = node.child_by_field_name("arguments")
                    {
                        for op in operations(name, &aliases) {
                            self.call(&caller, op, function, args);
                        }
                        if name == "object"
                            && function
                                .child_by_field_name("object")
                                .and_then(|n| leaf_name(n, source))
                                .is_some_and(|n| {
                                    operations(n, &aliases).any(|op| op == Operation::Patch)
                                })
                        {
                            self.call(&caller, Operation::Attribute, function, args);
                        }
                    }
                }
                "subscript" => {
                    if let (Some(value), Some(key)) = (
                        node.child_by_field_name("value"),
                        node.child_by_field_name("subscript"),
                    ) {
                        let value = ungroup(value);
                        if value.kind() == "attribute"
                            && field_text(value, "attribute", source) == Some("__dict__")
                        {
                            let module = caller.receiver(value.child_by_field_name("object"));
                            self.observe(&caller, key, None, Form::Member(module));
                        } else if value.kind() == "call"
                            && let Some(name) = value
                                .child_by_field_name("function")
                                .and_then(|n| leaf_name(n, source))
                        {
                            for op in operations(name, &aliases) {
                                match op {
                                    Operation::Globals => {
                                        self.observe(&caller, key, local, Form::Name)
                                    }
                                    Operation::Vars => {
                                        let receiver = value
                                            .child_by_field_name("arguments")
                                            .and_then(first_argument);
                                        self.observe(
                                            &caller,
                                            key,
                                            None,
                                            Form::Member(caller.receiver(receiver)),
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            ControlFlow::Continue(Walk::Descend)
        });
        Ok(())
    }

    fn names(&mut self, local: Option<&str>) -> &mut Names {
        match local {
            Some(file) => self.local.entry(file.to_owned()).or_default(),
            None => &mut self.any,
        }
    }

    fn record(&mut self, local: Option<&str>, name: &str, at: (&str, usize)) {
        if self.wanted.contains_key(name) {
            self.names(local)
                .literal
                .entry(name.to_owned())
                .or_default()
                .insert(site(at));
        }
    }

    fn observe(
        &mut self,
        caller: &Caller<'_>,
        expr: Node<'_>,
        local: Option<&str>,
        form: Form<'_>,
    ) {
        let expr = ungroup(expr);
        let at = (caller.file, expr.start_position().row);
        let value = matches!(expr.kind(), "string" | "concatenated_string")
            .then(|| python_string_value(expr, caller.source))
            .flatten()
            .filter(|s| !s.contains('\0'));
        if let Form::Member(Some(module)) = form
            && value
                .as_ref()
                .is_none_or(|name| self.wanted.contains_key(name))
            && caller.proves_external(module)
        {
            return;
        }
        let Some(value) = value else {
            self.names(local).dynamic.insert(site(at));
            return;
        };
        match form {
            Form::Member(Some(module)) => {
                if self.wanted.contains_key(&value) {
                    self.module_reads
                        .entry(module.to_owned())
                        .or_default()
                        .entry(value)
                        .or_default()
                        .insert(site(at));
                }
            }
            Form::Name | Form::Member(None) => self.record(local, &value, at),
            Form::Path => {
                for (pos, _) in value.match_indices('.') {
                    let qualifier = &value[..pos];
                    let name = value[pos + 1..].split('.').next().unwrap_or_default();
                    if let Some(targets) = self.wanted.get(name) {
                        for (path, module) in targets {
                            if module_matches(module, qualifier) {
                                self.local
                                    .entry(path.clone())
                                    .or_default()
                                    .literal
                                    .entry(name.to_owned())
                                    .or_default()
                                    .insert(site(at));
                            }
                        }
                    }
                }
            }
            Form::Attributes => {
                for name in value.split('.') {
                    self.record(None, name, at);
                }
            }
            Form::Annotation => {
                let normalized = value.nfkc().collect::<String>();
                for name in normalized.split(|c: char| {
                    c.is_whitespace() || (c.is_ascii() && !c.is_ascii_alphanumeric() && c != '_')
                }) {
                    self.record(None, name, at);
                }
            }
        }
    }

    fn call(&mut self, caller: &Caller<'_>, op: Operation, function: Node<'_>, args: Node<'_>) {
        if matches!(op, Operation::Globals | Operation::Vars) {
            return;
        }
        let source = caller.source;
        let mut cursor = args.walk();
        let receiver = caller.receiver(first_argument(args));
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
                        && matches!(ungroup(value).kind(), "string" | "concatenated_string") =>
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
                    Some(Form::Member(receiver))
                }
                Operation::MethodCaller if positional && position == 0 => Some(Form::Name),
                Operation::AttrGetter if positional => Some(Form::Attributes),
                _ => None,
            };
            if let Some(form) = form {
                self.observe(caller, value, None, form);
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
    module_names: OnceCell<HashSet<String>>,
}

impl Workspace {
    /// workspace のどこかに、`name` のモジュールかパッケージがありうるか。`sys.path` は別のフォルダの
    /// 設定 (`conftest.py`・`PYTHONPATH` など) でも変わるので、置き場によらず名前だけを、大文字小文字を
    /// 区別せずに比べる。`--dir` がパッケージの中なら、上のフォルダの名前からも import できる。
    fn may_define_module(&self, name: &str) -> bool {
        self.module_names
            .get_or_init(|| {
                self.files
                    .iter()
                    .filter_map(|path| path.strip_prefix(&self.root).ok())
                    .chain(self.old_files.iter().map(PathBuf::as_path))
                    .flat_map(|file| {
                        let python = file.to_str().and_then(path_lang) == Some(LangId::Python);
                        file.parent()
                            .into_iter()
                            .flatten()
                            .chain(file.file_stem().filter(|_| python))
                    })
                    .chain(&self.root)
                    .map(|name| name.to_string_lossy().to_ascii_lowercase())
                    .collect()
            })
            .contains(&name.to_ascii_lowercase())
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
    source: &'a [u8],
    workspace: &'a Workspace,
    import_roots: PythonImportRoots<'a>,
    imports: HashMap<&'a str, &'a str>,
    /// `sys.modules` や import hook で、import の結果を差し替えうる。
    replaces_modules: bool,
    /// `sys.path` や作業ディレクトリで、import の探索先を変えうる。
    changes_search_path: bool,
}

impl<'a> Caller<'a> {
    /// 受け手が、束縛し直さない import の束縛なら、そのモジュールの完全な名前。
    fn receiver(&self, receiver: Option<Node<'_>>) -> Option<&'a str> {
        let receiver = ungroup(receiver?);
        if receiver.kind() != "identifier" {
            return None;
        }
        self.imports
            .get(receiver.utf8_text(self.source).ok()?)
            .copied()
    }

    /// `module` が workspace の外のモジュールで、消した関数を持ちえないと証明できるか。
    fn proves_external(&self, module: &str) -> bool {
        let name = module.split('.').next().unwrap_or(module);
        // `__main__` は実行したファイルで、`builtins` には利用者が関数を足しうる。
        if name.starts_with('_') || name == "builtins" {
            return false;
        }
        let may_be_local = if is_python_standard_library(name) {
            self.workspace.had_visible_module(name, self.file)
        } else {
            self.changes_search_path || self.workspace.may_define_module(name)
        };
        !self.replaces_modules && !may_be_local && self.import_roots.proves_external(module)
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

fn operations<'a>(
    name: &str,
    aliases: &'a HashMap<&str, HashSet<Operation>>,
) -> impl Iterator<Item = Operation> + 'a {
    Operation::named(name)
        .into_iter()
        .chain(aliases.get(name).into_iter().flatten().copied())
}

#[derive(Clone, Copy)]
enum Form<'a> {
    Name,
    Member(Option<&'a str>),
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
            ("numpy", "lib/numpy_extra.py", false),
            ("numpy", "web/numpy.js", false),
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
            ("getattr(x, f'{a}_b')", "1/1: caller.py:0 dynamic"),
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
