mod c_includes;
mod collector;
pub(crate) mod constructors;
mod contested_names;
mod contracts;
mod declaration;
mod filters;
pub(crate) mod import_aliases;
mod import_facts;
pub(crate) mod java_constructors;
mod java_types;
mod js_import_uses;
pub(crate) mod js_module_uses;
mod jsx_props;
pub(crate) mod member_types;
mod narrowed;
mod object_members;
mod other_types;
mod pass1;
mod pass2;
mod pass3;
mod python_imports;
pub(crate) mod python_module_names;
mod reexport_move;
mod removed;
mod rust_assert_include;
pub(crate) mod rust_cargo_config;
pub(crate) mod rust_cargo_reachability;
mod rust_const_value;
mod rust_free_function_diff;
mod rust_impl_owner;
mod rust_line_endings;
mod rust_macro_site;
pub(crate) use rust_macro_site::{OpaqueAttributeScopes, changes_name_resolution};
mod rust_owner_alias;
mod rust_parameter_method;
mod rust_path_owner;
mod rust_private_items;
mod rust_receivers;
mod rust_reexport_owner;
pub(crate) mod rust_std_origin;
mod rust_visibility_scope;
mod signature;
mod stale_calls;
mod swift_targets;
mod symbol_reach;
pub(crate) mod test_context;
mod ts_barrels;
mod ts_const_aliases;
mod types;

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::Result;
use camino::Utf8Path;

use crate::engine::{diff, parser};
use crate::language::{LangId, normalize_identifier};
use crate::models::call::CallEdge;
use crate::models::impact::{AffectedSymbol, DiffFile, FileImpact, HunkInfo, SignatureChange};
use crate::models::symbol::symbol_kind_str;

use pass2::{Pass2Evidence, stream_caller_maps};
use pass3::{build_file_impact, decode_caller_map};
pub(crate) use python_imports::aliases::{
    names_are_written as python_names_are_written, visit_reads as visit_python_alias_reads,
};
pub(crate) use python_imports::non_method::{
    ImportRoots as PythonImportRoots, NamespaceCache as PythonNamespaceCache,
    is_standard_library as is_python_standard_library, sites as python_non_method_sites,
};
pub(crate) use python_imports::{PythonImportCache, PythonImportIndex};
use reexport_move::ReexportMoveIndex;
pub(crate) use rust_path_owner::scan_ordinary_sources as rust_import_path_environment_is_closed;
use signature::detect_signature_changes;
use test_context::is_in_test_context;

/// 差分が Cargo の入力 (manifest と Rust のソースの置き場所) を変えないと確かめられるか。
///
/// diff の全てのブロック ([`diff::scan_blocks`]) を見る。読み切れない入力、パスを確定できない
/// ブロック、通常ファイル以外の mode (中だけが dirty な gitlink は本文で見分ける)、mode の出ない内容が
/// 同じ rename・copy (gitlink の rename と区別できない)、旧新を比べられない Rust のソース (binary
/// や、`parse_unified_diff` が読まないクォートした見出し。module の配線の比較から漏れる) は
/// 変えたとみなす (Issue #374・#377)。
fn rust_cargo_inputs_unchanged(
    scan: &diff::BlockScan,
    diff_files: &[DiffFile],
    allow_rs_add_remove: bool,
) -> bool {
    scan.complete
        && scan.blocks.iter().all(|block| {
            block_keeps_rust_cargo_inputs(block, diff_files, allow_rs_add_remove, |_| false)
        })
}

/// 説明文だけの変更を許すのはパッケージ間の到達性の判定に限る。
fn rust_cargo_graph_unchanged(
    scan: &diff::BlockScan,
    diff_files: &[DiffFile],
    dir: &Path,
    sections: &diff::FileSections<'_>,
) -> bool {
    scan.complete
        && scan.blocks.iter().all(|block| {
            block_keeps_rust_cargo_inputs(block, diff_files, false, |path| {
                only_package_description_changed(dir, path, &sections.get(path)) == Some(true)
            })
        })
}

fn only_package_description_changed(dir: &Path, path: &str, section: &str) -> Option<bool> {
    use crate::engine::change_evidence::MAX_EVIDENCE_SOURCE_BYTES;

    fn split_description(source: &[u8]) -> Option<(toml::Table, Option<String>)> {
        let mut manifest: toml::Table = toml::from_str(std::str::from_utf8(source).ok()?).ok()?;
        let package = manifest.get_mut("package")?.as_table_mut()?;
        let description = match package.remove("description") {
            Some(toml::Value::String(text)) => Some(text),
            None => None,
            _ => return None,
        };
        Some((manifest, description))
    }

    let new = NewSideSource::WorkingTree.read_checked(dir, path)?;
    if new.len() > MAX_EVIDENCE_SOURCE_BYTES || section.len() > MAX_EVIDENCE_SOURCE_BYTES {
        return None;
    }
    let old = diff::reconstruct_old_source(section, path, &new)?;
    let (before, old_description) = split_description(&old.source)?;
    let (after, new_description) = split_description(&new)?;
    Some(old_description != new_description && before == after)
}

fn block_keeps_rust_cargo_inputs(
    block: &diff::DiffBlock,
    diff_files: &[DiffFile],
    allow_rs_add_remove: bool,
    manifest_keeps_graph: impl FnOnce(&str) -> bool,
) -> bool {
    use diff::{BlockContent, BlockMode, BlockPath};
    const FILE_TYPE_MASK: u32 = 0o170000;
    const REGULAR_FILE: u32 = 0o100000;
    fn side(path: &BlockPath) -> Option<&str> {
        match path {
            BlockPath::Known(path) => Some(path.as_str()),
            BlockPath::Absent => Some("/dev/null"),
            BlockPath::Unknown => None,
        }
    }
    let (Some(old_path), Some(new_path)) = (side(&block.old_path), side(&block.new_path)) else {
        return false;
    };
    // directory の移動も配下の Rust ソースの置き場所を変えうるので、通常ファイル以外は証明しない。
    // 中だけが dirty な gitlink は mode が出ず、本文の `Subproject commit` で分かる。
    let modes = [block.old_mode, block.new_mode];
    if block.gitlink_body
        || modes.iter().any(
            |mode| matches!(*mode, BlockMode::Known(mode) if mode & FILE_TYPE_MASK != REGULAR_FILE),
        )
    {
        return false;
    }
    // git は内容の変更に必ず mode 付きの `index` 行を出すので、mode が出ないのは内容が同じ
    // rename・copy (gitlink の rename と区別できない) か、手で書いた diff。本文のある同じパスの
    // ブロックと追加・削除だけを、通常のファイルとして読む。
    let both_present = old_path != "/dev/null" && new_path != "/dev/null";
    if modes.contains(&BlockMode::Unknown)
        && (block.content != BlockContent::Hunks || both_present && old_path != new_path)
    {
        return false;
    }
    let rust_source = [old_path, new_path]
        .iter()
        .any(|path| may_be_rust_source(path));
    let compared = match block.content {
        BlockContent::Unchanged => true,
        BlockContent::Binary => false,
        BlockContent::Hunks => diff_files
            .iter()
            .any(|file| file.old_path == old_path && file.new_path == new_path),
    };
    if rust_source && !compared {
        return false;
    }
    if old_path == new_path
        && Path::new(new_path)
            .file_name()
            .is_some_and(|name| name == "Cargo.toml")
        && !in_cargo_config_dir(Path::new(new_path))
        && matches!(block.old_mode, BlockMode::Known(_))
        && block.old_mode == block.new_mode
        && block.content == BlockContent::Hunks
        && compared
    {
        return manifest_keeps_graph(new_path);
    }
    !paths_change_rust_cargo_inputs(old_path, new_path, allow_rs_add_remove)
}

fn in_cargo_config_dir(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str().eq_ignore_ascii_case(".cargo"))
}

/// 拡張子が `rs` (大文字小文字を問わない) か、ASCII でない (`.rs` に折り畳まれうる) パス。
fn may_be_rust_source(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|ext| match ext.to_str() {
            Some(ext) => !ext.is_ascii() || ext.eq_ignore_ascii_case("rs"),
            None => true,
        })
}

/// 旧新のパス (追加・削除の側は `/dev/null`) が、Rust のソースの置き場所か Cargo の入力を変えるか。
fn paths_change_rust_cargo_inputs(
    old_path: &str,
    new_path: &str,
    allow_rs_add_remove: bool,
) -> bool {
    let paths = [old_path, new_path];
    if allow_rs_add_remove
        && paths.iter().any(|path| {
            Path::new(path)
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("rs") && ext != "rs")
        })
    {
        return true;
    }
    let added_or_removed = old_path == "/dev/null" || new_path == "/dev/null";
    let changed_rs_path = old_path != new_path
        && !(allow_rs_add_remove && added_or_removed)
        && paths.iter().any(|path| may_be_rust_source(path));
    let changed_cargo_path = paths.iter().any(|path| {
        let path = Path::new(path);
        path.extension()
            .is_some_and(|ext| ext.to_str().is_none_or(|ext| !ext.is_ascii()))
            || path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.eq_ignore_ascii_case("Cargo.toml")
                        || name.eq_ignore_ascii_case("Cargo.lock")
                })
            || in_cargo_config_dir(path)
    });
    changed_rs_path || changed_cargo_path
}

