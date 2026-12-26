//! 公開 API 面の抽出とフィルタ。定義・非 API 要素・実行時入口・qualname 規約による除外を担う。

mod runtime;

use super::*;
use crate::engine::symbols::{JavaOverrideProject, OverrideMethods};

/// API 表示用シグネチャと、同じ parse で抽出した Rust の引数パターン・`const` 比較用証拠。
#[derive(Default)]
pub(crate) struct ExportedFileFacts {
    pub(crate) symbols: ExportedSymbols,
    /// 関数を直接代入した名前と、別の値を受ける同種の名前。クラスの static は区別する。
    bound_functions: HashSet<(String, bool)>,
    indirect_values: HashSet<(String, bool)>,
    /// `symbols` と同じ順の、宣言の開始位置 (行, 列)。
    pub(crate) starts: Vec<(usize, usize)>,
    pub(crate) type_dependencies: Option<super::ts_signature::DependencySnapshot>,
    pub(super) ts_exports: super::ts_export_bindings::Exports,
    rust_parameters: RustParameterContracts,
    /// Rust のとき、`symbols` と同じ順の宣言の文脈 (inline module の経路と cfg の条件)。同じ
    /// ファイルの同じ名前の項目を区別して旧新を組にするのに使う (Issue #282)。
    pub(crate) rust_declarations: Option<Vec<super::RustDeclarationContext>>,
    /// Rust のとき、関数とメソッドの宣言 (非公開を含む) に 2 回以上現れる名前 (Issue #282)。
    pub(crate) rust_shared_callables: HashSet<String>,
}

#[derive(Default)]
struct RustParameterContracts {
    imports: Option<Vec<String>>,
    by_name: std::collections::HashMap<String, Option<Vec<String>>>,
    /// 関数自身の `const` を除いた宣言。同じ qualname が複数あれば `None`。
    const_qualifiers: std::collections::HashMap<
        String,
        Option<crate::engine::rust_signature::RustConstQualifier>,
    >,
}

impl ExportedFileFacts {
    pub(super) fn retained_bindings<'a>(
        &'a self,
        old: &'a Self,
    ) -> impl Iterator<Item = &'a String> {
        old.bound_functions
            .intersection(&self.indirect_values)
            .map(|(name, _)| name)
    }

    pub(crate) fn from_symbols(symbols: ExportedSymbols) -> Self {
        Self {
            symbols,
            ..Self::default()
        }
    }

    /// 一意な qualname と同じ import 環境の下で、通常引数のパターンだけが違う名前。
    pub(crate) fn parameter_pattern_only_names(&self, new: &Self) -> HashSet<String> {
        let (Some(old_imports), Some(new_imports)) =
            (&self.rust_parameters.imports, &new.rust_parameters.imports)
        else {
            return HashSet::new();
        };
        if old_imports != new_imports {
            return HashSet::new();
        }
        let new_signatures: std::collections::HashMap<_, _> = new
            .symbols
            .iter()
            .map(|(name, _, signature)| (name.as_str(), signature.as_str()))
            .collect();
        self.symbols
            .iter()
            .filter_map(|(name, _, signature)| {
                let old = self.rust_parameters.by_name.get(name)?.as_ref()?;
                let current = new.rust_parameters.by_name.get(name)?.as_ref()?;
                (old == current
                    && new_signatures
                        .get(name.as_str())
                        .is_some_and(|new| *new != signature))
                .then(|| name.clone())
            })
            .collect()
    }

    /// 一意な qualname と同じ import 環境の下で、関数に `const` を足しただけの名前。
    ///
    /// 宣言の比較で候補が見つかったときだけ、`sources` で旧新のソースを読み直し、宣言に
    /// 現れる名前の同じファイルの宣言を比べる (多くの変更ファイルでは読み直さない)。
    pub(crate) fn const_addition_names(
        &self,
        new: &Self,
        sources: impl FnOnce() -> Option<super::source_pair::OldNewSources>,
    ) -> HashSet<String> {
        let (Some(old_imports), Some(new_imports)) =
            (&self.rust_parameters.imports, &new.rust_parameters.imports)
        else {
            return HashSet::new();
        };
        if old_imports != new_imports {
            return HashSet::new();
        }
        let candidates: Vec<_> = self
            .rust_parameters
            .const_qualifiers
            .iter()
            .filter_map(|(name, old)| {
                let old = old.as_ref()?;
                let current = new.rust_parameters.const_qualifiers.get(name)?.as_ref()?;
                current
                    .header_only_adds_const_to(old)
                    .then_some((name, old, current))
            })
            .collect();
        if candidates.is_empty() {
            return HashSet::new();
        }
        let Some(sources) = sources() else {
            return HashSet::new();
        };
        let Some((old_tree, new_tree)) = sources.parse_pair(crate::language::LangId::Rust) else {
            return HashSet::new();
        };
        let (Some(old_items), Some(new_items)) = (
            crate::engine::rust_signature::RustFileItems::new(old_tree.root_node(), &sources.old),
            crate::engine::rust_signature::RustFileItems::new(new_tree.root_node(), &sources.new),
        ) else {
            return HashSet::new();
        };
        candidates
            .into_iter()
            .filter(|(_, old, current)| current.only_adds_const_to(&new_items, old, &old_items))
            .map(|(name, _, _)| name.clone())
            .collect()
    }
}

/// シンボルの宣言にあたる Rust の関数ノード。宣言の名前がシンボル名と違えば `None`。
fn rust_function_node_for_symbol<'tree>(
    sym: &Symbol,
    root: tree_sitter::Node<'tree>,
    source: &[u8],
) -> Option<tree_sitter::Node<'tree>> {
    if !matches!(sym.kind, SymbolKind::Function | SymbolKind::Method) {
        return None;
    }
    let start = tree_sitter::Point {
        row: sym.range.start.line,
        column: sym.range.start.column,
    };
    let end = tree_sitter::Point {
        row: sym.range.end.line,
        column: sym.range.end.column,
    };
    let mut node = root.descendant_for_point_range(start, end)?;
    for _ in 0..64 {
        if matches!(node.kind(), "function_item" | "function_signature_item") {
            let name = node.child_by_field_name("name")?.utf8_text(source).ok()?;
            if crate::language::normalize_identifier(crate::language::LangId::Rust, name)
                != crate::language::normalize_identifier(crate::language::LangId::Rust, &sym.name)
            {
                return None;
            }
            return Some(node);
        }
        node = node.parent()?;
    }
    None
}

/// qualname (`Container.method`) から末尾セグメントのみを抜き出す。
/// `a.b.c` → `c`、`foo` → `foo`。
pub(crate) fn bare_name(qualname: &str) -> &str {
    qualname.rsplit('.').next().unwrap_or(qualname)
}

/// 旧 blob の公開面と Rust の引数パターン比較用証拠を、同じ parse から抽出する。
pub(crate) fn extract_exported_file_facts_from_git(
    base_blobs: &crate::commands::git_input::GitBlobBatch,
    java: JavaOverrideProject<'_>,
    file_path: &str,
    strip_internal: &super::ts_strip_internal::StripInternal,
) -> Option<ExportedFileFacts> {
    // テストファイル配下のシンボルは API 差分検出の対象外。
    // (api.rm の base 側比較もテストファイルからは行わない)
    if is_test_path(std::path::Path::new(file_path)) {
        return Some(ExportedFileFacts::default());
    }
    // 旧版は常駐 `git cat-file --batch` で読む (ファイルごとの `git show` 起動を避ける)。
    // revision / path の検証と取得失敗時の None は git_show_blob と同一。
    let old_source = base_blobs.read(file_path)?;
    extract_exported_file_facts_from_source(
        file_path,
        &old_source,
        true,
        strip_internal,
        Some(java),
    )
}

