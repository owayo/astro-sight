//! 変えた関数に import で付けた別名の利用を、閉包の追加義務として集める (Issue #163・#869)。
//!
//! 変えた関数の参照は綴りで集めるので、別名の利用は入らない。別名を付けたファイルごとに、import の先が変えた関数で
//! ありうるかを確かめ、別名の利用を全部集める。集め切れるか決められないファイルがあれば閉じない。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::num::NonZeroUsize;
use std::path::Path;
use std::rc::Rc;

use lru::LruCache;
use tree_sitter::{Node, Point};

use super::{
    ApiClosureCaches, ImportSite, ModifiedClosureInput, ParsedRefFile, RefImportRole, bare_name,
    git_show_blob, parsed_ref_file_shared, ref_import_role, ref_name_node, ts_import_alias,
};
use crate::commands::api_changes::python_function_owner::ChangedFunction;
use crate::engine::impact::import_aliases::{self, Changed, ParsedFile, Sources, Uses};
use crate::engine::refs::detect_source_lang;
use crate::language::{LangId, identifier_prefilter_pattern, normalize_identifier};
use crate::models::reference::{RefKind, SymbolReference};

mod by_position;
mod by_spelling;
mod python;

/// 別名の利用 1 件。
#[derive(Clone)]
pub(super) struct AliasedUse {
    pub(super) local_name: String,
    pub(super) reference: SymbolReference,
}

impl AliasedUse {
    pub(super) fn new(path: &str, node: Node<'_>, source: &[u8]) -> Self {
        let position = node.start_position();
        Self {
            local_name: node.utf8_text(source).unwrap_or_default().to_owned(),
            reference: SymbolReference {
                path: path.to_owned(),
                line: position.row,
                column: position.column,
                context: None,
                kind: Some(RefKind::Reference),
                confidence: None,
            },
        }
    }
}

/// 集めた利用のほかから、別名を使える所。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Reach {
    #[default]
    Nowhere,
    /// マクロの展開か `include!` で、別名を付けたファイルの中に移る名前。
    Expansion,
    Anywhere,
}

/// 変えた関数に付けた別名。
struct Alias {
    path: String,
    local: String,
    reach: Reach,
}

/// 変えた関数に付けた別名と、その利用。
#[derive(Default)]
pub(super) struct Aliases {
    pub(super) uses: Vec<AliasedUse>,
    /// ほかのファイルから使える言語 (Python・Rust・Zig) の別名。どれも、変えた関数と同じ言語のファイルにある。
    names: Vec<Alias>,
}

/// 1 回の検出の中で使い回す証拠。変えた関数の数だけ、同じファイルを調べ直さない。
#[derive(Default)]
pub(super) struct AliasCache {
    /// 別名 → 同じ綴りの参照。読めないファイルがあれば `None`。
    references: HashMap<String, Option<Rc<Vec<SymbolReference>>>>,
    /// 索引の名前に付けた別名を、`references` にまとめて入れたか。
    is_loaded: bool,
    /// import の先を確かめるために読んだファイル。
    sources: Option<LruCache<String, Option<ParsedFile>>>,
    /// 別名を付けたファイル → その中の別名の利用。
    python: HashMap<String, Rc<python::FileAliases>>,
    by_position: HashMap<String, Rc<by_position::FileAliases>>,
    by_spelling: HashMap<String, Rc<by_spelling::FileAliases>>,
    /// 変えたファイル → [`Importer::may_follow_old_place`]。
    moved: HashMap<String, bool>,
    /// Rust のファイルを取り込む `include!` の引数。
    rust_includes: Option<Option<Rc<Vec<String>>>>,
}

impl AliasCache {
    fn sources<'a>(&'a mut self, dir: &'a str) -> Sources<'a> {
        let capacity = NonZeroUsize::new(16).expect("cache size is non-zero");
        let parsed = self.sources.get_or_insert_with(|| LruCache::new(capacity));
        Sources::new(Path::new(dir), parsed)
    }
}

/// 変えた関数と同じ名前に、別名を付けて import するファイル。
struct Importer<'a> {
    input: &'a ModifiedClosureInput<'a>,
    target_lang: LangId,
    path: &'a str,
    file: Rc<ParsedRefFile>,
    /// 別名を付けた名前の位置。
    imports: Vec<&'a SymbolReference>,
}