struct FileContext {
    new_path: String,
    /// このファイルの追加 const へ、差分内でローカル const を付け替えた参照元と名前。
    rebound_const_callers: crate::commands::ts_const_rebinding::ReboundCallers,
    lang_id: LangId,
    affected: Vec<AffectedSymbol>,
    sig_changes: Vec<SignatureChange>,
    /// 旧新とも一意な直接関数宣言と証明できた modified のシグネチャ変更。
    js_modified_direct_function_names: HashSet<String>,
    /// 旧新とも一意な Python の通常直下関数。属性の単純代入は読み出しではない。
    python_modified_direct_function_names: HashSet<String>,
    /// 変更した Python の関数のうち、モジュールから import できるもの (メソッドと関数の中の関数を除く)。
    /// 装飾・条件付きの定義・同名の束縛の有無は見ない。
    python_modified_module_function_names: HashSet<String>,
    /// 旧新の宣言で互換性を証明した名前。cross-file / same-file の caller を informational に残す。
    compatible_signature_keys: HashSet<String>,
    hunks: Vec<HunkInfo>,
    call_edges: Vec<CallEdge>,
    /// この FileContext に対して cross-file 参照検索結果を流し込んでよい
    /// シンボル名（`ci_key` 正規化済み）の集合。
    ///
    /// `should_include_for_cross_file` を **必ず per-file で実行**して詰める。
    /// グローバルな `included_symbols` は Aho-Corasick 用の union だけに使い、
    /// pass2 の `sym_to_fc` 構築は本フィールドだけを見ること。
    ///
    /// 同名シンボル (例: 異なる class の `new`) が複数ファイルに存在する場合、
    /// 「modified の Factory.php は include / added の Id.php は exclude」の
    /// ように **per-file 単位で** 振り分けられる。
    cross_file_symbol_keys: HashSet<String>,
    /// `cross_file_symbol_keys` の名前 → method の親型。ファイルの中で同名の収録シンボルの親型が 1 つに
    /// 決まる名前だけを持つ。別のファイルの同名の宣言は親型が違うので、ファイルをまたいでまとめない。
    method_parent_types: HashMap<String, String>,
    /// 別のファイルの参照を探すメソッドと、その所有型。
    changed_methods: other_types::ChangedMethods,
    /// `cross_file_symbol_keys` の宣言を、別のファイルのどこから指せるか。
    reach: symbol_reach::Reach,
    /// `affected` の `ci_key(lang_id, name)` → 元の name の事前 index。
    /// on_ref ホットループでの per-ref 線形 `find` + `ci_key` の String 割当を O(1) 参照に
    /// 置換する (旧実装は ref ごとに `affected.iter().find(|a| ci_key(..)==key)` を実行していた)。
    /// 同一 ci_key が複数あれば先勝ち (旧 `.find()` の最初一致と挙動一致)。
    affected_name_by_cikey: HashMap<String, String>,
    object_member_changes: HashMap<String, object_members::ObjectMemberChange>,
    jsx_prop_changes: HashMap<String, jsx_props::OptionalPropChange>,
    /// 同名 affected がすべて Rust function/method の場合だけ値束縛を除外する。
    rust_function_names: HashSet<String>,
    rust_free_function_names: HashSet<String>,
    rust_super_functions: HashSet<String>,
    rust_receiverless_associated_names: HashSet<String>,
    /// 差分の変更がすべて Rust の通常の自由関数の変更なら、解析するソースの読み手の判定
    /// (`rust_free_function_diff`)。テストのモジュールの `use super::*;` だけが証拠の参照を、関数を
    /// 指しえない位置なら、読み手の判定が許すときに低確信度にする (Issue #648)。差分全体の判定で、
    /// どのファイルの文脈も同じ値を共有する。
    rust_free_function_diff: Option<std::sync::Arc<rust_free_function_diff::SourceReaders>>,
    rust_method_visibility: Option<rust_visibility_scope::InherentVisibilityEdit>,
    /// 旧新の種別が異なる名前では束縛と値渡しを降格しない。
    rust_kind_changes: HashSet<String>,
    /// Direct file-root Rust declarations whose current visibility is private.
    /// Ambiguous same-name declarations are excluded from this proof.
    rust_private_root_names: HashSet<String>,
    /// 旧新ともクレート内に可視性が限られ、名前を束縛し直さない属性だけを持つファイル直下の関数。
    rust_private_root_functions: HashSet<String>,
    /// 上記のうち、旧新とも pub(crate) の関数。可視性の変更は含めない。
    rust_crate_functions: HashSet<String>,
    /// 旧新とも、同じ名前の宣言がどれもファイル直下の `pub` でない定数・static・型・trait の名前
    /// (`ci_key` 正規化済み)。
    rust_private_root_items: HashMap<String, rust_private_items::PrivateItem>,
    /// Private inherent method candidates; a value proves the same owner on both sides.
    rust_private_method_owners: HashMap<String, declaration::PrivateMethodOwner>,
    /// 新旧とも定義モジュールの外に公開していない型。
    rust_private_types: HashSet<String>,
    rust_owner_derive: bool,
    /// 変更したメソッドの名前 (`ci_key` 正規化済み) ごとの、inherent メソッドの所有型の名前 (旧新の
    /// 和集合)。旧新とも同名の宣言がすべて inherent メソッドのときだけ持つ (`pass1`)。所有型と違う型の
    /// パスの呼び出し (`Other::new()`) を外す証明に使う (`rust_owner_alias`)。
    rust_inherent_method_owners: HashMap<String, Vec<String>>,
    /// Names whose entire source edit only widens a direct private Rust item.
    rust_private_widening_names: HashSet<String>,
    rust_explicit_widenings: HashMap<String, rust_visibility_scope::ExplicitWidening>,
    /// 初期値だけを変えた非公開の Rust の const / static (`ci_key` 正規化済み)。
    /// 関数の本体で値を読むだけの参照を情報提供に回す (`rust_const_value`)。
    rust_value_only_constants: HashMap<String, declaration::RustValueOnlyConstant>,
}

fn rust_function_names(lang: LangId, affected: &[AffectedSymbol]) -> HashSet<String> {
    if lang != LangId::Rust {
        return HashSet::new();
    }
    let mut names = HashMap::new();
    for symbol in affected {
        let fn_kind = matches!(symbol.kind.as_str(), "function" | "method");
        names
            .entry(symbol.name.as_str())
            .and_modify(|only_fn| *only_fn &= fn_kind)
            .or_insert(fn_kind);
    }
    names
        .into_iter()
        .filter(|(_, only_fn)| *only_fn)
        .map(|(name, _)| name.to_owned())
        .collect()
}

/// 参照ファイルごとの import の事実 (`import_facts::RefFileFacts`) を持つ LRU キャッシュ上限。
/// streaming Pass では per-file で順次走査しキャッシュ hit は同一ファイル連続時のみのため、
/// 16 でも実用上十分。
const TARGET_FILE_CACHE_SIZE: usize = 16;

/// 言語別にシンボル名を正規化した HashMap/HashSet キー。
/// 非 CI 言語ではアロケーション無し (Cow::Borrowed → into_owned は元の String 相当)、
/// CI 言語 (Xojo) では Unicode-aware に小文字化する。
fn ci_key(lang: LangId, name: &str) -> String {
    normalize_identifier(lang, name).into_owned()
}

/// unified diff のワークスペースディレクトリ内での影響を解析する streaming API。
///
/// 3 パス方式で cross-file 参照を流し込む：
///   Pass 1:  変更ファイルをパースし affected シンボルを収集
///   Pass 2:  per-file で tree-sitter parse を 1 回実行し、Definition 集合と References を
///            同時に集める。References は参照位置ごとのフィルタを per-file で適用して
///            その場で `caller_map` に流し、候補 Vec を保持しない
///   Pass 3:  結合済み caller_maps の ID を復号し、FileImpact を組み立てる
///
/// candidate 保持を廃止し per-file で caller_map に即流すことで、worker ローカルの
/// 中間バッファを `caller_map` のサイズ (数百MB) まで抑え、融合版で発生した
/// fold 中の 1GB 級バッファ問題を排除する。
///
/// `FileImpact` を 1 件生成するごとに `on_file_impact` callback に渡し、`Vec<FileImpact>`
/// を全件 memory に貯めないため、呼び出し側（CLI）で JSON を 1 件ずつ stdout に flush
/// すれば、最終 `ContextResult.changes` の成長に伴う数 GB 級のピーク RSS を排除できる。
///
/// `options.exclude_dirs` / `options.exclude_globs` は Pass2 cross-file 検索から
/// 追加で除外したい対象を指定する (固定の `IMPACT_DEFAULT_EXCLUDED_DIRS` にマージして適用)。
pub fn analyze_impact_streaming<F>(
    diff_input: &str,
    dir: &Path,
    options: &crate::models::impact::ContextAnalysisOptions,
    on_file_impact: F,
) -> Result<()>
where
    F: FnMut(FileImpact) -> Result<()>,
{
    analyze_impact_at_checkout(
        &diff::DiffAnalysis::new(diff_input)?,
        dir,
        options,
        dir,
        on_file_impact,
    )?
    .ensure_complete()
}

pub(crate) type UnverifiedObjectMembers = HashMap<String, HashSet<String>>;

/// 差分の後も利用の残るファイル直下の宣言。型・引数を変更した場合だけ旧新の署名を持つ。
pub(crate) struct BindingChange {
    pub(crate) path: String,
    pub(crate) name: String,
    pub(crate) kind: &'static str,
    pub(crate) signatures: Option<(String, String)>,
}

#[derive(Default)]
pub(crate) struct ReviewImpactEvidence {
    pub(crate) truncations: Vec<crate::models::truncation::TruncationInfo>,
    pub(crate) implementations: Vec<crate::models::review::ImplementationCheck>,
    pub(crate) unverified_object_members: UnverifiedObjectMembers,
    pub(crate) ts_alias_references: HashSet<(String, String)>,
    pub(crate) bindings: Vec<BindingChange>,
}

impl ReviewImpactEvidence {
    /// 打ち切りを返せない公開 streaming API では、不完全な結果を成功扱いにしない。
    pub(crate) fn ensure_complete(&self) -> Result<()> {
        if let Some(first) = self.truncations.first() {
            anyhow::bail!(
                "impact scan incomplete for {} file(s): {} ({})",
                self.truncations.len(),
                first.message,
                first.path.as_deref().unwrap_or("(global)")
            );
        }
        Ok(())
    }
}