/// 与えられた旧側ソースから export シンボル一覧を抽出する。
///
/// `extract_exported_file_facts_from_git` のフォールバックとして、`--diff-file` の削除 hunk から
/// 復元した旧ソースを直接渡す経路で使う。test path 判定とフィルタは git 経路と同一。
pub(crate) fn extract_exported_symbols_from_source(
    file_path: &str,
    source: &[u8],
) -> Option<ExportedSymbols> {
    extract_exported_symbols_from_source_with(
        file_path,
        source,
        &super::ts_strip_internal::StripInternal::disabled(),
    )
}

/// [`extract_exported_symbols_from_source`] で、TS の `stripInternal` の設定も当てる。
/// 削除ファイルの旧ソースの公開シンボルと、Rust なら宣言の文脈 (`symbols` と同じ順。inline
/// module の経路を出力に添えるのに使う。Issue #282)。
pub(crate) fn extract_deleted_exported_facts(
    file_path: &str,
    source: &[u8],
    strip_internal: &super::ts_strip_internal::StripInternal,
) -> Option<(ExportedSymbols, Option<Vec<super::RustDeclarationContext>>)> {
    extract_deleted_facts_with_java(file_path, source, strip_internal, None)
}

pub(super) fn extract_deleted_facts_with_java(
    file_path: &str,
    source: &[u8],
    strip_internal: &super::ts_strip_internal::StripInternal,
    java: Option<JavaOverrideProject<'_>>,
) -> Option<(ExportedSymbols, Option<Vec<super::RustDeclarationContext>>)> {
    let rust = crate::language::LangId::from_path(camino::Utf8Path::new(file_path)).ok()
        == Some(crate::language::LangId::Rust);
    let facts =
        extract_exported_file_facts_from_source(file_path, source, rust, strip_internal, java)?;
    Some((facts.symbols, facts.rust_declarations))
}

pub(crate) fn extract_exported_symbols_from_source_with(
    file_path: &str,
    source: &[u8],
    strip_internal: &super::ts_strip_internal::StripInternal,
) -> Option<ExportedSymbols> {
    extract_exported_file_facts_from_source(file_path, source, false, strip_internal, None)
        .map(|facts| facts.symbols)
}

fn extract_exported_file_facts_from_source(
    file_path: &str,
    source: &[u8],
    collect_metadata: bool,
    strip_internal: &super::ts_strip_internal::StripInternal,
    java: Option<JavaOverrideProject<'_>>,
) -> Option<ExportedFileFacts> {
    if is_test_path(std::path::Path::new(file_path)) {
        return Some(ExportedFileFacts::default());
    }
    let utf8_path = camino::Utf8Path::new(file_path);
    let lang_id = parser::detect_lang(utf8_path, source).ok()?;
    // 旧版の `stripInternal` の判定を決められなかったファイルは、残すと決めた項目の `@internal` を
    // 読まない (Issue #288。位置は変わらない)。
    let view = strip_internal.view(true, file_path, lang_id, source);
    let source: &[u8] = &view;
    let tree = parser::parse_source(source, lang_id).ok()?;
    let root = tree.root_node();

    let syms = crate::engine::symbols::extract_symbols(root, source, lang_id).ok()?;
    // Rust の `impl Trait for Type` 配下のメソッドは trait の実装事実であり、独立した
    // 公開 API item ではない。module 移動など実体は維持したままの変更でも api.add / api.rm
    // に誤計上されるのを避けるため、API 変更検出でも trait impl メソッドを除外する。
    // 旧側を読む経路は API 変更検出 (api.rm 比較) のみで使われる。
    // dead-code は最新コミット側だけを見るため framework entrypoint の除外は不要。
    let context = ExportSurfaceContext::new(
        &syms,
        root,
        source,
        lang_id,
        true,
        false,
        Some(file_path),
        java,
    )
    // 旧版のソースは base の版の設定で判定する (Issue #287)。
    .with_strip_internal(strip_internal.applies_old(file_path, lang_id, source));
    Some(filter_exported_with_metadata(
        &syms,
        &context,
        collect_metadata,
    ))
}

#[cfg(test)]
pub(crate) fn extract_exported_symbols_from_file_inner(
    dir: &str,
    file_path: &str,
    exclude_trait_impls: bool,
    exclude_framework_entrypoints: bool,
) -> Option<ExportedSymbols> {
    extract_exported_symbols_from_file_inner_with_lang(
        dir,
        file_path,
        exclude_trait_impls,
        exclude_framework_entrypoints,
    )
    .map(|(_, syms)| syms)
}

#[cfg(test)]
pub(crate) fn extract_exported_symbols_from_file_inner_with_lang(
    dir: &str,
    file_path: &str,
    exclude_trait_impls: bool,
    exclude_framework_entrypoints: bool,
) -> Option<ExportedSymbolsWithLang> {
    // diff から得た file_path は信頼境界外。`../etc/passwd` 等のトラバーサルや絶対パスを
    // 拒否し、workspace 外のファイルを誤って読まないようにする。
    if !crate::engine::impact::is_safe_diff_path(file_path) {
        return None;
    }
    let full_path = std::path::Path::new(dir).join(file_path);
    let utf8_path = camino::Utf8Path::new(full_path.to_str()?);
    let source = parser::read_file(utf8_path).ok()?;
    let lang_id = parser::detect_lang(utf8_path, &source).ok()?;

    // lexer-only 言語 (現状 Xojo) は tree-sitter を持たないため、lexer 経由で
    // export 相当のシンボルを抽出する。
    if let crate::language::DetectedLang::LexerOnly(lexer_lang) = lang_id.detected() {
        return Some((
            lang_id,
            crate::engine::lexer::extract_exported_symbols(
                &source,
                lexer_lang,
                exclude_framework_entrypoints,
            ),
        ));
    }

    let tree = parser::parse_source(&source, lang_id).ok()?;
    let root = tree.root_node();

    let syms = crate::engine::symbols::extract_symbols(root, &source, lang_id).ok()?;
    Some((
        lang_id,
        filter_exported_symbols(
            &syms,
            root,
            &source,
            lang_id,
            exclude_trait_impls,
            exclude_framework_entrypoints,
            Some(file_path),
        ),
    ))
}

/// 公開面の判定中にファイル単位で共有する不変情報。
///
/// 各除外規則はこの情報と1シンボルだけを参照する純粋な述語として分離する。
/// 規則ごとに異なる `exclude_framework_entrypoints` の適用条件は、過去の誤検出を
/// 防ぐため一律化せず個別に保持する。
pub(crate) struct ExportSurfaceContext<'tree, 'source> {
    root: tree_sitter::Node<'tree>,
    source: &'source [u8],
    lines: Vec<&'source str>,
    lang_id: crate::language::LangId,
    exclude_trait_impls: bool,
    exclude_framework_entrypoints: bool,
    file_path: Option<&'source str>,
    containers: Vec<&'source Symbol>,
    overrides: OverrideMethods,
    /// Rust の関連定数の owner 候補 (型宣言 / trait / impl ブロック)。Rust 以外では空。
    rust_const_owners: Vec<&'source Symbol>,
    /// Python のファイル単位の facts と、それから求めた、unittest と pytest が既定の規約で
    /// 集めるか名前で呼ぶと同じファイルの中で言える定義。dead-code の経路だけで作る
    /// (facts はモジュールをまたぐ判定に渡す)。
    python_tests: Option<(
        crate::engine::symbols::PythonModuleFacts,
        crate::engine::symbols::PythonTestEntrypoints,
    )>,
    python_export_policy: Option<crate::engine::symbols::PythonModuleExportPolicy>,
    /// Python のデコレータの別名を解決する import の索引。名前を書いたままでは登録と
    /// 決まらないデコレータが現れたときに 1 回だけ作る。
    python_decorator_imports: std::cell::OnceCell<crate::engine::symbols::PythonDecoratorImports>,
    /// TS の `stripInternal`: `@internal` の宣言とメンバーを宣言ファイルから消す (Issue #274)。
    strip_internal: bool,
    /// Rust の外へ名前で出す属性を付けた関数と static の開始位置 (Issue #394)。dead-code の経路だけで
    /// 作り、ほかの経路と Rust 以外では空。
    rust_extern_items: HashSet<(usize, usize)>,
    named_exports: crate::engine::symbols::NamedExports,
}