impl Importer<'_> {
    fn root(&self) -> Node<'_> {
        self.file.tree.root_node()
    }

    fn name(&self, import: &SymbolReference) -> Option<Node<'_>> {
        let bare = bare_name(self.input.name);
        ref_name_node(&self.file, bare, import.line, import.column)
    }

    /// Kotlin・PHP・Zig の `import` が変えた関数を取り込みうるなら、それを使える位置。
    fn uses_of(&self, import: &SymbolReference, caches: &mut ApiClosureCaches) -> Option<Uses> {
        let input = self.input;
        let changed = Changed::callable(
            self.target_lang,
            input.target_new_path,
            identifier_prefilter_pattern(bare_name(input.name)),
            // Zig の関数の名前には、囲む型が付かない。
            (self.target_lang != LangId::Zig).then(|| input.name.contains('.')),
            input.signatures,
        );
        let mut sources = caches.import_aliases.sources(input.dir);
        let name = (Point::new(import.line, import.column), 0);
        let (root, source) = (self.root(), &self.file.source);
        let mut uses = None;
        import_aliases::read(root, source, self.file.lang_id, [name], |import, _| {
            uses = import.uses(self.path, &changed, &mut sources);
            Vec::new()
        });
        uses
    }

    /// 変えたファイルのパスか、`package`・`namespace` の行も変わっているか。今の場所と合わない import は、前の場所で
    /// 変えた関数を指していたかもしれない。
    fn may_follow_old_place(&self, caches: &mut ApiClosureCaches) -> bool {
        let input = self.input;
        let path = input.target_new_path;
        if let Some(found) = caches.import_aliases.moved.get(path) {
            return *found;
        }
        let old_path = input.moved_from.or_else(|| {
            let mut files = input.diff_files.iter();
            files
                .find(|file| file.new_path == path)
                .map(|file| file.old_path.as_str())
        });
        let found = old_path != Some(path)
            || git_show_blob(input.dir, input.base, path)
                .zip(parsed_ref_file_shared(input.dir, path, caches))
                .is_none_or(|(old, new)| place_lines(&old) != place_lines(&new.source));
        caches.import_aliases.moved.insert(path.to_owned(), found);
        found
    }
}

/// パッケージか名前空間を宣言しうる行。
fn place_lines(source: &[u8]) -> Vec<&[u8]> {
    source
        .split(|byte| *byte == b'\n')
        .map(<[u8]>::trim_ascii)
        .filter(|line| line.starts_with(b"package") || line.starts_with(b"namespace"))
        .collect()
}

impl Aliases {
    /// `refs` の中の、別名を付けた import を調べる。利用を全部見られると言えなければ `None`。`has_rivals` は、同じ名前の
    /// 定義がほかにもあるか。
    pub(super) fn collect(
        input: &ModifiedClosureInput<'_>,
        refs: &[SymbolReference],
        target_lang: Option<LangId>,
        python_function: Option<&ChangedFunction>,
        has_rivals: bool,
        caches: &mut ApiClosureCaches,
    ) -> Option<Self> {
        let bare = bare_name(input.name);
        let mut importers: BTreeMap<&str, Vec<&SymbolReference>> = BTreeMap::new();
        for reference in refs {
            if reference.kind != Some(RefKind::Definition)
                && ref_import_role(input.dir, reference, bare, caches)
                    == Some(RefImportRole::Aliased)
            {
                let imports = importers.entry(&reference.path).or_default();
                imports.push(reference);
            }
        }
        let mut found = Self::default();
        let mut ts_imports = Vec::new();
        for (path, imports) in importers {
            let target_lang = target_lang?;
            let file = parsed_ref_file_shared(input.dir, path, caches)?;
            let lang = file.lang_id;
            if is_unrelated_language(lang, target_lang) {
                continue;
            }
            let importer = Importer {
                input,
                target_lang,
                path,
                file,
                imports,
            };
            // メソッドは、Kotlin の object と Java の static、Zig の型のものだけ import できる。
            let is_member = input.name.contains('.');
            match (lang, target_lang) {
                (LangId::Javascript | LangId::Typescript | LangId::Tsx, _) => {
                    ts_imports.extend(importer.imports);
                }
                _ if !matches!(input.kind, "function" | "method") => return None,
                // 型スタブの関数は、実装のファイルを指す import とも対になる。
                (LangId::Python, LangId::Python) if is_member || python_function.is_some() => {
                    python::collect(&importer, python_function, caches, &mut found)?;
                }
                (LangId::Kotlin, LangId::Java) if has_rivals => return None,
                (LangId::Kotlin, LangId::Kotlin | LangId::Java) => {
                    by_position::collect(&importer, caches, &mut found)?;
                }
                (LangId::Php, LangId::Php) if !is_member => {
                    by_position::collect(&importer, caches, &mut found)?;
                }
                (LangId::Zig, LangId::Zig) => {
                    by_spelling::collect(&importer, caches, &mut found)?;
                }
                (LangId::Rust, LangId::Rust) if !is_member => {
                    by_spelling::collect(&importer, caches, &mut found)?;
                }
                // C ABI などで別の言語の関数を取り込む import は、先を確かめられない。
                _ => return None,
            }
        }
        if !ts_imports.is_empty() {
            let calls = ts_import_alias::collect(input, &ts_imports, caches)?;
            found.uses.extend(calls);
        }
        Some(found)
    }