pub(crate) fn analyze_impact_at_checkout<F>(
    analysis: &diff::DiffAnalysis<'_>,
    dir: &Path,
    options: &crate::models::impact::ContextAnalysisOptions,
    checkout: &Path,
    mut on_file_impact: F,
) -> Result<ReviewImpactEvidence>
where
    F: FnMut(FileImpact) -> Result<()>,
{
    use crate::commands::log_phase;
    let diff_input = analysis.input();
    let diff_files = analysis.files();
    // 全 changed file が lexer-only 言語 (Xojo) の場合は cross-file impact 解析を skip。
    // 理由: lexer 経路の cross-file refs は汎用名 noise が多く実用精度が出ない (本格対応は将来 PR)。
    // env 名は後方互換のため v26.5 系 `ASTRO_SIGHT_FORCE_CI_LANG_IMPACT` を維持。
    //
    // Pass 2 は `all_file_contexts_case_insensitive` で同じ趣旨の判定を **別の入力集合**
    // (Pass 1 の存在/境界/parse フィルタ通過後の FileContext) に対して再度行う。
    // 判定対象が違うので片方に寄せて統合しないこと (多層防御)。
    if should_skip_ci_only_diff(diff_files) {
        log_phase("context.skip_ci_only", "applied", 0);
        return Ok(ReviewImpactEvidence::default());
    }

    // `--staged` では変更ファイルを index の内容で解析する (`NewSideSource` 参照)。
    let new_side_source = NewSideSource::open(options.new_side, dir);
    // 再輸出の移動と削除済み宣言・use の索引を diff 全体から一度だけ構築する。
    let mut reexport_moves = ReexportMoveIndex::build(diff_input);
    // 「純粋な移動」の証拠として、移動元の旧宣言と移動先の新宣言の全体を AST で照合する。
    let sections = analysis.sections();
    reexport_moves.verify_declarations(sections, |path| new_side_source.read_checked(dir, path));
    let diff_blocks = std::cell::LazyCell::new(|| diff::scan_blocks(diff_input));
    let cargo_layout_unchanged = std::cell::LazyCell::new(|| {
        options.new_side == crate::models::impact::DiffNewSide::WorkingTree
            && rust_cargo_inputs_unchanged(&diff_blocks, diff_files, false)
    });
    let cargo_inputs_known =
        std::cell::LazyCell::new(|| rust_cargo_inputs_unchanged(&diff_blocks, diff_files, true));
    let rust_project = std::cell::OnceCell::new();
    let build_project = || {
        let mut project = rust_path_owner::RustPathOwnerProjectProof::new(
            dir,
            *cargo_layout_unchanged
                && rust_path_owner::module_wiring_unchanged(dir, diff_files, diff_input),
            *cargo_layout_unchanged
                && rust_path_owner::private_scope_wiring_unchanged(dir, diff_files, diff_input),
            options.new_side == crate::models::impact::DiffNewSide::WorkingTree
                && *cargo_inputs_known,
            diff_files,
            diff_input,
        );
        project.layout_checkout = checkout.to_owned();
        project
    };
    // Pass 1 と Pass 2 が同じモジュール配置・旧ソース・index のスナップショットを使う。
    let receiver_layout = || {
        if !*cargo_inputs_known {
            return None;
        }
        let p = rust_project.get_or_init(build_project);
        match &new_side_source {
            NewSideSource::WorkingTree => Some(p),
            NewSideSource::Index(_) => p.staged_bindings_for(diff_input),
        }
    };
    let t = std::time::Instant::now();
    log_phase("context.pass1", "start", 0);
    let pass1::AffectedSymbolCollection {
        mut file_contexts,
        search_names: all_symbol_names,
        java_constructors,
        constructors,
        callables,
        narrowed,
        mut removals,
        fields,
        contracts,
        included_count,
    } = pass1::collect(
        analysis,
        dir,
        &new_side_source,
        &reexport_moves,
        &options.derived_contract_changes,
        &receiver_layout,
    );
    log_phase("context.pass1", "end", t.elapsed().as_millis());
    log_phase(
        &format!(
            "context.pass1.stats files={} all_syms={} included={}",
            file_contexts.len(),
            all_symbol_names.len(),
            included_count
        ),
        "info",
        0,
    );

    let versions = removed::Versions::new(dir, &new_side_source, diff_files, sections);
    let mut bindings = Vec::new();
    let (field_removals, field_leftovers) = removed::fields::leftovers(
        dir,
        &fields,
        diff_files,
        &versions,
        removals.len(),
        &mut bindings,
    );
    removals.add_fields(field_removals);

    if all_symbol_names.is_empty() {
        let t = std::time::Instant::now();
        log_phase("context.assemble_no_cross", "start", 0);
        let stale = stale_calls::Input {
            dir,
            changes: &callables,
            rejected_calls: &[],
            narrowed: &[],
            uses: &[],
            diff_files,
            versions: &versions,
            sections,
        };
        let mut stale = stale_calls::StaleCalls::find(&stale, |_, _, _, _| false);
        let mut removed_impacts = removed::Impacts::new(&removals, field_leftovers, diff_files);
        for (index, mut change) in assemble_without_cross_file(file_contexts)
            .into_iter()
            .enumerate()
        {
            for impact in removed_impacts.before(Some(&change.path)) {
                on_file_impact(impact)?;
            }
            removed_impacts.add_to(&mut change);
            stale.add_to(index, &mut change);
            // streaming 経路 (pass34) と同じ空 FileImpact スキップを適用する。
            // 片側にしか無いと「全ファイルが候補ゼロ」の diff でだけ空エントリが出力され、
            // 同一変更の出力有無が同居する他ファイルの内容に依存してしまう。
            if has_no_findings(&change) {
                continue;
            }
            on_file_impact(change)?;
        }
        for impact in removed_impacts.before(None) {
            on_file_impact(impact)?;
        }
        log_phase("context.assemble_no_cross", "end", t.elapsed().as_millis());
        return Ok(ReviewImpactEvidence {
            bindings,
            ..Default::default()
        });
    }

    let mut sym_ix: HashMap<String, usize> = HashMap::with_capacity(all_symbol_names.len());
    for (ix, name) in all_symbol_names.iter().enumerate() {
        sym_ix.insert(name.clone(), ix);
    }

    // Pass 2: per-file で Definition 集合と References を同時収集し、caller_maps に即流す。
    // Phase 4: 低確信度 caller (BareNameOnly + generic name) は別バケット
    // (`typed_low_caller_maps`) へ振り分けて強い impact 信号を汚染しない。
    let t = std::time::Instant::now();
    log_phase("context.pass2", "start", 0);
    let cargo_graph_enabled = *cargo_layout_unchanged
        || (matches!(new_side_source, NewSideSource::WorkingTree)
            && file_contexts.iter().any(|ctx| ctx.lang_id == LangId::Rust)
            && rust_cargo_graph_unchanged(&diff_blocks, diff_files, dir, sections));
    let pass2_maps = stream_caller_maps(
        &mut file_contexts,
        &all_symbol_names,
        &sym_ix,
        dir,
        Pass2Evidence {
            contracts: &contracts,
            options,
            java_constructors: &java_constructors,
            constructors,
            narrowed: &narrowed,
            removals: &removals,
            swift_targets: swift_targets::Targets::new(dir, &new_side_source),
            reexport_moves: &reexport_moves,
            cargo_graph_enabled,
            rust_project: rust_project.into_inner().unwrap_or_else(build_project),
            analysis,
        },
    )?;
    log_phase("context.pass2", "end", t.elapsed().as_millis());
    let crate::engine::impact::pass2::StreamCallerMaps {
        truncations,
        implementations,
        mut caller_maps,
        mut low_caller_maps,
        mut informational_caller_maps,
        string_pool,
        ts_alias_references,
        removed_uses,
        rejected_calls,
        narrowed_uses,
    } = pass2_maps;
    let mut leftovers = if removed_uses.is_empty() {
        Vec::new()
    } else {
        removals.leftovers(removed_uses, &versions)
    };
    leftovers.extend(field_leftovers);
    let mut removed_impacts = removed::Impacts::new(&removals, leftovers, diff_files);
    let stale = stale_calls::Input {
        dir,
        changes: &callables,
        rejected_calls: &rejected_calls,
        narrowed: &narrowed,
        uses: &narrowed_uses,
        diff_files,
        versions: &versions,
        sections,
    };
    let mut stale_calls = stale_calls::StaleCalls::find(&stale, |context, path, line, name| {
        let callers = string_pool
            .find(path)
            .and_then(|path| caller_maps[context].get(&(path, line)));
        callers.is_some_and(|(_, symbols)| {
            let mut symbols = symbols.iter();
            symbols.any(|&(_, symbol)| {
                *crate::language::normalize_identifier(
                    file_contexts[context].lang_id,
                    string_pool.get(symbol),
                ) == *name
            })
        })
    });

    // Pass 3/4 融合: 各 FileContext を 1 件ずつ取り出し、de-intern → FileImpact → callback → drop。
    // 旧実装は `Vec<CallerMap>` 全件を String 化してから `FileImpact` を作っていたため、
    // 中間表現が 2 重に materialize されて RSS の 0.7-1.2 GB を食っていた（codex 分析）。
    // さらに streaming callback で呼び出し側（CLI）へ即渡し、`Vec<FileImpact>` の累積も廃止する。
    let t = std::time::Instant::now();
    log_phase("context.pass34", "start", 0);
    let mut unverified = UnverifiedObjectMembers::new();
    let mut other_types = other_types::OtherTypes::new(dir);
    for (fc_ix, mut ctx) in file_contexts.into_iter().enumerate() {
        for impact in removed_impacts.before(Some(&ctx.new_path)) {
            on_file_impact(impact)?;
        }
        for (name, change) in &ctx.object_member_changes {
            if change.queried_type
                || change.written
                || change
                    .unproved_read
                    .load(std::sync::atomic::Ordering::Relaxed)
            {
                unverified
                    .entry(ctx.new_path.clone())
                    .or_default()
                    .insert(name.clone());
            }
        }
        let typed_map = std::mem::take(&mut caller_maps[fc_ix]);
        let typed_low_map = std::mem::take(&mut low_caller_maps[fc_ix]);
        let typed_informational_map = std::mem::take(&mut informational_caller_maps[fc_ix]);
        let caller_map = decode_caller_map(typed_map, &string_pool);
        let low_caller_map = decode_caller_map(typed_low_map, &string_pool);
        let informational_caller_map = decode_caller_map(typed_informational_map, &string_pool);
        let changed_methods = std::mem::take(&mut ctx.changed_methods);
        let mut impact =
            build_file_impact(ctx, caller_map, low_caller_map, informational_caller_map);
        other_types.drop_from(&changed_methods, &mut impact);
        removed_impacts.add_to(&mut impact);
        stale_calls.add_to(fc_ix, &mut impact);
        contracts::attach(&implementations, &mut impact);
        // affected_symbols / impacted_callers / signature_changes / low_confidence_callers /
        // informational_callers が
        // すべて空の FileImpact は解析対象外（AST が抽出できなかった minified / dist / 生成物
        // ファイル等）なので出力せずスキップする。大規模リポジトリでは dist/*.js 等で数千件の
        // 空 FileImpact が発生し、stdout への書き出しだけで数 GB に達するのを防ぐ。
        if has_no_findings(&impact) {
            continue;
        }
        on_file_impact(impact)?;
        // caller_map / typed_map は scope 終了で drop、FileImpact は callback に consume される。
    }
    for impact in removed_impacts.before(None) {
        on_file_impact(impact)?;
    }
    drop(caller_maps);
    drop(low_caller_maps);
    drop(informational_caller_maps);
    drop(string_pool);
    log_phase("context.pass34", "end", t.elapsed().as_millis());

    Ok(ReviewImpactEvidence {
        truncations,
        implementations,
        unverified_object_members: unverified,
        ts_alias_references,
        bindings,
    })
}

/// 出力する検出が 1 つも無い FileImpact (affected_symbols・impacted_callers・signature_changes・
/// low_confidence_callers・informational_callers がすべて空)。2 つの組み立て経路で同じ規則にする。
fn has_no_findings(impact: &FileImpact) -> bool {
    impact.affected_symbols.is_empty()
        && impact.impacted_callers.is_empty()
        && impact.signature_changes.is_empty()
        && impact.low_confidence_callers.is_empty()
        && impact.informational_callers.is_empty()
}

/// cross-file 参照が不要なケース（affected 無しなど）の軽量組み立て。
fn assemble_without_cross_file(file_contexts: Vec<FileContext>) -> Vec<FileImpact> {
    file_contexts
        .into_iter()
        .map(|ctx| FileImpact {
            path: ctx.new_path,
            hunks: ctx.hunks,
            affected_symbols: ctx.affected,
            signature_changes: ctx.sig_changes,
            impacted_callers: Vec::new(),
            low_confidence_callers: Vec::new(),
            informational_callers: Vec::new(),
        })
        .collect()
}

/// Pass 1 で解析する new 側ソースの読み出し元。
///
/// `--git --staged` の diff は「base と index」の差分なので、hunk の new 側行番号は index の
/// 内容を指す。作業ツリーを読むと、未ステージの変更 (先頭への関数追加など) の分だけ行が
/// ずれて別のシンボルを affected と判定し、本来の変更の呼び出し側を見逃す。
enum NewSideSource {
    WorkingTree,
    /// index (stage 0) を常駐 `git cat-file --batch` で読む (`git_show_blob` と同じ cwd 相対規約)。
    /// `None` は `dir` が UTF-8 で表せない場合で、全ファイルを「読めない」として扱う。
    Index(Option<crate::commands::GitBlobBatch>),
}

impl NewSideSource {
    fn open(new_side: crate::models::impact::DiffNewSide, dir: &Path) -> Self {
        match new_side {
            crate::models::impact::DiffNewSide::WorkingTree => Self::WorkingTree,
            crate::models::impact::DiffNewSide::Index => {
                Self::Index(dir.to_str().map(crate::commands::GitBlobBatch::index))
            }
        }
    }