impl<'tree, 'source> ExportSurfaceContext<'tree, 'source> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        syms: &'source [Symbol],
        root: tree_sitter::Node<'tree>,
        source: &'source [u8],
        lang_id: crate::language::LangId,
        exclude_trait_impls: bool,
        exclude_framework_entrypoints: bool,
        file_path: Option<&'source str>,
        java: Option<JavaOverrideProject<'_>>,
    ) -> Self {
        let source_str = std::str::from_utf8(source).unwrap_or("");
        let lines = source_str.lines().collect();

        // 同名別メソッドを区別するため、class/struct/trait/interface/enum/union を収集する。
        // メソッド/関数の範囲を内包する最も内側の要素を qualname に使う。
        let containers = syms
            .iter()
            .filter(|sym| {
                matches!(
                    sym.kind,
                    SymbolKind::Class
                        | SymbolKind::Struct
                        | SymbolKind::Trait
                        | SymbolKind::Interface
                        | SymbolKind::Enum
                        | SymbolKind::Union
                )
            })
            .collect();
        // 関数 / メソッドの container (`symbols::assign_enclosing_containers`) と同じ候補集合。
        // impl ブロック (kind = Type) を含めないと `impl A { pub const KIND }` の owner が引けない。
        let rust_const_owners = if lang_id == crate::language::LangId::Rust {
            syms.iter()
                .filter(|sym| {
                    matches!(
                        sym.kind,
                        SymbolKind::Class
                            | SymbolKind::Struct
                            | SymbolKind::Trait
                            | SymbolKind::Interface
                            | SymbolKind::Enum
                            | SymbolKind::Union
                            | SymbolKind::Type
                    )
                })
                .collect()
        } else {
            Vec::new()
        };

        // Python 限定: unittest (`TestCase` の派生とその基底) と pytest (テストモジュールの
        // `Test*` クラスなど) が集めるテストと、名前で呼ぶ準備・後始末。実行時入口を除外する
        // dead-code の経路だけで、ファイル単位で 1 回作る。
        let python_tests = (exclude_framework_entrypoints
            && lang_id == crate::language::LangId::Python)
            .then(|| {
                let facts = crate::engine::symbols::PythonModuleFacts::collect(root, source);
                let entrypoints = crate::engine::symbols::PythonTestEntrypoints::collect(
                    &facts,
                    file_name_is_pytest_module(file_path),
                );
                (facts, entrypoints)
            });
        // Python の `__all__` 解析は AST 全体を走査するため、シンボルごとではなく
        // ファイル単位で 1 回だけ行う。非 Python では構築しない。
        let python_export_policy = (lang_id == crate::language::LangId::Python)
            .then(|| crate::engine::symbols::python_module_export_policy(root, source));
        // 実行時入口を除外する dead-code の経路だけで、ファイル単位で 1 回作る。
        let rust_extern_items =
            if exclude_framework_entrypoints && lang_id == crate::language::LangId::Rust {
                super::extern_indicator_items(root, source)
            } else {
                HashSet::new()
            };

        Self {
            root,
            source,
            lines,
            lang_id,
            exclude_trait_impls,
            exclude_framework_entrypoints,
            file_path,
            containers,
            overrides: OverrideMethods::for_file(root, source, lang_id, java),
            rust_const_owners,
            python_tests,
            python_export_policy,
            python_decorator_imports: std::cell::OnceCell::new(),
            strip_internal: false,
            rust_extern_items,
            named_exports: Default::default(),
        }
    }

    /// TS の `stripInternal` を当てる (`@internal` の宣言とメンバーを公開の面から除く)。
    pub(crate) fn with_strip_internal(mut self, strip_internal: bool) -> Self {
        self.strip_internal = strip_internal;
        self
    }

    fn is_excluded_before_qualname(&self, sym: &Symbol) -> bool {
        self.is_non_definition(sym) || self.is_non_api_item(sym) || self.is_runtime_entrypoint(sym)
    }

    /// Rust: メソッドのレシーバ型がクレート外から到達できない場合、`pub fn` でも
    /// 外部公開 API ではないと判定する (実効可視性 = min(宣言, 所有型, モジュール))。
    ///
    /// `pub(crate) struct Holder` の inherent impl 内 `pub fn value()` はクレート外から
    /// `Holder` に到達できない以上呼べないが、宣言の `pub` だけを見ていたため
    /// 内部リファクタのたびに blocking な `api.mod` が出て、本当に外部 API を壊した
    /// ときの信号が埋もれていた。
    ///
    /// レシーバ型の宣言が同一ファイルに無い (別ファイルの型への inherent impl)、
    /// 同名の型宣言が複数ある、trait impl である場合は fail-closed で公開扱いを維持する。
    /// モジュール階層と `pub use` 経路の到達性は既存の `rust_public.rs` が別途見る。
    fn rust_owner_type_is_crate_internal(&self, sym: &Symbol, qualname: &str) -> bool {
        if self.lang_id != crate::language::LangId::Rust {
            return false;
        }
        if !matches!(sym.kind, SymbolKind::Method | SymbolKind::Function) {
            return false;
        }
        // bare name (トップレベル関数) はレシーバ型を持たない
        let Some((owner, _)) = qualname.rsplit_once('.') else {
            return false;
        };

        // 型宣言だけを候補にする。`impl Holder` ブロック自体も同名の container として
        // 収集されるが (kind = Type)、`impl` 行に `pub` は書けないため候補に混ぜると
        // すべての inherent impl メソッドが内部扱いに落ちる (過剰抑制)。
        let mut decls = self.containers.iter().filter(|c| {
            c.name == owner
                && matches!(
                    c.kind,
                    SymbolKind::Struct | SymbolKind::Enum | SymbolKind::Union | SymbolKind::Class
                )
        });
        let Some(owner_decl) = decls.next() else {
            return false; // 別ファイルの型 → fail-closed
        };
        if decls.next().is_some() {
            return false; // 同名の型宣言が複数 → fail-closed
        }

        // 可視性は宣言行のテキストではなく AST の `visibility_modifier` で判定する
        // (`pub\nstruct Holder;` や `pub /* c */ struct Holder;` を crate 内部と
        // 誤判定すると、公開 API の変更を取りこぼす false negative になる)。
        // 判定不能なら fail-closed で公開扱いを維持する。
        match crate::engine::symbols::is_rust_declaration_unrestricted_pub(
            self.root,
            self.source,
            &owner_decl.range,
        ) {
            Some(unrestricted_pub) => !unrestricted_pub,
            None => false,
        }
    }

    /// 定義または公開シンボルとして扱えない要素を除外する。
    fn is_non_definition(&self, sym: &Symbol) -> bool {
        if self.exclude_framework_entrypoints
            && matches!(
                self.lang_id,
                crate::language::LangId::Javascript
                    | crate::language::LangId::Typescript
                    | crate::language::LangId::Tsx
            )
            && matches!(sym.kind, SymbolKind::Method | SymbolKind::Function)
        {
            // 外部で実装する関数、実行時に登録するフィールド、識別子以外で呼ぶメソッドは未使用と断定できない。
            let start = tree_sitter::Point::new(sym.range.start.line, sym.range.start.column);
            let end = tree_sitter::Point::new(sym.range.end.line, sym.range.end.column);
            if let Some(node) = self.root.descendant_for_point_range(start, end)
                && match node.kind() {
                    "function_signature" | "field_definition" | "public_field_definition" => true,
                    "method_definition" => node
                        .child_by_field_name("name")
                        .is_none_or(|name| name.kind() != "property_identifier"),
                    _ => false,
                }
            {
                return true;
            }
        }
        // モジュール宣言 (`pub mod foo;`) はファイル構成の整理であり、
        // 公開 API 面としての意味は薄い。dead-code / api.add 両経路で除外する
        // (Rust `mod`, Python の module、他言語の同等表現)。
        if matches!(sym.kind, SymbolKind::Module) {
            return true;
        }
        let is_exported = if !self.exclude_framework_entrypoints
            && self.lang_id == crate::language::LangId::Php
            && sym.kind == SymbolKind::Method
            && let Some(method) = self.root.descendant_for_point_range(
                tree_sitter::Point::new(sym.range.start.line, sym.range.start.column),
                tree_sitter::Point::new(sym.range.end.line, sym.range.end.column),
            )
            && method.kind() == "method_declaration"
            && method.child_by_field_name("body").is_none()
        {
            // interface と抽象メソッドも API 差分では公開契約。未使用の判定からは引き続き外す。
            !method.named_children(&mut method.walk()).any(|c| {
                c.kind() == "visibility_modifier"
                    && c.utf8_text(self.source)
                        .is_ok_and(|v| v.eq_ignore_ascii_case("private"))
            })
        } else if let Some(policy) = &self.python_export_policy {
            crate::engine::symbols::is_python_symbol_exported_with_policy(
                self.root,
                self.source,
                &sym.range,
                policy,
            )
        } else {
            // 宣言を共有するシンボル (分割代入の束縛) は名前ノードで判定する。
            crate::engine::symbols::is_symbol_exported_among(
                self.root,
                self.source,
                self.lang_id,
                sym.identity_range(),
                &self.named_exports,
            )
        };
        if !is_exported {
            return true;
        }
        // pub(crate), pub(super) 等はクレート内部 API なので除外。
        //
        // 可視性は宣言行のテキストではなく AST の `visibility_modifier` で判定する
        // (`rust_owner_type_is_crate_internal` と同じ規約)。旧実装は宣言行に `"pub("` が
        // 含まれるかの**部分一致**だったため、`pub struct S { pub(crate) a: u32 }` のように
        // フィールドだけが制限付きの公開型や、`pub fn to_epub()` のように名前がたまたま
        // `pub(` を含む関数まで公開 API 面から消えていた
        // (api.add / api.rm / api.mod / dead-code の 4 経路が同時に沈黙する)。
        // 判定不能なら fail-closed で公開扱いを維持する。
        if self.lang_id == crate::language::LangId::Rust
            && crate::engine::symbols::is_rust_declaration_restricted_pub(
                self.root,
                self.source,
                &sym.range,
            )
            .unwrap_or(false)
        {
            return true;
        }
        // C/C++ で実関数 body 内にネストした function_definition は、tree-sitter-cpp が
        // マクロ呼び出し (BOOST_FOREACH 等) を関数定義と誤パースした結果であることが多い。
        // 本物のトップレベル関数 / クラスメソッドではないため dead-code / API 変更検出の
        // どちらでも exported シンボルから除外する
        // (Issue #13: api_changes.modified が差分外の BOOST_FOREACH を拾う誤検出対策)。
        if matches!(
            self.lang_id,
            crate::language::LangId::C | crate::language::LangId::Cpp
        ) && matches!(sym.kind, SymbolKind::Function | SymbolKind::Method)
            && crate::engine::symbols::is_cpp_nested_function(self.root, &sym.range)
        {
            return true;
        }
        // C/C++ の前方宣言・opaque tag (本体を持たない struct/class/enum) は「定義」ではなく
        // 宣言であり、dead-code (未使用定義検出) や API 変更の対象にすべきではない。
        // `typedef struct st_mysql MYSQL;` の st_mysql (外部ライブラリの不透明構造体タグ) を
        // dead 誤検出する問題への対応 (Issue #11)。
        if matches!(
            self.lang_id,
            crate::language::LangId::C | crate::language::LangId::Cpp
        ) && matches!(
            sym.kind,
            SymbolKind::Struct | SymbolKind::Class | SymbolKind::Enum
        ) && crate::engine::symbols::is_cpp_forward_declaration(self.root, &sym.range)
        {
            return true;
        }

        false
    }

    /// 公開されていても独立したAPI要素として扱わないメンバーを除外する。
    fn is_non_api_item(&self, sym: &Symbol) -> bool {
        // Rust の `impl Trait for Type` 配下のメソッドは除外する。
        //   - dead-code 判定: trait dispatch 経由で呼ばれるため cross-file refs で caller を
        //     追跡できず、偽陽性になる。
        //   - API 変更検出: trait メソッドの実装は公開 item ではなく実装事実のため、個別の
        //     `on_ref` / `default` 等を api.add / api.rm にしない。必要であれば `impl Trait
        //     for Type` 単位で差分を扱うべきで、メソッド単位では扱わない。
        if self.exclude_trait_impls
            && self.lang_id == crate::language::LangId::Rust
            && crate::engine::symbols::is_trait_impl_method_rust(self.root, &sym.range)
        {
            return true;
        }
        // Kotlin/Java/Swift/TS/C# の `override` メソッドは親 interface/class の
        // メソッドを実装しているため、親型経由（Android の Listener callback 等）
        // で呼ばれる。cross-file refs では caller を追跡できず dead-code / api.add/rm
        // のいずれでも偽陽性になるため除外する。
        if self.exclude_trait_impls
            && matches!(sym.kind, SymbolKind::Method | SymbolKind::Function)
            && self
                .overrides
                .contains(self.root, self.source, self.lang_id, &sym.range)
        {
            return true;
        }
        // Rust の trait 本体で宣言されたメソッド (必須 / default) は trait 契約の一部。
        // API 差分では削除・シグネチャ変更を検出する一方、dead-code (実行時入口を除外する
        // 経路) では「未参照の実装」として扱わない。実装側は trait impl として別途除外済みで、
        // 契約メソッドの要否は trait 単位で決まる (呼び出しが下流クレートにしか無いことも多い)。
        if self.exclude_framework_entrypoints
            && self.lang_id == crate::language::LangId::Rust
            && crate::engine::symbols::is_rust_trait_declared_method(self.root, &sym.range)
        {
            return true;
        }
        // TS/JS の `constructor` メソッドは `new ClassName(...)` 構文で暗黙的に呼び出される。
        // 識別子レベルの cross-file refs では `constructor` 名を探しても見つからず、
        // クラスが利用されていても dead 判定される。クラス自体の dead 判定で十分なので、
        // constructor を独立した API/dead 候補から除外する。
        if matches!(sym.kind, SymbolKind::Method)
            && sym.name == "constructor"
            && matches!(
                self.lang_id,
                crate::language::LangId::Typescript
                    | crate::language::LangId::Tsx
                    | crate::language::LangId::Javascript
            )
        {
            return true;
        }
        // TypeScript のアクセサ (`get`・`set`) は、型の読み書きを持つプロパティとしてクラスの公開の
        // 形 (クラスの signature) に入る (Issue #286)。API 差分では別のメソッドとして数えない
        // (二重に報告しない)。dead-code の経路 (実行時入口を除外する) では従来どおり候補にする。
        if !self.exclude_framework_entrypoints
            && matches!(sym.kind, SymbolKind::Method)
            && matches!(
                self.lang_id,
                crate::language::LangId::Typescript | crate::language::LangId::Tsx
            )
            && super::ts_class_api::is_accessor_symbol(sym, self.root)
        {
            return true;
        }

        false
    }

    /// フレームワークやテストランナーが動的に呼ぶ実行時入口を除外する。
    ///
    /// この関数の入口で `exclude_framework_entrypoints` を一律適用してはいけない。
    /// PHPUnit・TS/JS constructor・Flyway はAPI差分でも除外する一方、Laravelなどは
    /// dead-code 経路だけで除外する必要がある。
    fn is_runtime_entrypoint(&self, sym: &Symbol) -> bool {
        // PHPUnit 規約のテストメソッド / テストクラス。PHP 限定。
        // `public function testXxx`, `setUp`, `tearDown`, `setUpBeforeClass`,
        // `tearDownAfterClass`, および `*Test` / `*TestCase` / `*IntegrationTest` /
        // `*FeatureTest` クラスは PHPUnit のランナーから自動で呼ばれる規約的シンボルで、
        // 識別子レベルの cross-file ref は発生しないが dead でもない。
        if is_phpunit_test_symbol(&sym.name, sym.kind, self.lang_id) {
            return true;
        }
        // PHP 擬似 enum (Java enum 風 static factory) パターン。PHP 限定。
        // `public static function FOO(): self { return new self('FOO'); }` 形式は
        // Laravel / DDD 系の AbstractValueObject 系で大量に存在し、
        // migration の文字列リテラル / DB 列値 / annotation reflection 経由で
        // 利用されるが識別子レベルの cross-file refs では caller が追跡できない。
        // dead-code の framework_entrypoints 除外と同じ意味合いで除外する。
        if self.exclude_framework_entrypoints
            && self.lang_id == crate::language::LangId::Php
            && matches!(sym.kind, SymbolKind::Method)
            && crate::engine::symbols::is_php_pseudo_enum_method(
                self.root,
                self.source,
                &sym.range,
                &sym.name,
            )
        {
            return true;
        }
        // PHP の runtime annotation (`@TypeItem`, `@Route`, `@DataProvider`, `@dataProvider` 等) が
        // docstring に付いているメソッド / クラスは reflection 経由で動的に呼ばれるため
        // dead-code 候補から除外する。
        // PHP 8 の属性 (`#[Route]` / `#[Test]`) も docblock と同じ規則で判定する。
        if self.exclude_framework_entrypoints
            && self.lang_id == crate::language::LangId::Php
            && matches!(sym.kind, SymbolKind::Method | SymbolKind::Class)
            && (sym
                .doc
                .as_deref()
                .is_some_and(crate::engine::symbols::php_doc_has_runtime_annotation)
                || crate::engine::symbols::php_declaration_has_runtime_attribute(
                    self.root,
                    self.source,
                    &sym.range,
                ))
        {
            return true;
        }
        // Python のフレームワーク登録デコレータ (Typer / Click / FastAPI / Flask /
        // pytest / Pydantic 等) で装飾された関数 / メソッド / クラスは、フレームワーク内部
        // レジストリ経由で呼び出されるため識別子レベルの cross-file refs では
        // caller を追跡できない。dead-code 判定では偽陽性源になるため除外する。
        if self.exclude_framework_entrypoints
            && self.lang_id == crate::language::LangId::Python
            && matches!(
                sym.kind,
                SymbolKind::Method | SymbolKind::Function | SymbolKind::Class
            )
            && crate::engine::symbols::has_framework_entrypoint_decorator_python(
                self.root,
                self.source,
                &sym.range,
                &self.python_decorator_imports,
            )
        {
            return true;
        }
        // JS/TS のフレームワーク DSL コールバック (WXT defineContentScript /
        // defineBackground、Vue defineComponent、Vite/Nuxt defineConfig 等) の
        // 引数オブジェクトメソッド (`main()`, `setup()` 等) は、フレームワーク内部
        // からビルド時連結で呼び出されるため識別子レベルの cross-file refs では
        // caller を追跡できない (Issue 2026-05-14-wxt-defineContentScript-main)。
        if self.exclude_framework_entrypoints
            && matches!(
                self.lang_id,
                crate::language::LangId::Typescript
                    | crate::language::LangId::Tsx
                    | crate::language::LangId::Javascript
            )
            && matches!(sym.kind, SymbolKind::Method | SymbolKind::Function)
            && crate::engine::symbols::is_js_ts_framework_dsl_callback(
                self.root,
                self.source,
                &sym.range,
            )
        {
            return true;
        }
        // Angular DI provider option callback。例: RECAPTCHA_LOADER_OPTIONS の
        // `useValue: { onBeforeLoad() { ... } }` はライブラリ側から呼ばれるため、
        // TS 上の直接 caller が無くても dead ではない (GitLab #26)。
        if self.exclude_framework_entrypoints
            && matches!(
                self.lang_id,
                crate::language::LangId::Typescript
                    | crate::language::LangId::Tsx
                    | crate::language::LangId::Javascript
            )
            && matches!(sym.kind, SymbolKind::Method | SymbolKind::Function)
            && crate::engine::symbols::is_js_ts_angular_provider_option_callback(
                self.root,
                self.source,
                &sym.range,
            )
        {
            return true;
        }
        // Angular ランタイムが呼ぶ runtime entrypoint メンバー。
        // 以下の 4 系統を統合判定する (詳細は is_js_ts_angular_runtime_entrypoint):
        //   1. lifecycle hook メソッド (`ngOnInit` / `ngAfterViewChecked` 等、既存)
        //      Angular ランタイムが change detection サイクルで自動呼出するため静的 caller が無い。
        //      GitLab issue #8 対応。service (`@Injectable`) / pipe (`@Pipe`) は破棄時の
        //      `ngOnDestroy` だけが呼ばれるので、それ以外の hook は除外しない。
        //   2. ControlValueAccessor 規約メソッド (`writeValue` / `registerOnChange` /
        //      `registerOnTouched` / `setDisabledState`)。`implements ControlValueAccessor` または
        //      decorator metadata 内の `NG_VALUE_ACCESSOR` provider をシグナルとして判定。
        //      Angular Forms が NG_VALUE_ACCESSOR provider 経由で ngModel/formControl バインド時に
        //      呼ぶ。GitLab issue #20 対応。
        //   3. member 単位の Angular decorator (`@HostListener` / `@HostBinding` / `@Input` /
        //      `@Output` / `@ViewChild` / `@ViewChildren` / `@ContentChild` / `@ContentChildren`)
        //      が付与された method/property。GitLab issue #23 対応。
        //   4. `@Pipe` 装飾クラスの `transform` (テンプレートの `| name` から呼ばれる)。
        if self.exclude_framework_entrypoints
            && matches!(
                self.lang_id,
                crate::language::LangId::Typescript
                    | crate::language::LangId::Tsx
                    | crate::language::LangId::Javascript
            )
            && matches!(sym.kind, SymbolKind::Method | SymbolKind::Field)
            && crate::engine::symbols::is_js_ts_angular_runtime_entrypoint(
                self.root,
                self.source,
                &sym.range,
            )
        {
            return true;
        }
        // Laravel runtime entrypoint。PHP 限定。dead-code 経路のみ
        // (`exclude_framework_entrypoints=true`) で除外する。
        // 以下の 2 系統:
        //   1. Eloquent リレーション (`public function x(): BelongsTo` 等の戻り型)。`->with('x')`
        //      文字列リテラルや `$model->x` magic property 経由で Eloquent が呼ぶため、
        //      static caller 0 件でも dead ではない (GitLab issue #21)。
        //   2. Laravel framework が contract 経由で呼ぶ既知のメソッド名 (`getEmailForPasswordReset`
        //      / `sendPasswordResetNotification`)。enclosing class が `CanResetPassword(Contract)?`
        //      を `implements` する場合のみ対象 (GitLab issue #22)。
        // 文字列リテラル参照 (`with(['x'])`) / magic property 解決は静的解析の本質的限界のため
        // 別 issue としている (codex 設計判断)。
        //
        // API 差分経路 (`exclude_framework_entrypoints=false`) では除外しない。判定が戻り型
        // ベースのため、戻り型なし旧版 (`function x() {`) は残り戻り型付き新版 (`(): HasOne`)
        // だけ除外される非対称が起き、実在メソッドの返り型付与が api.rm に誤分類されていた
        // (GitLab issue #33)。公開メソッドである以上シグネチャ差分は api.mod として扱う。
        if self.exclude_framework_entrypoints
            && self.lang_id == crate::language::LangId::Php
            && matches!(sym.kind, SymbolKind::Method | SymbolKind::Function)
            && crate::engine::symbols::is_php_laravel_runtime_entrypoint(
                self.root,
                self.source,
                &sym.range,
            )
        {
            return true;
        }
        // Flyway の Java マイグレーションクラスとそのメンバ。Java 限定。
        // `extends BaseJavaMigration` / `implements JavaMigration` のクラスは Flyway が
        // クラスパス走査 + リフレクションで発見・実行するため、アプリコード上に直接参照が
        // 存在せず dead-code / API 変更検出の両方で false positive 源になる。クラス自体に
        // 加えて配下の `migrate(Context)` 等のメソッドも framework が反射で呼ぶため除外する
        // (sym.range から class_declaration 祖先まで遡って判定)。Java symbols 抽出では
        // クラスメソッドが `SymbolKind::Function` で返る (Method ではない) ため Function/Method
        // の両方を許容する。本判定は `exclude_framework_entrypoints` フラグに依存させず常に
        // 効かせる ― API 変更検出の new 側 (`extract_new_file_facts`) / old 側
        // (`extract_old_exported_symbols`) は flag=false で呼ばれるが、Flyway migration は
        // 公開 API 面ではない runtime entrypoint なので api.added / api.removed にも出さない
        // ため。GitLab issue #24 対応。
        if self.lang_id == crate::language::LangId::Java
            && matches!(
                sym.kind,
                SymbolKind::Class | SymbolKind::Method | SymbolKind::Function
            )
            && crate::engine::symbols::is_java_flyway_migration_class(
                self.root,
                self.source,
                &sym.range,
            )
        {
            return true;
        }
        // Python ランタイムが名前規約で呼ぶ既知の基底クラスのメソッド (urllib の handler、
        // watchdog の event handler)。
        if self.exclude_framework_entrypoints
            && self.lang_id == crate::language::LangId::Python
            && matches!(sym.kind, SymbolKind::Method | SymbolKind::Function)
            && crate::engine::symbols::is_python_dynamic_protocol_method(
                self.root,
                self.source,
                &sym.range,
                &sym.name,
            )
        {
            return true;
        }

        // unittest / pytest のテスト規約シンボル。Python 限定。テストランナーが名前と構造から
        // 動的に集めるため、識別子レベルの cross-file refs では caller を追跡できない。
        // `conftest.py` の関数は名前で、unittest と pytest が集めるもの (`TestCase` の派生と
        // その基底の `test*` と `setUp` など、pytest のテストモジュールの `test*` 関数と `Test*`
        // クラスなど) は構文から定義の位置で判定する。同じファイルで分からない基底や import の
        // 先は、dead-code の段階でモジュールをまたいで判定する (`dead_code_python_tests`)。
        if self.exclude_framework_entrypoints
            && is_python_conftest_function(
                sym.kind,
                self.lang_id,
                self.file_path,
                sym.container.as_deref(),
            )
        {
            return true;
        }
        if self
            .python_tests
            .as_ref()
            .is_some_and(|(_, entrypoints)| entrypoints.contains(&sym.range))
        {
            return true;
        }
        if self.exclude_framework_entrypoints
            && self.lang_id == crate::language::LangId::Go
            && sym.kind == SymbolKind::Function
            && crate::engine::symbols::is_go_test_entrypoint(
                self.root,
                self.source,
                &sym.range,
                self.file_path,
            )
        {
            return true;
        }
        // 言語規約のプログラムエントリポイント (C / C++ / Kotlin の `main`、
        // Java / C# の `main` / `Main` とそれを宣言する型)。
        // ランタイムやローダが規約の名前で呼ぶため、リポジトリ内の呼び出し元は 0 件が正常。
        // Laravel と同じく dead-code 経路だけで除外し、API 差分には残す
        // (形に依存する判定を旧版 / 新版へ当てると片側だけ除外され api.add / api.rm を誤る)。
        if self.exclude_framework_entrypoints
            && crate::engine::symbols::is_program_entrypoint(
                self.root,
                self.source,
                self.lang_id,
                sym.kind,
                &sym.range,
            )
        {
            return true;
        }
        // Rust の外へ名前で出す関数と static (`#[no_mangle]`・`#[export_name]`・`#[used]`。Rust 2024 の
        // `unsafe(..)` と `cfg_attr` の中も)。リンカやほかの言語が名前で呼ぶので、リポジトリの中の呼び出し元は
        // 0 件が正常 (rustc も dead_code の対象にしない。Issue #394)。エントリポイントと同じく dead-code の
        // 経路だけで除外し、API 差分 (ABI の変更) には残す。
        if self.exclude_framework_entrypoints
            && self
                .rust_extern_items
                .contains(&(sym.range.start.line, sym.range.start.column))
        {
            return true;
        }
        // 言語の構文から暗黙に呼ばれるメソッド (Kotlin の `operator fun`、Swift の
        // `callAsFunction`)。呼び出し側に名前が現れないので参照は 0 件が正常。
        // エントリポイントと同じく dead-code 経路だけで除外し、API 差分には残す。
        if self.exclude_framework_entrypoints
            && crate::engine::symbols::is_syntax_invoked_method(
                self.root,
                self.source,
                self.lang_id,
                sym.kind,
                &sym.name,
                &sym.range,
            )
        {
            return true;
        }

        false
    }

    fn qualname(&self, sym: &Symbol) -> String {
        if matches!(sym.kind, SymbolKind::Method | SymbolKind::Function) {
            // 抽出器が container を確定させている場合はそれを優先する。
            // Go のメソッドはレシーバ型が container だが宣言はトップレベルに並ぶため、
            // range 内包ベースの `enclosing_container` では引き当てられない。
            if let Some(container) = sym.container.as_deref() {
                return format!("{container}.{}", sym.name);
            }
            enclosing_container(sym, &self.containers)
                .map(|c| format!("{}.{}", c.name, sym.name))
                .unwrap_or_else(|| sym.name.clone())
        } else if self.lang_id == crate::language::LangId::Rust && sym.kind == SymbolKind::Constant
        {
            // 関連定数 (`impl A { pub const KIND }` / trait の `const`) も owner で区別する。
            // bare 名のままだと別 impl の同名定数が 1 つに潰れ、片方だけの削除・型変更を
            // 突き合わせられない。owner を引けない (トップレベル / inline mod) なら bare 名。
            enclosing_container(sym, &self.rust_const_owners)
                .map(|c| format!("{}.{}", c.name, sym.name))
                .unwrap_or_else(|| sym.name.clone())
        } else {
            sym.name.clone()
        }
    }

    /// qualname の確定後にだけ評価できる規約除外を判定する。
    fn is_excluded_by_qualname(&self, sym: &Symbol, qualname: &str) -> bool {
        // qualname ベースでも最終チェック (例: `Foo.testBar` を PHP で除外)
        is_phpunit_test_symbol(qualname, sym.kind, self.lang_id)
    }
}