    /// 集めた利用のほかに、別名を使うかもしれない所があるか。リポジトリを走査するので、ほかの条件がそろってから
    /// 呼ぶ。
    pub(super) fn may_be_used_elsewhere(
        &self,
        input: &ModifiedClosureInput<'_>,
        caches: &mut ApiClosureCaches,
    ) -> bool {
        // 別名 → 使える所と、その別名を付けたファイル。
        let mut locals: BTreeMap<&str, (Reach, Vec<&str>)> = BTreeMap::new();
        for alias in &self.names {
            let (reach, importers) = locals.entry(&alias.local).or_default();
            *reach = alias.reach.max(*reach);
            importers.push(&alias.path);
        }
        let lang_of = |path: &str| detect_source_lang(&Path::new(input.dir).join(path));
        let lang = lang_of(input.target_new_path);
        locals.into_iter().any(|(local, (reach, importers))| {
            if reach == Reach::Nowhere {
                return false;
            }
            let Some(references) = alias_references(local, input, caches) else {
                return true;
            };
            references
                .chunk_by(|left, right| left.path == right.path)
                .filter(|references| lang_of(&references[0].path) == lang)
                .any(|references| {
                    // 同じ別名を付けたファイルの利用は、そのファイルで集めてある。
                    let is_importer = importers.contains(&references[0].path.as_str());
                    let mut references = references
                        .iter()
                        .filter(|reference| reference.kind != Some(RefKind::Definition));
                    if lang == Some(LangId::Python) {
                        references.any(|reference| {
                            python::may_use(input.dir, local, is_importer, reference, caches)
                        })
                    } else {
                        !is_importer
                            && references.any(|reference| {
                                let dir = input.dir;
                                by_spelling::may_use(
                                    dir, local, reach, &importers, reference, caches,
                                )
                            })
                    }
                })
        })
    }
}

/// `importer` の言語の import が、`target` の言語の関数を取り込めないと言えるか。コンパイルする言語の関数は、生成した
/// モジュール (wasm-bindgen や Kotlin/JS など) から取り込めるので、言語だけでは決めない。
fn is_unrelated_language(importer: LangId, target: LangId) -> bool {
    let is_script = matches!(
        target,
        LangId::Python
            | LangId::Php
            | LangId::Ruby
            | LangId::Bash
            | LangId::Javascript
            | LangId::Typescript
            | LangId::Tsx
    );
    is_script && !importer.can_reference_definition_in(target)
}

/// 別名と同じ綴りの参照。読めないファイルがあれば `None`。
fn alias_references(
    local: &str,
    input: &ModifiedClosureInput<'_>,
    caches: &mut ApiClosureCaches,
) -> Option<Rc<Vec<SymbolReference>>> {
    if let Some(found) = caches.import_aliases.references.get(local) {
        return found.clone();
    }
    let mut names = BTreeSet::from([local.to_owned()]);
    // 変えた関数の数だけ走査しないよう、索引の名前に付けた別名を、最初の 1 回でまとめて探す。
    if !std::mem::replace(&mut caches.import_aliases.is_loaded, true) {
        for name in input.index.names() {
            let references = input.index.refs_for(name).unwrap_or_default();
            let aliases = references.iter().filter_map(|reference| {
                let line = reference.context.as_deref()?;
                (line.contains(" as ") || line.contains("@import"))
                    .then(|| shareable_alias(input.dir, reference, name, caches))?
            });
            names.extend(aliases);
        }
    }
    let names: Vec<_> = names.into_iter().collect();
    let service = crate::service::AppService::new();
    let results = service.find_symbol_references_batch(&names, input.dir, None);
    let cache = &mut caches.import_aliases.references;
    cache.extend(names.into_iter().map(|name| (name, None)));
    for result in results.unwrap_or_default() {
        if result.failed_files == 0 {
            cache.insert(result.symbol, Some(Rc::new(result.references)));
        }
    }
    cache.get(local).cloned().flatten()
}

/// ほかのファイルからも使える別名を付ける言語で、`name` に別名を付けた import の位置なら、その別名。
fn shareable_alias(
    dir: &str,
    reference: &SymbolReference,
    name: &str,
    caches: &mut ApiClosureCaches,
) -> Option<String> {
    let file = parsed_ref_file_shared(dir, &reference.path, caches)?;
    if !matches!(file.lang_id, LangId::Python | LangId::Rust | LangId::Zig) {
        return None;
    }
    let node = ref_name_node(&file, name, reference.line, reference.column)?;
    let ImportSite::Aliased(alias) = super::import_site_at(node, &file.source, name) else {
        return None;
    };
    let alias = alias.utf8_text(&file.source).ok()?;
    Some(normalize_identifier(file.lang_id, alias).into_owned())
}

/// Zig の `const convert = @import("rates.zig").convert;` の、宣言した名前か。
pub(super) fn is_zig_import(
    dir: &str,
    definition: &SymbolReference,
    bare: &str,
    caches: &mut ApiClosureCaches,
) -> bool {
    let is_import = |file: &ParsedRefFile| {
        let local = ref_name_node(file, bare, definition.line, definition.column)?;
        let declaration = local.parent()?;
        let mut cursor = declaration.walk();
        let mut values = declaration.named_children(&mut cursor);
        let name = values.find_map(|value| value.child_by_field_name("member"))?;
        let is_same_name = name.utf8_text(&file.source) == Ok(bare);
        Some(is_same_name && import_aliases::zig_imported_as(name, &file.source) == Some(local))
    };
    parsed_ref_file_shared(dir, &definition.path, caches)
        .is_some_and(|file| is_import(&file) == Some(true))
}