    /// diff の new 側パス `rel_path` (`dir` 相対) を読んでよいか。
    ///
    /// 絶対パスと `..` は常に拒否する。作業ツリーから読むときだけ、実体の存在とワークスペース
    /// 境界 (symlink で外を指していないか) を確かめる。`--staged` は new 側を index の blob から
    /// 読み、作業ツリーのファイルを開かないので、作業ツリーで消した (移した) ファイルも読む
    /// (blob の読み出しは作業ツリーの symlink を辿らない)。
    fn accessible(&self, dir: &Path, rel_path: &str) -> bool {
        if !is_safe_diff_path(rel_path) {
            return false;
        }
        match self {
            Self::WorkingTree => {
                let file_path = dir.join(rel_path);
                // fail-closed: canonicalize 失敗時も読まない
                file_path.exists()
                    && std::fs::canonicalize(&file_path)
                        .ok()
                        .zip(std::fs::canonicalize(dir).ok())
                        .is_some_and(|(canonical, canonical_dir)| {
                            canonical.starts_with(&canonical_dir)
                        })
            }
            Self::Index(_) => true,
        }
    }

    /// 読めなければ食い違った内容で判定しないよう `None` (このファイルは解析しない)。
    fn read(&self, file_path: &Path, rel_path: &str) -> Option<parser::SourceBuf> {
        match self {
            Self::WorkingTree => parser::read_file(Utf8Path::new(file_path.to_str()?)).ok(),
            // 作業ツリー経路 (`parser::read_file`) と同じ 100MB 上限。
            Self::Index(reader) => reader
                .as_ref()?
                .read_limited(rel_path, crate::commands::MAX_INPUT_SIZE)
                .map(parser::SourceBuf::Vec),
        }
    }

    /// `accessible` を満たすときだけ `rel_path` を読む。
    fn read_checked(&self, dir: &Path, rel_path: &str) -> Option<parser::SourceBuf> {
        self.accessible(dir, rel_path)
            .then(|| self.read(&dir.join(rel_path), rel_path))
            .flatten()
    }
}

/// シンボルの全行 (`sym_start..=sym_end`, 0-indexed) が新規追加行 (`changed_new_lines`)
/// に含まれるか。全行が `+` 行なら、そのシンボルは純粋な新規追加 (既存行の書き換えでない)。
fn symbol_lines_all_added(
    sym_start: usize,
    sym_end: usize,
    changed_new_lines: &std::collections::HashSet<usize>,
) -> bool {
    (sym_start..=sym_end).all(|l| changed_new_lines.contains(&l))
}

/// 変更ファイル単位で作り、impl の選別・影響抽出・宣言の再照合で共有する。
struct HunkIndex<'a> {
    hunks: &'a [HunkInfo],
    facts: Option<&'a diff::ChangedLineFacts>,
    has_removals: Vec<bool>,
    ordered: bool,
}

fn hunk_range(hunk: &HunkInfo) -> std::ops::Range<usize> {
    let start = hunk.new_start.saturating_sub(1);
    start..start.saturating_add(hunk.new_count)
}

impl<'a> HunkIndex<'a> {
    fn new(hunks: &'a [HunkInfo], facts: Option<&'a diff::ChangedLineFacts>) -> Self {
        // 外部 diff の行数は極端に大きいことがある。実際に出現した追加行だけを数える。
        let mut added: Vec<_> = facts
            .into_iter()
            .flat_map(|f| f.added_lines.iter().copied())
            .collect();
        added.sort_unstable();
        let has_removals = hunks
            .iter()
            .map(|hunk| hunk_has_removed_lines(hunk, &added))
            .collect();
        let ordered = hunks.is_sorted_by(|a, b| hunk_range(a).end <= hunk_range(b).start);
        Self {
            hunks,
            facts,
            has_removals,
            ordered,
        }
    }

    fn candidates(&self, start: usize, end: usize) -> impl Iterator<Item = (&HunkInfo, bool)> {
        // 区間が重なる・前後する入力は、先に一致した hunk を優先するため並べ替えない。
        let mut indices = 0..self.hunks.len();
        if self.ordered {
            // 純削除は幅が 0 なので、開始行と終端が一致する区間も候補に含める。
            indices.start = self.hunks.partition_point(|h| hunk_range(h).end < start);
            indices.end = self.hunks.partition_point(|h| hunk_range(h).start <= end);
        }
        indices.map(|i| (&self.hunks[i], self.has_removals[i]))
    }
}

#[cfg(test)]
thread_local! {
    static HUNK_COUNTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 純追加なら、旧側の行数（文脈行）と追加行数の和が新側の行数に一致する。
fn hunk_has_removed_lines(hunk: &HunkInfo, added: &[usize]) -> bool {
    #[cfg(test)]
    HUNK_COUNTS.set(HUNK_COUNTS.get() + 1);
    let range = hunk_range(hunk);
    let added_in_hunk = added.partition_point(|&line| line < range.end)
        - added.partition_point(|&line| line < range.start);
    hunk.old_count.saturating_add(added_in_hunk) != hunk.new_count
}

/// symbol range 内に削除位置 (gap) があるか。
///
/// gap は「その削除の直後に来る new 側行」なので、`gap == sym_start` は**シンボルの直前**
/// (前の空行・直前シンボルの末尾) からの削除を指し、シンボル内部の削除ではない。ここを
/// 含めると隣接シンボルを巻き込み、context-only ノイズの除去が別経路で無に帰す。
/// 逆にシンボル末尾行 (`gap == sym_end`) は本体最終行の直前からの削除なので含める。
fn symbol_range_has_deletion(
    sym_start: usize,
    sym_end: usize,
    deletion_gaps: &std::collections::HashSet<usize>,
) -> bool {
    deletion_gaps
        .iter()
        .any(|&gap| gap > sym_start && gap <= sym_end)
}

/// hunk をシンボル範囲と照合して affected シンボルを検出する。
///
/// `facts` が `Some` のときは、symbol range 内に `+` 行も削除位置 (gap) も無い
/// (= context 行だけで overlap した) symbol を除外する。
///
/// **追加行だけで判定してはいけない**: astro-sight 自身の diff 生成は context 3 行なので、
/// 行削除だけの hunk でも `new_count > 0` になる。追加行のみを見ると「range 内に `+` 行が
/// 無い」を理由に削除と重なった全シンボルが捨てられ、利用中の object literal メンバー削除の
/// ような破壊的変更が review / api / dead-code すべてで無音になる。
#[cfg(test)]
fn find_affected_symbols(
    syms: &[crate::models::symbol::Symbol],
    hunks: &[HunkInfo],
    facts: Option<&crate::engine::diff::ChangedLineFacts>,
) -> Vec<AffectedSymbol> {
    let index = HunkIndex::new(hunks, facts);
    syms.iter()
        .filter_map(|sym| {
            classify_symbol_change(sym, &index).map(|change_type| AffectedSymbol {
                qualified_name: None,
                change_evidence: None,
                name: sym.name.clone(),
                kind: symbol_kind_str(sym.kind).to_string(),
                change_type: change_type.to_string(),
            })
        })
        .collect()
}

/// シンボル 1 件の変更種別 (`"added"` / `"modified"`)。hunk と重ならない、または context
/// だけで重なるシンボルは `None` (判定規約は `find_affected_symbols` の doc 参照)。
///
/// `AffectedSymbol` は名前しか持たないため、同名のシンボルが複数あるファイルで affected の
/// 1 件がどのシンボルを指すかを後段 (`declaration`) が引き直すときにも使う。
fn classify_symbol_change(
    sym: &crate::models::symbol::Symbol,
    index: &HunkIndex<'_>,
) -> Option<&'static str> {
    let facts = index.facts;
    let changed_new_lines = facts.map(|f| &f.added_lines);
    let sym_start = sym.range.start.line;
    let sym_end = sym.range.end.line;
    for (hunk, has_removals) in index.candidates(sym_start, sym_end) {
        let range = hunk_range(hunk);
        let hunk_start = range.start;
        let hunk_end = range.end;

        // オーバーラップチェック。
        // tree-sitter の range.end.line は包含的（シンボル最終バイトが乗る行）
        // なので、通常 hunk では sym_end を含めて判定する。これにより単一行
        // シンボル（start==end）や複数行シンボルの最終行のみの変更も検出する。
        // ゼロ幅 hunk（pure-delete）は新ファイル側に行が無く、境界一致は
        // 隣接行の削除を指すため、従来どおり半開区間（< sym_end）で判定する。
        let overlaps = if hunk.new_count == 0 {
            hunk_start >= sym_start && hunk_start < sym_end
        } else {
            hunk_start <= sym_end && hunk_end > sym_start
        };
        if overlaps {
            // context-only overlap の除外: facts が Some かつ pure-delete でない
            // hunk について、symbol range 内に `+` 行も削除位置 (gap) も無ければ
            // context だけの overlap と判断して skip する。
            // pure-delete (new_count==0) は追加行も gap も持ちうるが、hunk 自体が
            // 削除位置そのものなので従来どおりフィルタを適用しない。
            if let Some(f) = facts
                && hunk.new_count > 0
                && !(sym_start..=sym_end).any(|l| f.added_lines.contains(&l))
                && !symbol_range_has_deletion(sym_start, sym_end, &f.deletion_gaps)
            {
                continue;
            }
            // change_type 判定:
            // - new_count==0: pure delete hunk。**"removed" にはしない** — `syms` は
            //   new 側ファイルを parse した結果なので、ここで見つかるシンボルは
            //   定義が残っている (完全に削除されたシンボルは syms に現れず、そもそも
            //   この関数に到達しない)。生存シンボル内部の行削除なので "modified"。
            //   同じ編集が `-U0` では "removed"、context 付き diff では "modified" に
            //   なるという入力形式依存の非対称もこれで解消する。
            // - シンボル全行が新規追加行 (changed_new_lines に全行含まれる) かつ
            //   その hunk に削除行が無い → "added"。既存ファイルの context 込み hunk
            //   (old_count>0) でも、純追加で挿入された新規シンボルを正しく "added" と
            //   判定する (Issue: 2026-06-14-antigravity-new-symbol-impact)。削除行の
            //   有無は old/new の行数整合から算術的に導出する (old 側 parse 不要)。
            //   近接削除を含む混在 hunk や複数 hunk にまたがるシンボルは all_added が
            //   崩れるため "modified" に倒れる (fail-closed、false negative を避ける)。
            // - hunk old_count==0: シンボル全体を hunk が覆う場合のみ "added"。hunk が
            //   部分的にしか覆わない場合は既存シンボル内への行追加なので "modified"。
            // - それ以外: "modified"。
            let all_added_no_removal = changed_new_lines
                .is_some_and(|cl| !has_removals && symbol_lines_all_added(sym_start, sym_end, cl));
            let change_type = if hunk.new_count == 0 {
                "modified"
            } else if all_added_no_removal {
                "added"
            } else if hunk.old_count == 0 {
                // hunk が sym 全体（包含的な最終行 sym_end を含む）を覆う場合のみ
                // "added"。hunk_end は排他的上限なので sym_end を含むには
                // hunk_end > sym_end が必要。部分的にしか覆わない場合は既存
                // シンボル内への追加なので "modified"（cross-file 探索の対象に残す）。
                let hunk_covers_symbol = hunk_start <= sym_start && hunk_end > sym_end;
                if hunk_covers_symbol {
                    "added"
                } else {
                    "modified"
                }
            } else {
                "modified"
            };
            // 最初に (context 以外で) 重なった hunk で決める (重複カウントを防止)。
            return Some(change_type);
        }
    }
    None
}