pub(crate) fn filter_exported_symbols(
    syms: &[Symbol],
    root: tree_sitter::Node<'_>,
    source: &[u8],
    lang_id: crate::language::LangId,
    exclude_trait_impls: bool,
    exclude_framework_entrypoints: bool,
    file_path: Option<&str>,
) -> Vec<(String, String, String)> {
    if exclude_trait_impls && exclude_framework_entrypoints {
        return filter_dead_code_candidates(syms, root, source, lang_id, file_path).symbols;
    }
    let context = ExportSurfaceContext::new(
        syms,
        root,
        source,
        lang_id,
        exclude_trait_impls,
        exclude_framework_entrypoints,
        file_path,
        None,
    );
    filter_exported_with_metadata(syms, &context, false).symbols
}

pub(crate) struct DeadCodeExports {
    pub(crate) symbols: ExportedSymbols,
    pub(crate) starts: Vec<(usize, usize)>,
    pub(crate) python: Option<crate::engine::symbols::PythonModuleFacts>,
    pub(crate) uncertain: Vec<String>,
}

/// dead-code の候補 (`filter_exported_symbols(..., true, true, ...)` と同じもの) と、その宣言の
/// 開始位置、Python ならテストの判定に使ったファイル単位の facts (モジュールをまたぐ判定に渡す)。
pub(crate) fn filter_dead_code_candidates(
    syms: &[Symbol],
    root: tree_sitter::Node<'_>,
    source: &[u8],
    lang_id: crate::language::LangId,
    file_path: Option<&str>,
) -> DeadCodeExports {
    let mut context =
        ExportSurfaceContext::new(syms, root, source, lang_id, true, true, file_path, None);
    let mut facts = filter_exported_with_metadata(syms, &context, false);
    let uncertain = runtime::filter(root, source, lang_id, &mut facts.symbols, &mut facts.starts);
    DeadCodeExports {
        symbols: facts.symbols,
        starts: facts.starts,
        python: context.python_tests.take().map(|(facts, _)| facts),
        uncertain,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn filter_exported_file_facts(
    syms: &[Symbol],
    root: tree_sitter::Node<'_>,
    source: &[u8],
    lang_id: crate::language::LangId,
    exclude_trait_impls: bool,
    exclude_framework_entrypoints: bool,
    file_path: Option<&str>,
    strip_internal: bool,
) -> ExportedFileFacts {
    filter_file_facts_with_java(
        syms,
        root,
        source,
        lang_id,
        exclude_trait_impls,
        exclude_framework_entrypoints,
        file_path,
        strip_internal,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn filter_file_facts_with_java(
    syms: &[Symbol],
    root: tree_sitter::Node<'_>,
    source: &[u8],
    lang_id: crate::language::LangId,
    exclude_trait_impls: bool,
    exclude_framework_entrypoints: bool,
    file_path: Option<&str>,
    strip_internal: bool,
    java: Option<JavaOverrideProject<'_>>,
) -> ExportedFileFacts {
    let context = ExportSurfaceContext::new(
        syms,
        root,
        source,
        lang_id,
        exclude_trait_impls,
        exclude_framework_entrypoints,
        file_path,
        java,
    )
    .with_strip_internal(strip_internal);
    filter_exported_with_metadata(syms, &context, true)
}

fn filter_exported_with_metadata(
    syms: &[Symbol],
    context: &ExportSurfaceContext<'_, '_>,
    collect_metadata: bool,
) -> ExportedFileFacts {
    let &ExportSurfaceContext {
        root,
        source,
        lang_id,
        ..
    } = context;
    // マーカーのない通常ファイルでは、宣言ごとの兄弟ノード探索を行わない。
    let rust_may_have_allow_dead = context.exclude_framework_entrypoints
        && lang_id == crate::language::LangId::Rust
        && source
            .windows(b"// astro-sight:allow-dead".len())
            .any(|bytes| bytes == b"// astro-sight:allow-dead");
    let check_foreign_cfg = context.exclude_framework_entrypoints
        && lang_id == crate::language::LangId::Rust
        && memchr::memmem::find(source, b"extern").is_some()
        && memchr::memmem::find(source, b"cfg").is_some();
    let mut foreign_cfg = super::rust_declarations::ForeignCfgCache::default();
    // `stripInternal` で宣言ファイルから消える型のメンバーは、シグネチャと型の依存に含めない。
    // 位置を保って空白にしたソースから作る (宣言の位置は元のソースと同じ)。
    let published = context
        .strip_internal
        .then(|| super::ts_strip_internal::published_source(root, source))
        .flatten()
        .and_then(|published| {
            let tree = parser::parse_source(&published, lang_id).ok()?;
            Some((published, tree))
        });
    let published_lines: Vec<&str>;
    let (signature_root, signature_source, signature_lines) = match &published {
        Some((published, tree)) => {
            published_lines = std::str::from_utf8(published)
                .unwrap_or("")
                .lines()
                .collect();
            (
                tree.root_node(),
                published.as_slice(),
                published_lines.as_slice(),
            )
        }
        None => (root, source, context.lines.as_slice()),
    };
    let signature_file = super::signature::SignatureFile::new(signature_lines);
    let mut result = ExportedFileFacts::default();
    if collect_metadata
        && matches!(
            lang_id,
            crate::language::LangId::Typescript | crate::language::LangId::Tsx
        )
    {
        result.ts_exports = super::ts_export_bindings::Exports::collect(
            signature_root,
            signature_source,
            context.strip_internal,
        );
        result.type_dependencies = Some(super::ts_signature::DependencySnapshot::collect(
            signature_root,
            signature_source,
        ));
    }
    if collect_metadata && lang_id == crate::language::LangId::Rust {
        result.rust_parameters.imports =
            crate::engine::rust_signature::rust_parameter_import_environment(root, source);
        result.rust_declarations = Some(Vec::new());
        let mut callables: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        for sym in syms {
            if matches!(sym.kind, SymbolKind::Function | SymbolKind::Method) {
                *callables.entry(sym.name.as_str()).or_default() += 1;
            }
        }
        result.rust_shared_callables = callables
            .into_iter()
            .filter(|(_, count)| *count > 1)
            .map(|(name, _)| name.to_owned())
            .collect();
    }
    for sym in syms {
        if context.is_excluded_before_qualname(sym) {
            continue;
        }
        let qualname = context.qualname(sym);
        let qualname = if lang_id == crate::language::LangId::Rust {
            unicode_normalization::UnicodeNormalization::nfc(qualname.as_str()).collect()
        } else {
            qualname
        };
        if context.is_excluded_by_qualname(sym, &qualname) {
            continue;
        }
        if context.rust_owner_type_is_crate_internal(sym, &qualname) {
            continue;
        }
        if check_foreign_cfg
            && rust_function_node_for_symbol(sym, root, source)
                .is_some_and(|node| node.kind() == "function_signature_item")
            && foreign_cfg.absent(&super::rust_declaration_context(sym, root, source))
        {
            continue;
        }
        // このフラグを持つ経路は dead/test-only の候補抽出だけ。
        // 利用者の意思表示を API 差分・参照・生存証拠として扱わない。
        if rust_may_have_allow_dead
            && matches!(sym.kind, SymbolKind::Function | SymbolKind::Method)
            && crate::engine::symbols::rust_has_allow_dead_marker(root, source, &sym.range)
        {
            continue;
        }
        // `stripInternal` で宣言ファイルから消える宣言は、宣言ファイルを使う利用者から見て無い。
        if context.strip_internal && super::ts_strip_internal::is_internal_symbol(sym, root, source)
        {
            continue;
        }
        // 除外判定後に署名を作り、不要な文字列構築を避ける。
        let sig = super::signature::extract_api_signature_with_original(
            sym,
            signature_root,
            signature_source,
            &signature_file,
            lang_id,
            published.is_some().then_some((root, source)),
        );
        let sig = if lang_id == crate::language::LangId::Rust {
            crate::engine::rust_signature::normalize_rust_identifier_spellings(&sig).unwrap_or(sig)
        } else {
            sig
        };
        if result.rust_parameters.imports.is_some() {
            let function = rust_function_node_for_symbol(sym, root, source);
            let contract = function.and_then(|function| {
                crate::engine::rust_signature::rust_parameter_pattern_contract(function, source)
            });
            result
                .rust_parameters
                .by_name
                .entry(qualname.clone())
                .and_modify(|entry| *entry = None)
                .or_insert(contract);
            let qualifier = function.and_then(|function| {
                crate::engine::rust_signature::rust_const_qualifier(function, source)
            });
            result
                .rust_parameters
                .const_qualifiers
                .entry(qualname.clone())
                .and_modify(|entry| *entry = None)
                .or_insert(qualifier);
        }
        if collect_metadata
            && matches!(
                lang_id,
                crate::language::LangId::Javascript | crate::language::LangId::Go
            )
            && matches!(sym.kind, SymbolKind::Method | SymbolKind::Function)
        {
            let start = tree_sitter::Point::new(sym.range.start.line, sym.range.start.column);
            let end = tree_sitter::Point::new(sym.range.end.line, sym.range.end.column);
            if let Some(decl) = root.descendant_for_point_range(start, end)
                && crate::engine::callable_contract::function_variable_name(decl, lang_id).is_some()
            {
                let is_static = decl
                    .children(&mut decl.walk())
                    .any(|n| n.kind() == "static");
                result.bound_functions.insert((qualname.clone(), is_static));
            }
        }
        result
            .symbols
            .push((qualname, format!("{:?}", sym.kind).to_lowercase(), sig));
        result
            .starts
            .push((sym.range.start.line, sym.range.start.column));
        if let Some(declarations) = &mut result.rust_declarations {
            declarations.push(super::rust_declaration_context(sym, root, source));
        }
    }
    if collect_metadata && !root.has_error() {
        result.collect_indirect_values(root, source, lang_id);
    }
    result
}

impl ExportedFileFacts {
    fn collect_indirect_values(
        &mut self,
        root: tree_sitter::Node<'_>,
        source: &[u8],
        lang: crate::language::LangId,
    ) {
        use crate::engine::{symbols::file_scope, type_members};
        use crate::language::LangId;
        // 別の関数やファクトリーで初期化しても、利用者が参照する名前は残る。
        if lang == LangId::Go {
            for binding in file_scope::read(root, source, lang) {
                if binding.kind == SymbolKind::Variable
                    && binding.public
                    && let Some(values) = binding.declaration.child_by_field_name("value")
                    && values.named_child_count() == 1
                    && values.named_child(0).is_some_and(|v| {
                        matches!(
                            v.kind(),
                            "identifier" | "selector_expression" | "call_expression"
                        )
                    })
                    && let Ok(name) = binding.name.utf8_text(source)
                {
                    self.indirect_values.insert((name.to_owned(), false));
                }
            }
        } else if lang == LangId::Javascript {
            let exported: HashSet<_> = self
                .symbols
                .iter()
                .filter(|(_, kind, _)| kind == "class")
                .map(|(name, _, _)| name.as_str())
                .collect();
            if exported.is_empty() {
                return;
            }
            for member in type_members::read(lang, root, source).members {
                if let [owner] = member.owner.as_slice()
                    && exported.contains(owner.as_str())
                    && member.access == type_members::Access::Anywhere
                    && let Some(field) = member
                        .at
                        .parent()
                        .filter(|f| f.kind() == "field_definition")
                    && field.child_by_field_name("value").is_some_and(|value| {
                        matches!(
                            value.kind(),
                            "identifier" | "member_expression" | "call_expression"
                        )
                    })
                {
                    self.indirect_values
                        .insert((format!("{owner}.{}", member.name), member.is_static));
                }
            }
        }
    }
}

/// 非公開・ローカル宣言も含め、API と同じ qualname・kind・signature を作る。
pub(crate) fn unfiltered_declaration_signatures(
    syms: &[Symbol],
    root: tree_sitter::Node<'_>,
    source: &[u8],
    lang_id: crate::language::LangId,
) -> ExportedSymbols {
    let context = ExportSurfaceContext::new(syms, root, source, lang_id, false, false, None, None);
    let file = super::signature::SignatureFile::new(&context.lines);
    syms.iter()
        .map(|sym| {
            (
                context.qualname(sym),
                format!("{:?}", sym.kind).to_lowercase(),
                extract_api_signature(sym, root, source, &file, lang_id),
            )
        })
        .collect()
}

/// `qualname` (例: `Class.method` や bare name `foo`) が `callees` に含まれるかを判定する。
/// Python/Ruby など「obj.method()」形式で呼び出される言語では callee 側は bare name のみ
/// なので、qualname の末尾 (`.` 区切りの最後) でも判定する。
pub(crate) fn is_internally_connected(
    callees: &std::collections::HashSet<String>,
    qualname: &str,
) -> bool {
    if callees.contains(qualname) {
        return true;
    }
    if let Some(bare) = qualname.rsplit('.').next()
        && bare != qualname
        && callees.contains(bare)
    {
        return true;
    }
    false
}

#[cfg(test)]
mod parameter_pattern_tests {
    use super::*;

    #[test]
    fn parameter_contract_checks_the_name_at_a_byte_range_after_unicode() {
        let source = "pub fn 前置(_n: u8) {} pub fn r#double(_n: u32) {}".as_bytes();
        let lang = crate::language::LangId::Rust;
        let tree = parser::parse_source(source, lang).unwrap();
        let root = tree.root_node();
        let symbols = crate::engine::symbols::extract_symbols(root, source, lang).unwrap();
        let mut symbol = symbols
            .iter()
            .find(|symbol| symbol.name.contains("double"))
            .unwrap()
            .clone();
        assert!(rust_function_node_for_symbol(&symbol, root, source).is_some());
        // 誤った範囲が隣の宣言を指しても、その契約を対象の名前に結び付けない。
        symbol.range = symbols
            .iter()
            .find(|symbol| symbol.name == "前置")
            .unwrap()
            .range;
        assert!(rust_function_node_for_symbol(&symbol, root, source).is_none());
    }
}