/// シンボルの範囲がいずれかの hunk とオーバーラップするか確認する。
fn symbol_overlaps_hunks(sym: &crate::models::symbol::Symbol, hunks: &[HunkInfo]) -> bool {
    hunks.iter().any(|h| {
        let hunk_start = h.new_start.saturating_sub(1);
        let hunk_end = hunk_start.saturating_add(h.new_count);
        // range.end.line は包含的なので通常 hunk は end を含めて判定する
        // （単一行シンボル・最終行のみの変更を取りこぼさない）。
        // ゼロ幅 hunk（pure-delete）は従来どおり半開区間で判定する。
        if h.new_count == 0 {
            hunk_start >= sym.range.start.line && hunk_start < sym.range.end.line
        } else {
            hunk_start <= sym.range.end.line && hunk_end > sym.range.start.line
        }
    })
}

/// 指定されたソース範囲を包含する最深の AST ノードを返す。
fn descendant_for_range<'a>(
    root: tree_sitter::Node<'a>,
    range: &crate::models::location::Range,
) -> Option<tree_sitter::Node<'a>> {
    let start = tree_sitter::Point {
        row: range.start.line,
        column: range.start.column,
    };
    let end = tree_sitter::Point {
        row: range.end.line,
        column: range.end.column,
    };
    root.descendant_for_point_range(start, end)
}

/// impl/class/trait/interface/enum ブロック内のメソッドの親型名を取得する。
///
/// Rust `impl Foo { fn bar() {} }` → `Some("Foo")` を返す
/// Rust `impl Trait for Foo { fn bar() {} }` → `Some("Foo")` を返す
/// Rust `trait Foo { fn bar() {} }` → `Some("Foo")` を返す
/// クラスベース言語 → クラス/トレイト/インタフェース/enum 名を返す
/// Zig `const Foo = struct { fn bar() {} };` → `Some("Foo")` を返す
///
/// PHP trait も親型として扱い、参照ファイルに現れる型名の照合に使う。
///
/// **namespace は意図的に対象外**: TS `internal_module` / C++ `namespace_definition`
/// は「scope」であって「親型」ではない。親型の照合に混ぜると非修飾呼び出しや
/// alias import を持つ正当な参照を落としてしまうため対象外とする。
fn find_parent_type_name(
    root: tree_sitter::Node,
    source: &[u8],
    symbol_range: &crate::models::location::Range,
    lang_id: LangId,
) -> Option<String> {
    let node = descendant_for_range(root, symbol_range)?;

    let mut current = Some(node);
    while let Some(n) = current {
        if lang_id == LangId::Php && n.kind() == "anonymous_class" {
            return None;
        }
        if n.kind() == "impl_item" && lang_id == LangId::Rust {
            return n
                .child_by_field_name("type")
                .and_then(|t| crate::engine::symbols::simple_type_name(t, source));
        }
        // Zig は `const Foo = struct { ... };` の形なので親型名は宣言ノード自身ではなく、
        // 1つ上の variable_declaration の identifier から取る。
        if lang_id == LangId::Zig
            && matches!(
                n.kind(),
                "struct_declaration" | "enum_declaration" | "union_declaration"
            )
            && let Some(name) = zig_container_binding_name(n, source)
        {
            return Some(name);
        }
        // クラス/トレイト/インタフェース/enum/protocol/record/struct 系の宣言ノード。
        // tree-sitter-php: class_declaration / trait_declaration / interface_declaration / enum_declaration
        // tree-sitter-{java,kotlin,c-sharp,typescript}: class_declaration / interface_declaration / enum_declaration
        // tree-sitter-typescript: abstract_class_declaration (TS abstract class)
        // tree-sitter-c-sharp: struct_declaration / record_declaration (C# 9+)
        // tree-sitter-cpp: class_specifier / struct_specifier / enum_specifier (C++11 enum class 含む)
        // tree-sitter-{python,ruby}: class_definition / class
        // tree-sitter-{ruby}: module / singleton_class
        // tree-sitter-rust: trait_item (trait 内メソッドの親)
        // tree-sitter-swift: protocol_declaration (protocol 内宣言の親)
        // tree-sitter-{go}: type_declaration を struct/interface 含めて拾うのは困難なため除外 (Go は別経路)
        if matches!(
            n.kind(),
            "class_declaration"
                | "abstract_class_declaration"
                | "class_definition"
                | "class_specifier"
                | "struct_specifier"
                | "struct_declaration"
                | "record_declaration"
                | "trait_declaration"
                | "trait_item"
                | "interface_declaration"
                | "protocol_declaration"
                | "enum_declaration"
                | "enum_specifier"
                | "module"
                | "module_declaration"
                | "singleton_class"
                | "class"
                | "object_declaration"
        ) {
            if let Some(name) = n
                .child_by_field_name("name")
                .and_then(|name| crate::engine::symbols::simple_type_name(name, source))
            {
                return Some(name);
            }
            // Python の `module` はファイル全体の根で、型ではなく名前も持たない。直下の文を
            // シンボルごとに調べ直さない。
            if lang_id == LangId::Python && n.kind() == "module" {
                return None;
            }
            // Ruby `class Foo` / `module Foo` は name フィールドではなく
            // 子ノードの constant / scope_resolution として配置される。
            // Kotlin の型名も name フィールドを持たず、直下の type_identifier にある。
            let count = n.named_child_count() as u32;
            for i in 0..count {
                if let Some(child) = n.named_child(i)
                    && (matches!(child.kind(), "constant" | "scope_resolution" | "identifier")
                        || (lang_id == LangId::Kotlin && child.kind() == "type_identifier"))
                    && let Ok(text) = child.utf8_text(source)
                {
                    return Some(text.to_string());
                }
            }
        }
        current = n.parent();
    }
    None
}

/// Zig の `const Foo = struct { ... };` 形式で、struct/enum/union 宣言ノードの
/// 親 variable_declaration から束縛名を取得する。
fn zig_container_binding_name(node: tree_sitter::Node, source: &[u8]) -> Option<String> {
    let parent = node.parent()?;
    if parent.kind() != "variable_declaration" {
        return None;
    }
    let count = parent.named_child_count() as u32;
    for i in 0..count {
        if let Some(child) = parent.named_child(i)
            && child.kind() == "identifier"
            && let Ok(text) = child.utf8_text(source)
        {
            return Some(text.to_string());
        }
    }
    None
}

/// diff パスが安全か検証する（絶対パスやトラバーサルコンポーネントを拒否）。
pub(crate) fn is_safe_diff_path(path: &str) -> bool {
    if path.starts_with('/') || path.starts_with('\\') {
        return false;
    }
    for component in path.split(['/', '\\']) {
        if component == ".." {
            return false;
        }
    }
    true
}

/// diff 内で実際に変更されたファイルパスを言語判定用に取り出す。
/// 削除 diff は `new_path` が `/dev/null` になるため、旧パスで判定する。
fn diff_file_path_for_language(df: &DiffFile) -> &str {
    if df.new_path == "/dev/null" {
        &df.old_path
    } else {
        &df.new_path
    }
}

/// lexer-only (case-insensitive) 言語だけの diff を skip すべきかを判定する。
///
/// `diff_files_all_case_insensitive` の結果と、デバッグ用の強制無効化 env
/// `ASTRO_SIGHT_FORCE_CI_LANG_IMPACT=1` の読み取りを 1 箇所にまとめる。
/// context (`analyze_impact_streaming`) と review (`cmd_review`) が同じ入力
/// (`parse_unified_diff` の結果) に対して同じ判定をするため、env 名や条件が
/// 片方だけ変わって挙動が食い違うのを防ぐ。
///
/// Pass 2 の `all_file_contexts_case_insensitive` は同じ趣旨だが **入力集合が違う**
/// (Pass 1 の存在/境界/parse フィルタ通過後の FileContext)。多層防御として意図的に
/// 別判定のままにしており、ここへ寄せて統合してはいけない。
pub(crate) fn should_skip_ci_only_diff(diff_files: &[DiffFile]) -> bool {
    if !diff_files_all_case_insensitive(diff_files) {
        return false;
    }
    std::env::var("ASTRO_SIGHT_FORCE_CI_LANG_IMPACT")
        .ok()
        .as_deref()
        != Some("1")
}

/// diff の解析対象が case-insensitive 言語だけかどうかを判定する。
///
/// Xojo などの case-insensitive GLR 系 grammar は小さな diff でも parse 時に
/// メモリが線形膨張するため、対象がそれらの言語だけなら Pass1 すら起動しない。
/// `/dev/null` を含む削除 diff では旧パスを使い、削除だけの Xojo 変更も確実に skip する。
pub(crate) fn diff_files_all_case_insensitive(diff_files: &[DiffFile]) -> bool {
    let mut seen_analyzable_file = false;

    for df in diff_files {
        let path = diff_file_path_for_language(df);
        if path == "/dev/null" || !is_safe_diff_path(path) {
            continue;
        }

        let Ok(lang) = LangId::from_path(Utf8Path::new(path)) else {
            return false;
        };
        seen_analyzable_file = true;
        if !lang.is_case_insensitive() {
            return false;
        }
    }

    seen_analyzable_file
}

/// cross-file 参照フィルタリング用の言語互換グループ。
///
/// 同一グループの言語は互いのシンボルを参照可能
/// （例: JS/TS/TSX は import を共有、C/C++ はヘッダを共有、Java/Kotlin は JVM を共有）。
/// グループ間のマッチ（例: Bash スクリプト内の Rust `command`）は偽陽性。
fn lang_compat_group(lang: LangId) -> u8 {
    match lang {
        LangId::Rust => 0,
        LangId::C | LangId::Cpp => 1,
        LangId::Python => 2,
        LangId::Javascript | LangId::Typescript | LangId::Tsx => 3,
        LangId::Go => 4,
        LangId::Java | LangId::Kotlin => 5,
        LangId::Swift => 6,
        LangId::CSharp => 7,
        LangId::Php => 8,
        LangId::Ruby => 9,
        LangId::Bash => 10,
        LangId::Zig => 11,
        LangId::Xojo => 12,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `diff` が Cargo の入力を変えないか (変えないと確かめられるか) を、Rust のソースの追加・削除を
    /// 許さない側と許す側 (reexport) の組で返す。
    fn cargo_inputs_unchanged(diff: &str) -> (bool, bool) {
        let scan = diff::scan_blocks(diff);
        let files = diff::parse_unified_diff(diff);
        (
            rust_cargo_inputs_unchanged(&scan, &files, false),
            rust_cargo_inputs_unchanged(&scan, &files, true),
        )
    }

    #[test]
    fn cargo_graph_requires_a_verified_package_description_edit() {
        let dir = tempfile::tempdir().unwrap();
        let header = "diff --git a/Cargo.toml b/Cargo.toml\nindex aaa..bbb 100644\n--- a/Cargo.toml\n+++ b/Cargo.toml\n";
        let graph_unchanged = |manifest: &str, hunk: &str| {
            std::fs::write(dir.path().join("Cargo.toml"), manifest).unwrap();
            let input = format!("{header}{hunk}");
            assert_eq!(cargo_inputs_unchanged(&input), (false, false));
            rust_cargo_graph_unchanged(
                &diff::scan_blocks(&input),
                &diff::parse_unified_diff(&input),
                dir.path(),
                &diff::FileSections::split(&input),
            )
        };
        let package = "[package]\nname = 'a'\n";
        let described = format!("{package}description = 'new'\n");
        let edit = "@@ -3 +3 @@\n-description = 'old'\n+description = 'new'\n";
        assert!(graph_unchanged(&described, edit));
        assert!(graph_unchanged(
            package,
            "@@ -3 +2,0 @@\n-description = 'old'\n"
        ));
        // ハンクだけでは、同名の依存や変更前の TOML の破損を区別できない。
        assert!(!graph_unchanged(
            "[package]\n[dependencies]\ndescription = 'new'\n",
            edit
        ));
        assert!(!graph_unchanged(
            &described,
            "@@ -3 +3 @@\n-description = [\n+description = 'new'\n"
        ));
        assert!(!graph_unchanged(
            &described,
            "@@ -3 +3 @@\n-description = 'old'\n+description = 'other'\n"
        ));
        assert!(!graph_unchanged(
            &described,
            "@@ -3 +3,2 @@\n-description = 'old'\n+description = 'new'\n"
        ));
        assert!(!graph_unchanged(
            &format!("{described}[lib]\npath = 'other.rs'\n"),
            "@@ -3 +3,3 @@\n-description = 'old'\n+description = 'new'\n+[lib]\n+path = 'other.rs'\n",
        ));
    }

    #[test]
    fn rust_cargo_inputs_unchanged_reads_every_diff_block() {
        // 対照: Rust のソースや Rust でないファイルの内容・mode の変更、内容も変えた Rust でない
        // ファイルの rename (mode が出る)、空の diff は構成を変えない。
        for diff in [
            "diff --git a/src/lib.rs b/src/lib.rs\nindex aaa..bbb 100644\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-a\n+b\n",
            // 引用を解いて同一パスだと確認できる Rust のソース。
            "diff --git \"a/src/x\\ty.rs\" \"b/src/x\\ty.rs\"\nindex aaa..bbb 100644\n--- \"a/src/x\\ty.rs\"\n+++ \"b/src/x\\ty.rs\"\n@@ -1 +1 @@\n-a\n+b\n",
            "diff --git a/notes.bin b/notes.bin\nindex aaa..bbb 100644\nBinary files a/notes.bin and b/notes.bin differ\n",
            "diff --git a/a.md b/b.md\nsimilarity index 80%\nrename from a.md\nrename to b.md\nindex aaa..bbb 100644\n--- a/a.md\n+++ b/b.md\n@@ -1 +1 @@\n-a\n+b\n",
            "diff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\n",
            "",
            // 手で書いた diff (`index` 行の無い `diff --git` と git 以外の unified diff) の、本文の
            // ある同じパスの変更と追加は通常のファイルとして読む。
            "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-a\n+b\n",
            "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-a\n+b\n",
            "--- /dev/null\n+++ b/notes/new.md\n@@ -0,0 +1 @@\n+a\n",
            "diff --git a/notes/new.md b/notes/new.md\n--- /dev/null\n+++ b/notes/new.md\n@@ -0,0 +1 @@\n+a\n",
            "diff --git a/notes/old.md b/notes/old.md\n--- a/notes/old.md\n+++ /dev/null\n@@ -1 +0,0 @@\n-a\n",
            // astro-sight が未追跡のファイルに合成する追加の diff。
            "diff --git a/notes/new.md b/notes/new.md\nnew file mode 100644\n--- /dev/null\n+++ b/notes/new.md\n@@ -0,0 +1 @@\n+a\n",
        ] {
            assert_eq!(cargo_inputs_unchanged(diff), (true, true), "{diff}");
        }
        // Rust のソースの追加は、reexport の側だけ許す (今までどおり。mode の行を省いた手書きも)。
        for diff in [
            "diff --git a/src/new.rs b/src/new.rs\nnew file mode 100644\nindex 0000000..bbb\n--- /dev/null\n+++ b/src/new.rs\n@@ -0,0 +1 @@\n+a\n",
            "diff --git a/src/new.rs b/src/new.rs\n--- /dev/null\n+++ b/src/new.rs\n@@ -0,0 +1 @@\n+a\n",
        ] {
            assert_eq!(cargo_inputs_unchanged(diff), (false, true), "{diff}");
        }
        // 構成を変えたとみなす形 (Issue #374・#377)。
        for diff in [
            // binary と扱われる manifest の変更。
            "diff --git a/b/Cargo.toml b/b/Cargo.toml\nindex aaa..bbb 100644\nBinary files a/b/Cargo.toml and b/b/Cargo.toml differ\n",
            // gitlink の更新と追加。
            "diff --git a/b b/b\nindex aaa..bbb 160000\n--- a/b\n+++ b/b\n@@ -1 +1 @@\n-Subproject commit aaa\n+Subproject commit bbb\n",
            "diff --git a/b b/b\nnew file mode 160000\nindex 0000000..bbb\n--- /dev/null\n+++ b/b\n@@ -0,0 +1 @@\n+Subproject commit bbb\n",
            "diff --git a/b b/b\ndeleted file mode 160000\nindex aaa..0000000\n--- a/b\n+++ /dev/null\n@@ -1 +0,0 @@\n-Subproject commit aaa\n",
            "diff --git a/b b/b\nindex aaa..bbb 160000\n--- a/b\n+++ b/b\n@@ -1 +1 @@\n-Subproject commit aaa\n+Subproject commit bbb-dirty\n",
            // directory の rename は配下の Rust ソースを移しうる。
            "diff --git a/b/src/calls b/c/src/calls\nold mode 040000\nnew mode 040000\nsimilarity index 100%\nrename from b/src/calls\nrename to c/src/calls\n",
            // 内容が同じ rename (mode が出ず、gitlink の rename と区別できない)。
            "diff --git a/a.md b/b.md\nsimilarity index 100%\nrename from a.md\nrename to b.md\n",
            "diff --git a/b/src/x.rs b/c/src/x.rs\nsimilarity index 100%\nrename from b/src/x.rs\nrename to c/src/x.rs\n",
            // 旧新を比べられない Rust のソース (binary・復元できないクォート)。
            "diff --git a/src/lib.rs b/src/lib.rs\nindex aaa..bbb 100644\nBinary files a/src/lib.rs and b/src/lib.rs differ\n",
            "diff --git \"a/src/x\\377.rs\" \"b/src/x\\377.rs\"\nindex aaa..bbb 100644\n--- \"a/src/x\\377.rs\"\n+++ \"b/src/x\\377.rs\"\n@@ -1 +1 @@\n-a\n+b\n",
            // クォートした見出しの manifest。
            "diff --git \"a/x\\ty/Cargo.toml\" \"b/x\\ty/Cargo.toml\"\nindex aaa..bbb 100644\n--- \"a/x\\ty/Cargo.toml\"\n+++ \"b/x\\ty/Cargo.toml\"\n@@ -1 +1 @@\n-a\n+b\n",
            // 読み切れない入力。
            "diff --cc src/lib.rs\nindex aaa,bbb..ccc\n",
            // mode が出ない: 中だけが dirty な gitlink (本文で分かる) と、手で書いた rename。
            "diff --git a/b b/b\n--- a/b\n+++ b/b\n@@ -1 +1 @@\n-Subproject commit aaa\n+Subproject commit aaa-dirty\n",
            "--- a/notes/a.md\n+++ b/notes/b.md\n@@ -1 +1 @@\n-a\n+b\n",
            // symlink と通常のファイルで mode の根拠が矛盾する。
            "diff --git a/x b/x\nold mode 100644\nnew mode 100644\nindex aaa..bbb 120000\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n",
            // symlink の付け替えと、通常のファイルから symlink への型の変更 (削除と追加の組)。
            "diff --git a/crates/b b/crates/b\nindex aaa..bbb 120000\n--- a/crates/b\n+++ b/crates/b\n@@ -1 +1 @@\n-../x\n+../y\n",
            "diff --git a/src/x.rs b/src/x.rs\ndeleted file mode 100644\nindex aaa..0000000\n--- a/src/x.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-a\ndiff --git a/src/x.rs b/src/x.rs\nnew file mode 120000\nindex 0000000..bbb\n--- /dev/null\n+++ b/src/x.rs\n@@ -0,0 +1 @@\n+y.rs\n\\ No newline at end of file\n",
        ] {
            assert_eq!(cargo_inputs_unchanged(diff), (false, false), "{diff}");
        }
    }

    // SymbolKind → 文字列マッピングの検証
    #[test]
    fn symbol_kind_str_mapping() {
        use crate::models::symbol::SymbolKind;

        assert_eq!(symbol_kind_str(SymbolKind::Function), "function");
        assert_eq!(symbol_kind_str(SymbolKind::Method), "method");
        assert_eq!(symbol_kind_str(SymbolKind::Class), "class");
        assert_eq!(symbol_kind_str(SymbolKind::Module), "module");
    }

    // 通常の相対パスは安全と判定される
    #[test]
    fn is_safe_diff_path_normal() {
        assert!(is_safe_diff_path("src/main.rs"));
        assert!(is_safe_diff_path("a/b/c.txt"));
    }

    // 絶対パスは拒否される
    #[test]
    fn is_safe_diff_path_absolute() {
        assert!(!is_safe_diff_path("/etc/passwd"));
    }

    // ディレクトリトラバーサルを含むパスは拒否される
    #[test]
    fn is_safe_diff_path_traversal() {
        assert!(!is_safe_diff_path("src/../etc/passwd"));
        assert!(!is_safe_diff_path("../secret"));
    }

    // Windows 形式の絶対パスは拒否される
    #[test]
    fn is_safe_diff_path_windows_absolute() {
        assert!(!is_safe_diff_path("\\windows\\system32"));
    }

    fn diff_file(old_path: &str, new_path: &str) -> DiffFile {
        DiffFile {
            old_path: old_path.to_string(),
            new_path: new_path.to_string(),
            hunks: Vec::new(),
            deleted_old_source: None,
        }
    }

    // Xojo などの CI 言語だけの diff は Pass1 より前にスキップ対象になる
    #[test]
    fn diff_files_all_case_insensitive_accepts_xojo_change() {
        let files = vec![diff_file("sample.xojo_code", "sample.xojo_code")];
        assert!(diff_files_all_case_insensitive(&files));
    }

    // 削除 diff は new_path が /dev/null になるため旧パスで CI 言語判定する
    #[test]
    fn diff_files_all_case_insensitive_uses_old_path_for_deletion() {
        let files = vec![diff_file("sample.xojo_code", "/dev/null")];
        assert!(diff_files_all_case_insensitive(&files));
    }

    // 非 CI 言語が混ざる diff は通常解析に回す
    #[test]
    fn diff_files_all_case_insensitive_rejects_mixed_languages() {
        let files = vec![
            diff_file("sample.xojo_code", "sample.xojo_code"),
            diff_file("src/lib.rs", "src/lib.rs"),
        ];
        assert!(!diff_files_all_case_insensitive(&files));
    }

    // 同じ言語互換グループに属するペアは同じ値を返す
    #[test]
    fn lang_compat_group_same() {
        assert_eq!(
            lang_compat_group(LangId::Javascript),
            lang_compat_group(LangId::Typescript)
        );
        assert_eq!(
            lang_compat_group(LangId::Javascript),
            lang_compat_group(LangId::Tsx)
        );
        assert_eq!(
            lang_compat_group(LangId::Java),
            lang_compat_group(LangId::Kotlin)
        );
        assert_eq!(lang_compat_group(LangId::C), lang_compat_group(LangId::Cpp));
    }

    // 異なる言語互換グループは異なる値を返す
    #[test]
    fn lang_compat_group_different() {
        assert_ne!(
            lang_compat_group(LangId::Rust),
            lang_compat_group(LangId::Python)
        );
        assert_ne!(
            lang_compat_group(LangId::Go),
            lang_compat_group(LangId::Ruby)
        );
    }

    /// ヘルパー: テスト用シンボルを生成する
    /// テスト用: 追加行のみを持つ `ChangedLineFacts` を作る (削除位置なし)。
    fn added_only(
        added: &std::collections::HashSet<usize>,
    ) -> crate::engine::diff::ChangedLineFacts {
        crate::engine::diff::ChangedLineFacts {
            added_lines: added.clone(),
            deletion_gaps: std::collections::HashSet::new(),
        }
    }

    /// テスト用: 削除位置 (gap) のみを持つ `ChangedLineFacts` を作る (追加行なし)。
    fn deletions_only(gaps: &[usize]) -> crate::engine::diff::ChangedLineFacts {
        crate::engine::diff::ChangedLineFacts {
            added_lines: std::collections::HashSet::new(),
            deletion_gaps: gaps.iter().copied().collect(),
        }
    }

    fn make_sym(name: &str, start_line: usize, end_line: usize) -> crate::models::symbol::Symbol {
        use crate::models::location::{Point, Range};
        crate::models::symbol::Symbol {
            name: name.to_string(),
            kind: crate::models::symbol::SymbolKind::Function,
            range: Range {
                start: Point {
                    line: start_line,
                    column: 0,
                },
                end: Point {
                    line: end_line,
                    column: 0,
                },
            },
            doc: None,
            complexity: None,
            container: None,
            children: vec![],
            name_range: None,
            name_span: None,
        }
    }

    /// pure-delete hunk（new_count=0）がシンボル開始行と一致する場合に検出される。
    ///
    /// change_type は "removed" ではなく "modified"。`find_affected_symbols` に渡す `syms` は
    /// **new 側ファイルを parse した結果**なので、ここで見つかるシンボルは定義が残っている
    /// (完全に削除されたシンボルは syms に現れず、そもそもこの関数に到達しない)。
    #[test]
    fn find_affected_pure_delete_at_symbol_start() {
        let sym = make_sym("foo", 4, 9);
        let hunk = HunkInfo {
            old_start: 5,
            old_count: 3,
            new_start: 5,
            new_count: 0,
        };
        let result = find_affected_symbols(&[sym], &[hunk], None);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].name, "foo");
        assert_eq!(result[0].change_type, "modified");
    }

    /// pure-delete hunk がシンボル内部にある場合も検出される
    #[test]
    fn find_affected_pure_delete_inside_symbol() {
        let sym = make_sym("bar", 2, 10);
        let hunk = HunkInfo {
            old_start: 6,
            old_count: 2,
            new_start: 6,
            new_count: 0,
        };
        let result = find_affected_symbols(&[sym], &[hunk], None);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].name, "bar");
    }

    /// pure-delete hunk がシンボル範囲外にある場合は検出されない
    #[test]
    fn find_affected_pure_delete_outside_symbol() {
        let sym = make_sym("baz", 10, 20);
        let hunk = HunkInfo {
            old_start: 5,
            old_count: 3,
            new_start: 5,
            new_count: 0,
        };
        let result = find_affected_symbols(&[sym], &[hunk], None);
        assert!(result.is_empty());
    }

    /// symbol_overlaps_hunks: pure-delete hunk でシンボル境界の検出
    #[test]
    fn symbol_overlaps_pure_delete_at_boundary() {
        let sym = make_sym("fn_at_boundary", 4, 9);
        let hunk = HunkInfo {
            old_start: 5,
            old_count: 3,
            new_start: 5,
            new_count: 0,
        };
        assert!(symbol_overlaps_hunks(&sym, &[hunk]));
    }

    /// 通常の hunk（new_count > 0）は従来通り動作する
    #[test]
    fn find_affected_normal_hunk() {
        let sym = make_sym("normal", 4, 9);
        let hunk = HunkInfo {
            old_start: 5,
            old_count: 2,
            new_start: 5,
            new_count: 3,
        };
        let result = find_affected_symbols(&[sym], &[hunk], None);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].change_type, "modified");
    }

    /// hunk が pure add で、シンボル全体を覆う場合は "added" 判定
    #[test]
    fn find_affected_pure_add_covering_whole_symbol_is_added() {
        // シンボル: line 4-9 (6 行)
        // hunk: 新規ファイル (old_count=0)、line 1 から 20 行追加 (シンボル全域カバー)
        let sym = make_sym("new_class", 4, 9);
        let hunk = HunkInfo {
            old_start: 0,
            old_count: 0,
            new_start: 1,
            new_count: 20,
        };
        let result = find_affected_symbols(&[sym], &[hunk], None);
        assert_eq!(result.len(), 1);
        assert_eq!(
            result[0].change_type, "added",
            "hunk がシンボル全体を覆う pure add は added"
        );
    }

    /// hunk が pure add でも、既存シンボル内の部分追加は "modified" 判定
    /// (既存関数本体に新規行を 1 行追加した場合などが該当する)
    #[test]
    fn find_affected_pure_add_inside_existing_symbol_is_modified() {
        // シンボル: line 4-9 (6 行) — 既存関数
        // hunk: line 6 から 1 行だけ pure add (関数本体内への部分追加)
        let sym = make_sym("existing_fn", 4, 9);
        let hunk = HunkInfo {
            old_start: 6,
            old_count: 0,
            new_start: 6,
            new_count: 1,
        };
        let result = find_affected_symbols(&[sym], &[hunk], None);
        assert_eq!(result.len(), 1);
        assert_eq!(
            result[0].change_type, "modified",
            "既存シンボル内への部分追加 (hunk が symbol を覆わない) は modified"
        );
    }

    #[test]
    fn find_affected_counts_additions_once_per_hunk() {
        let syms: Vec<_> = (1..=128).map(|line| make_sym("f", line, line)).collect();
        let facts = added_only(&(1..=128).collect());
        let mut hunk = HunkInfo {
            old_start: 1,
            old_count: 1,
            new_start: 1,
            new_count: 129,
        };
        for expected in ["added", "modified"] {
            HUNK_COUNTS.set(0);
            let result = find_affected_symbols(&syms, std::slice::from_ref(&hunk), Some(&facts));
            assert_eq!(result.len(), syms.len());
            assert!(result.iter().all(|sym| sym.change_type == expected));
            assert_eq!(HUNK_COUNTS.get(), 1);
            hunk.old_count += 1;
        }
    }

    #[test]
    fn find_affected_preserves_first_overlapping_hunk_in_input_order() {
        let syms = [make_sym("f", 4, 4)];
        let facts = added_only(&[4].into_iter().collect());
        let pure = HunkInfo {
            old_start: 1,
            old_count: 4,
            new_start: 1,
            new_count: 5,
        };
        let mixed = HunkInfo {
            old_start: 5,
            old_count: 2,
            new_start: 5,
            new_count: 2,
        };
        let mut hunks = [mixed, pure];
        assert_eq!(
            find_affected_symbols(&syms, &hunks, Some(&facts))[0].change_type,
            "modified"
        );
        hunks.reverse();
        assert_eq!(
            find_affected_symbols(&syms, &hunks, Some(&facts))[0].change_type,
            "added"
        );
    }

    #[test]
    fn find_affected_limits_huge_counts_to_actual_added_lines() {
        let syms = [make_sym("f", 8, 8)];
        let facts = added_only(&[8].into_iter().collect());
        let mut hunks = [
            HunkInfo {
                old_start: 1,
                old_count: 2,
                new_start: 1,
                new_count: 2,
            },
            HunkInfo {
                old_start: 3,
                old_count: 1,
                new_start: 3,
                new_count: usize::MAX,
            },
        ];
        assert_eq!(
            find_affected_symbols(&syms, &hunks, Some(&facts))[0].change_type,
            "modified"
        );
        hunks[1].old_count = usize::MAX;
        hunks[1].new_count = 7;
        assert_eq!(
            find_affected_symbols(&syms, &hunks, Some(&facts))[0].change_type,
            "modified"
        );
    }

    #[test]
    fn huge_hunk_range_does_not_overflow() {
        let sym = make_sym("normal", 4, 9);
        let hunk = HunkInfo {
            old_start: usize::MAX,
            old_count: 2,
            new_start: usize::MAX,
            new_count: 2,
        };

        let result = find_affected_symbols(
            std::slice::from_ref(&sym),
            std::slice::from_ref(&hunk),
            None,
        );
        assert!(result.is_empty());
        assert!(!symbol_overlaps_hunks(&sym, &[hunk]));
    }

    /// changed_new_lines が指定されている場合、context 行のみで overlap した
    /// symbol (= `+` 行が symbol range 内に 1 つも無い) は除外される
    /// (Issue 2026-05-14-private-const-and-unchanged-export-noise 修正 2)。
    #[test]
    fn find_affected_symbols_excludes_context_only_overlap() {
        // hunk 領域: line 41-78 (new_start=41, new_count=38) — 隣接 symbol を巻き込む幅
        // symbol replaceTemplate: line 42 (単一行、hunk 領域内だが + 行を含まない context)
        // changed_new_lines: 0-indexed 43-76 (実 + 行は symbol の line 42 の外)
        let sym = make_sym("replaceTemplate", 42, 42);
        let hunk = HunkInfo {
            old_start: 41,
            old_count: 3,
            new_start: 41,
            new_count: 38,
        };
        let mut changed = std::collections::HashSet::new();
        for l in 44..78usize {
            changed.insert(l - 1);
        }
        let result = find_affected_symbols(&[sym], &[hunk], Some(&added_only(&changed)));
        assert!(
            result.is_empty(),
            "context-only overlap (+ 行が symbol range 内に無い) は除外されるべき"
        );
    }

    /// changed_new_lines が指定されていても、symbol range 内に `+` 行が 1 つでも
    /// 含まれれば従来通り affected として残る。
    #[test]
    fn find_affected_symbols_keeps_overlap_with_actual_change() {
        let sym = make_sym("modified_fn", 43, 46);
        let hunk = HunkInfo {
            old_start: 41,
            old_count: 9,
            new_start: 41,
            new_count: 10,
        };
        let mut changed = std::collections::HashSet::new();
        changed.insert(43); // 0-indexed line 43 (= 1-indexed 44) は symbol range 内
        let result = find_affected_symbols(&[sym], &[hunk], Some(&added_only(&changed)));
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].name, "modified_fn");
        assert_eq!(result[0].change_type, "modified");
    }

    /// **削除のみの hunk** (context 付き = `new_count > 0`) と重なるシンボルが
    /// affected に残ること。
    ///
    /// astro-sight 自身の diff 生成 (`git_input.rs`) は `-U` 未指定 = context 3 行なので、
    /// 行削除には必ず context が付いて `new_count > 0` になる。旧実装の context-only
    /// フィルタは「symbol range 内に `+` 行が無い」だけを見ていたため、`+` 行を持たない
    /// 削除のみの hunk と重なった**全**シンボルが捨てられていた
    /// (`context --dir . --git` が `{"changes":[]}`、`impact --dir . --git` が無出力)。
    /// 利用中の object literal メンバー削除では review / api / dead-code がすべて無音になり、
    /// 実行時に落ちる破壊的変更が Stop hook を素通りしていた。
    ///
    /// 実 diff から `ChangedLineFacts` を組み立てて経路全体を通す (HunkInfo を手で組むと
    /// 旧テストと同じく「実運用では起きない new_count: 0」の前提に逃げてしまう)。
    #[test]
    fn find_affected_symbols_keeps_symbol_with_deletion_only_hunk() {
        // 0-indexed: 3 = `pub fn target() {`, 4 = `before();`, 5 = `after();`, 6 = `}`
        // 8..=10 = 直後の別関数 neighbor (削除の影響を受けない対照)
        let diff = "\
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,11 +1,10 @@
 // header
 // header
 // header
 pub fn target() {
     before();
-    removed();
     after();
 }
 
 pub fn neighbor() {
     untouched();
 }";
        let facts = crate::engine::diff::extract_changed_line_facts(diff, "src/lib.rs");
        assert!(
            facts.added_lines.is_empty(),
            "削除のみの hunk なので `+` 行は無い: {facts:?}"
        );
        // 削除の直後に来る new 側行は 0-indexed 5 (`    after();`)。
        assert_eq!(
            facts.deletion_gaps,
            std::collections::HashSet::from([5]),
            "削除位置は直後の new 側行として記録される: {facts:?}"
        );

        let hunks = crate::engine::diff::parse_unified_diff(diff)
            .into_iter()
            .find(|f| f.new_path == "src/lib.rs")
            .expect("diff file")
            .hunks;
        assert!(
            hunks.iter().all(|h| h.new_count > 0),
            "context 付き diff では削除のみの hunk でも new_count > 0: {hunks:?}"
        );

        let target = make_sym("target", 3, 6);
        let neighbor = make_sym("neighbor", 9, 11);
        let result = find_affected_symbols(&[target, neighbor], &hunks, Some(&facts));

        // 症状の固定: 削除と重なる target が残ること。
        assert_eq!(
            result.len(),
            1,
            "削除と重なるシンボルだけが affected に残ること: {result:?}"
        );
        assert_eq!(result[0].name, "target");
        assert_eq!(
            result[0].change_type, "modified",
            "生存シンボル内部の行削除は modified"
        );
    }

    /// 削除位置 (gap) はシンボル**直前**の削除を含まない。
    ///
    /// gap は「削除の直後に来る new 側行」なので、`gap == sym_start` は前の空行や直前
    /// シンボル末尾からの削除を指す。これを含めると隣接シンボルを巻き込み、context-only
    /// overlap を除去した意味が無くなる。逆に `gap == sym_end` (本体最終行の直前からの削除) と
    /// `gap == sym_end + 1` (シンボル直後の削除) の境界も同時に固定する。
    #[test]
    fn deletion_gap_at_symbol_start_does_not_make_symbol_affected() {
        let hunk = HunkInfo {
            old_start: 1,
            old_count: 12,
            new_start: 1,
            new_count: 11,
        };
        let sym_start = 4;
        let sym_end = 8;

        for (gap, want, label) in [
            (sym_start, false, "シンボル直前の削除は含めない"),
            (sym_start + 1, true, "シンボル内部の削除は含める"),
            (sym_end, true, "シンボル最終行の直前の削除は含める"),
            (sym_end + 1, false, "シンボル直後の削除は含めない"),
        ] {
            let facts = deletions_only(&[gap]);
            let result = find_affected_symbols(
                &[make_sym("s", sym_start, sym_end)],
                std::slice::from_ref(&hunk),
                Some(&facts),
            );
            assert_eq!(
                !result.is_empty(),
                want,
                "gap={gap}: {label} (result={result:?})"
            );
        }
    }

    /// pure-delete hunk (new_count==0) は追加行が空でも affected に残る
    /// (hunk 自体が削除位置なので context-only フィルタの対象外)。
    ///
    /// **この形の hunk は `-U0` でしか生成されない**。astro-sight 自身の diff 生成は
    /// context 3 行なので、行削除でも `new_count > 0` になる。旧実装はこのテストが
    /// `new_count: 0` で書かれていたため、実運用の context 付き diff で削除と重なった
    /// シンボルが全滅する乖離を検出できていなかった
    /// (回帰は `find_affected_symbols_keeps_symbol_with_deletion_only_hunk`)。
    #[test]
    fn find_affected_symbols_pure_delete_remains_with_empty_changed_lines() {
        let sym = make_sym("removed_fn", 4, 9);
        let hunk = HunkInfo {
            old_start: 5,
            old_count: 3,
            new_start: 5,
            new_count: 0,
        };
        let changed = std::collections::HashSet::new();
        let result = find_affected_symbols(&[sym], &[hunk], Some(&added_only(&changed)));
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].change_type, "modified");
    }

    /// 単一行シンボル（range.start.line == range.end.line）の変更が検出される。
    /// tree-sitter の range.end.line は包含的なので、単一行の const/type/1 行関数の
    /// API 破壊が impact/review から脱落してはならない（回帰: 2026-05-31）。
    #[test]
    fn find_affected_detects_single_line_symbol() {
        // 単一行シンボル: line 0 (start == end == 0)
        let sym = make_sym("MAX_RETRIES", 0, 0);
        let hunk = HunkInfo {
            old_start: 1,
            old_count: 1,
            new_start: 1,
            new_count: 1,
        };
        let mut changed = std::collections::HashSet::new();
        changed.insert(0); // 0-indexed line 0 が実変更行
        let result = find_affected_symbols(&[sym], &[hunk], Some(&added_only(&changed)));
        assert_eq!(result.len(), 1, "単一行シンボルの変更が検出されるべき");
        assert_eq!(result[0].name, "MAX_RETRIES");
        assert_eq!(result[0].change_type, "modified");
        // symbol_overlaps_hunks でも同様に単一行の境界を検出する
        let sym2 = make_sym("MAX_RETRIES", 0, 0);
        let hunk2 = HunkInfo {
            old_start: 1,
            old_count: 1,
            new_start: 1,
            new_count: 1,
        };
        assert!(symbol_overlaps_hunks(&sym2, &[hunk2]));
    }

    /// pure-add (old_count==0) が sym 先頭から始まっても、最終行（包含的な sym_end）を
    /// 覆わなければ "added" ではなく "modified"。range.end.line は包含的なので full-cover
    /// 判定には hunk_end > sym_end が必要で、off-by-one で "added" 誤判定すると cross-file
    /// 探索から脱落して false negative になる（回帰: 2026-05-31）。
    #[test]
    fn find_affected_pure_add_not_covering_last_line_is_modified() {
        let sym = make_sym("partial", 4, 9); // 6 行 (4..=9)
        let hunk = HunkInfo {
            old_start: 0,
            old_count: 0,
            new_start: 5, // hunk_start = 4 (sym_start と一致)
            new_count: 5, // hunk_end = 9 → 包含的な sym_end(9) を覆わない
        };
        let result = find_affected_symbols(&[sym], &[hunk], None);
        assert_eq!(result.len(), 1);
        assert_eq!(
            result[0].change_type, "modified",
            "最終行を覆わない pure-add は added ではなく modified"
        );
    }

    /// 既存ファイルの末尾/途中に新規シンボルを追加すると git diff が context 行を
    /// hunk に含めて old_count>0 になるが、シンボル全行が `+` 行 (削除なし) なら
    /// "added" と判定する (Issue: 2026-06-14-antigravity-new-symbol-impact)。
    /// これにより hook の `change_type != "added"` 除外で誤ブロッキングが消える。
    #[test]
    fn find_affected_context_hunk_new_symbol_all_added_no_removals_is_added() {
        // 新ファイル: 行1-3 既存 AppCfg (context), 行4 空行(+), 行5-8 新規 struct(+)
        // hunk: @@ -1,3 +1,8 @@ (old_count=3 の context 込み hunk)
        let sym = make_sym("AntigravityCfg", 4, 7); // 0-indexed 4..=7 (struct 4 行)
        let hunk = HunkInfo {
            old_start: 1,
            old_count: 3,
            new_start: 1,
            new_count: 8,
        };
        // changed_new_lines: 0-indexed 3..=7 (空行 + struct 全行が +)
        let mut changed = std::collections::HashSet::new();
        for l in 3..=7usize {
            changed.insert(l);
        }
        let result = find_affected_symbols(&[sym], &[hunk], Some(&added_only(&changed)));
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].name, "AntigravityCfg");
        assert_eq!(
            result[0].change_type, "added",
            "context 込み hunk でも全行 + (削除なし) の新規シンボルは added"
        );
    }

    /// シンボル全行が `+` 行でも、その hunk に削除行があれば (全面書き換え) "modified"。
    /// old/new 行数整合 (old_count + added_in_hunk != new_count) で削除を検出し、
    /// 既存シンボルの書き換えを "added" と誤判定して cross-file 探索から漏らさない。
    #[test]
    fn find_affected_full_rewrite_all_new_lines_but_hunk_has_removals_is_modified() {
        // hunk: @@ -1,3 +1,4 @@ (old 3 行削除 + new 4 行追加、全行書き換え)
        // new 側 sym range 0-indexed 0..=3 は全行 + だが、hunk に削除 3 行あり
        let sym = make_sym("rewritten", 0, 3);
        let hunk = HunkInfo {
            old_start: 1,
            old_count: 3,
            new_start: 1,
            new_count: 4,
        };
        let mut changed = std::collections::HashSet::new();
        for l in 0..=3usize {
            changed.insert(l);
        }
        let result = find_affected_symbols(&[sym], &[hunk], Some(&added_only(&changed)));
        assert_eq!(result.len(), 1);
        assert_eq!(
            result[0].change_type, "modified",
            "全行 + でも hunk に削除があれば書き換えなので modified (fail-closed)"
        );
    }

    /// 近接削除と新規シンボル追加が同一 hunk に混在する場合、新規シンボルが全行 + でも
    /// hunk に削除があるため "modified" に倒す (fail-closed)。削除が新規シンボルへ
    /// 影響する可能性を排除できないため保守的に扱い、false negative を避ける。
    #[test]
    fn find_affected_new_symbol_in_mixed_hunk_with_removal_is_modified_fail_closed() {
        // hunk @@ -1,3 +1,5 @@:
        //   line1 (context, new 行1)
        //  -old_line (削除)
        //  +struct NewType { (new 行2)
        //  +    field: i32,  (new 行3)
        //  +}                (new 行4)
        //   line5 (context, new 行5)
        let sym = make_sym("NewType", 1, 3); // 0-indexed 1..=3 (struct 3 行)
        let hunk = HunkInfo {
            old_start: 1,
            old_count: 3, // context2 + 削除1
            new_start: 1,
            new_count: 5, // context2 + 追加3
        };
        let mut changed = std::collections::HashSet::new();
        for l in 1..=3usize {
            changed.insert(l);
        }
        let result = find_affected_symbols(&[sym], &[hunk], Some(&added_only(&changed)));
        assert_eq!(result.len(), 1);
        assert_eq!(
            result[0].change_type, "modified",
            "削除を含む混在 hunk の新規シンボルは modified (fail-closed)"
        );
    }
}
