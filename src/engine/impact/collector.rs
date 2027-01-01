//! Pass 2 (streaming fold) で使う per-worker 状態と visitor 実装。
//!
//! - `WorkerState`: rayon fold の local state。chunk 内で再利用され、chunk 終了時に
//!   merge → drop される。
//! - `RefEventMini`: 1 件の reference event を最小サイズで保持する内部 struct。
//!   import 判定や呼び出し元の名前をフラグ・ID で持ち、参照行の文字列を複製しない。
//! - `ImpactCollector`: `refs::RefVisitor` を実装し、per-file visit の callback を
//!   直接受け取って `finish_file` で参照位置ごとのフィルタを適用する。
use lru::LruCache;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::engine::go_scope::GoFile;
use crate::engine::js_occurrence::JsSignatureSite;
use crate::engine::lexical_binding::LexicalBinding;
use crate::engine::optional_params;
use crate::engine::own_bindings::{self, OwnBindings};
use crate::engine::refs;
use crate::engine::symbols::js_module_exports::ModuleExports;
use crate::language::{LangId, normalize_identifier};

use super::import_facts::{
    RefFileFacts, RustEvidence, context_line_has_macro_invocation, is_rust_local_shadow_context,
    is_ts_local_shadow_context, lang_is_ts_family, ref_file_directly_imports_source,
    rust_ref_file_symbol_evidence, should_route_rust_ref_low, should_route_ts_importless_ref_low,
};
use super::js_import_uses::{self, Found};
use super::rust_owner_alias::PrivateCall;
use super::rust_path_owner::{PrivateDeclaration, ReaderSites, ReaderTokens};
use super::signature::same_top_level_arity;
use super::test_context::TestRegions;
use super::types::{StringPool, SymEntries, TypedCallerMap};
use super::{FileContext, ci_key, filters, lang_compat_group};

mod constructor_calls;
mod removed_uses;

/// per-worker の中間状態。per-file バッファ (`ref_hit` / `ref_events` / `def_events`) は
/// `finish_file` / `reset_buffers` で再利用されるため、巨大ファイルでも再割当ては発生しない。
pub(super) struct WorkerState {
    pub(super) truncations: Vec<crate::models::truncation::TruncationInfo>,
    pub(super) local_maps: Vec<TypedCallerMap>,
    /// Phase 4: 低確信度 caller (BareNameOnly + generic name) の振り分け先。
    /// `local_maps` と同じ shape (per FileContext) で並走し、`build_file_impact` で
    /// `low_confidence_callers` に変換される。
    pub(super) local_low_maps: Vec<TypedCallerMap>,
    /// import-only など blocking にはしない情報提供 caller の振り分け先。
    pub(super) local_informational_maps: Vec<TypedCallerMap>,
    /// 足した引数に届かない呼び出しの振り分け先。
    pub(super) local_unaffected_maps: Vec<TypedCallerMap>,
    /// 変更したファイルの番号と名前。同じ名前の別の宣言があり、呼び出しの指す先が変わりうる。
    pub(super) rivals: Vec<(u32, u32)>,
    /// TS/TSX/JS の名前衝突 false positive 抑制用 (Issue
    /// 2026-06-05-multi-attachment-conversations-fp 対応)。ref file ごとの import specifier
    /// basename 集合をキャッシュする。fail-closed: 構築失敗時は `None` を格納し、その ref は
    /// 「直接 import あり」相当として high impact 維持。
    pub(super) import_facts_cache: LruCache<String, Option<RefFileFacts>>,
    /// 別名の import の先を確かめるために読んだファイル。
    pub(super) alias_sources: LruCache<String, Option<super::import_aliases::ParsedFile>>,
    pub(super) ref_hit: Vec<bool>,
    pub(super) ref_events: Vec<RefEventMini>,
    pub(super) def_events: Vec<u32>,
    /// 消した宣言の名前が残ったファイル。
    pub(super) removed_uses: Vec<super::removed::FileUses>,
    /// 引数の並びを変えたコンストラクターの受け付けない、生成の呼び出し。
    pub(super) rejected_calls: Vec<super::stale_calls::RejectedCall>,
    /// 公開範囲を狭めたメンバーの利用。
    pub(super) narrowed_uses: Vec<super::narrowed::FileUses>,
}

/// 1 件の reference event を最小サイズで表現する。
///
/// import 判定と、構文木から引いた呼び出し元名をフラグ・ID で持ち、
/// `context` 文字列自体は保持しない（per-file buffer の heap を劇的に削減）。
/// sym_ix / line / column / caller_name_id / is_import_flag / confidence の計 24 B 構造体 + 1 bit + 1 byte。
pub(super) struct RefEventMini {
    pub(super) js_signature_site: JsSignatureSite,
    pub(super) sym_ix: u32,
    pub(super) line: u32,
    pub(super) column: u32,
    /// 名前付きの関数の外では u32::MAX。出力時に変更シンボル名を使う。
    pub(super) caller_name_id: u32,
    pub(super) is_import: bool,
    pub(super) rust_alias_import_used: bool,
    /// 0 = ExactOwner, 1 = InferredOwner, 2 = BareNameOnly。
    /// Phase 4 (impact ルーティング) で `BareNameOnly` + generic name のシンボル参照を
    /// `low_confidence_callers` へ振り分けるために使う。
    pub(super) confidence: u8,
    /// TS/TSX/JS / Rust の context 行で identifier がローカル binding で shadow されているか。
    /// `finish_file` の high vs low routing に使う (Issue 2026-06-05-multi-attachment-conversations-fp /
    /// Issue 2026-06-13-ai-status-json-symbol-fp)。
    pub(super) local_shadow_hint: bool,
    /// Barrel origin evidence only applies to a value/type use of the imported binding.
    pub(super) ts_import_binding_use: bool,
    ts_rebound_const_owner: u32,
    alias_owner: Option<u32>,
    /// Rust: context 行に macro 呼び出し (`ident!(` 等) があるか。証拠なしの bare identifier でも
    /// macro 引数なら macro 展開で path が補われ得るため high 維持する (fail-closed)。
    pub(super) ref_in_macro: bool,
    /// Rust: 標準のマクロの写し (`rust_path_owner::MacroCopy`) に対応した参照で、写しにこの名前を
    /// 名指す import・glob・経路があるか。マクロの引数の中の `use` は元のファイルの証拠に
    /// 現れないので、振り分けの証拠に足す。
    pub(super) rust_macro_evidence: RustEvidence,
    /// Rust: 型検査が通るコードでは関数を指しえない位置の参照 ([`rust_not_function_site`])。
    /// テストのモジュールの `use super::*;` だけが証拠のとき、これだけを低確信度にする (Issue #648)。
    pub(super) rust_not_function_site: bool,
    /// 旧新の選択ビルドが、この位置の束縛またはメソッドをともに確認した。
    rust_compiler_site: bool,
    /// Rust: 参照 identifier が `json!()` の callee 名そのものか。通常の関数/値シンボル変更では
    /// macro callee は別名前空間なので low に落とす一方、macro 引数は `ref_in_macro` で high 維持する。
    pub(super) rust_macro_callee: bool,
    /// `receiver.name` の field 位置。自由関数はこの構文で参照できない。
    pub(super) rust_receiver_member: bool,
    /// 関連関数を名指し得ない、マクロの外のドット呼び出し。
    rust_plain_dot_call: bool,
    /// 属性マクロが所有型や呼び出し方を書き換え得るドット呼び出し。
    rust_attribute_call: bool,
    /// Receiver member, associated path, or macro token that could name a method.
    pub(super) rust_method_syntax: bool,
    /// Written receiver type, or enclosing impl type for `self`; u32::MAX if unknown.
    pub(super) rust_explicit_method_owner_id: u32,
    pub(super) rust_private_call_target: PrivateCall,
    /// 呼び出し側で確認した具体型名。依存先の名前は空文字、所有元が不明なら u32::MAX。
    pub(super) rust_call_owner_id: u32,
    /// マクロ展開先のスコープに移り得る参照には、ファイルの可視性を適用しない。
    pub(super) rust_private_type_site: bool,
    rust_impl_trait_name: bool,
    /// Rust: 参照の名前を、参照元のクレートのそのモジュールで解決すると構文から言えるか
    /// ([`super::rust_macro_site::macro_site`])。言えなければ別のクレートの参照として除かない。
    pub(super) rust_name_site: super::rust_macro_site::MacroSite,
    rust_module_scope_site: bool,
    /// AST and project evidence identify this Rust reference as a standard crate name.
    pub(super) rust_std_origin: bool,
    /// Rust: 参照が callee でない関数値渡し (`register((a, my_system, b))` のタプル要素等)。
    /// シグネチャのみ変更 (arity 不変) の場合、トレイト境界に吸収されコンパイルが通る
    /// ことが多いため informational へ格下げする (Issue 2026-07-12 Bevy systemparam FP)。
    pub(super) fn_value_ref: bool,
    /// dot chain の直接読み出しパス。対象外は u32::MAX、文字列は既存 pool で共有する。
    pub(super) member_path_id: u32,
    pub(super) member_owner: u32,
    pub(super) jsx_shape_id: u32,
    /// 別名のない named import/export 以外は、全体利用の範囲を証明しない。
    pub(super) unproven_module_ref: bool,
    /// Rust 値束縛の証拠は変更元ごとの kind を確認して適用する。
    pub(super) rust_value_binding: bool,
    pub(super) rust_independent_pointer: bool,
    pub(super) rust_collection_value: bool,
    /// Python の相対 import または同一ファイルの直下関数の所有元。未証明は u32::MAX。
    pub(super) python_import_owner_id: u32,
    pub(super) python_attribute_write: bool,
    pub(super) python_non_method_site: bool,
    /// 参照のあるファイル自身の変数か、呼び出しの引数の名前。モジュール直下の関数を指さない。
    pub(super) python_own_name: bool,
    /// Rust type path structurally resolved to a local declaration file.
    pub(super) rust_owner_path_id: u32,
    pub(super) rust_owner_is_free_function: bool,
    /// パスの途中の名前は、メソッドや関連関数も指さない。
    rust_nonterminal_path: bool,
    /// 型の関連パスかパスの途中の名前で、自由関数を指さない。
    pub(super) rust_non_function_path: bool,
    pub(super) rust_registry_qualified_call: bool,
    /// A same-name direct declaration in the reference file owns this use.
    pub(super) rust_local_owner: bool,
    pub(super) rust_direct_import_site: bool,
    pub(super) rust_import_binding_safe: bool,
    /// 直接 import の証明で import の先に求める名前空間 (import の宣言そのものは `Any`)。
    pub(super) rust_import_namespace: super::rust_path_owner::ImportNamespace,
    /// 初期値だけを変えた非公開の Rust の const / static の参照の、値の使われ方
    /// (`rust_const_value::classify`)。対象の名前でなければ `Unproven`。
    pub(super) rust_value_use: super::rust_const_value::RustValueUse,
}

/// 汎用すぎてシンボル名だけでは owner を特定できない PHP/JS 系メソッド名。
/// `BareNameOnly` (`$x->new()` のような receiver 不明呼び出し) かつシンボル名側が
/// このリストに含まれる場合は impact 信号として弱いため、`low_confidence_callers`
/// に振り分けて `impacted_callers` を汚染しない。
const GENERIC_METHOD_NAMES: &[&str] = &[
    "new", "update", "save", "delete", "get", "set", "find", "create", "make", "build", "init",
    "add", "remove",
];

/// シンボル名が generic method name（owner なしでは曖昧すぎる名前）かを判定する。
///
/// PHP は case-insensitive 識別子ではないが、念のため `eq_ignore_ascii_case` で比較する
/// (キーワード集合が小さく ASCII のみのため、性能とロケール非依存性を両立)。
pub(super) fn is_generic_method_name(name: &str) -> bool {
    GENERIC_METHOD_NAMES
        .iter()
        .any(|g| g.eq_ignore_ascii_case(name))
}

/// `RefEventMini` を低確信度 caller bucket に振り分けるか判定する。
///
/// 条件: `confidence == 2` (BareNameOnly) かつ参照対象シンボル名が generic name。
/// Phase 4 ルーティングのコア判定。`ASTRO_SIGHT_NO_CONFIDENCE_FILTER=1` での無効化は
/// 呼び出し側 (`finish_file`) で行う。
pub(super) fn is_low_confidence_caller(e: &RefEventMini, all_symbol_names: &[String]) -> bool {
    if e.confidence != 2 {
        return false;
    }
    let Some(name) = all_symbol_names.get(e.sym_ix as usize) else {
        return false;
    };
    is_generic_method_name(name)
}

/// 環境変数 `ASTRO_SIGHT_NO_CONFIDENCE_FILTER=1` で低確信度ルーティングを無効化する。
/// デバッグ目的で全 caller を `impacted_callers` に流したいときのみ使用する。
pub(super) fn confidence_filter_disabled() -> bool {
    std::env::var("ASTRO_SIGHT_NO_CONFIDENCE_FILTER")
        .ok()
        .as_deref()
        == Some("1")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallerRoute {
    Normal,
    Low,
    Informational,
    /// 足した引数に届かない呼び出し。同じ名前の別の宣言が無ければ `Informational` になる。
    Unaffected,
}

/// 参照1件を出力バケットへ振り分ける際に、ファイル全体で共有する情報。
/// 集約mapや文字列poolは持たず、判定に必要なimport事実キャッシュだけを更新する。
struct RouteDecisionContext<'a> {
    filter_disabled: bool,
    js_signature_sites_trusted: bool,
    ref_lang: Option<LangId>,
    dir: &'a str,
    path_str: &'a str,
    import_facts_cache: &'a mut LruCache<String, Option<RefFileFacts>>,
    reexport_moves: &'a super::reexport_move::ReexportMoveIndex,
    ts_barrels: &'a super::ts_barrels::TsBarrelIndex,
    js_reached: &'a HashSet<String>,
    js_members: &'a HashSet<tree_sitter::Point>,
    rust_readers: ReaderAccess<'a>,
}

/// テストのモジュールの `use super::*;` だけが証拠の参照を位置で下げるときの、解析するソースの
/// 読み手の判定 (Issue #648。参照ファイルごとに 1 回だけ決める)。
struct ReaderAccess<'a> {
    verdict: &'a std::cell::OnceCell<bool>,
    /// `--staged` なら index の写しを持つ解析の対象。作業ツリーなら `None`。
    staged: Option<&'a super::rust_path_owner::RustPathOwnerProjectProof>,
}

impl RouteDecisionContext<'_> {
    /// 差分の変更が通常の自由関数の変更だけで、解析するソースが変更したファイルもこの参照ファイルも
    /// 文字列リテラルのパスで読まないか (`rust_free_function_diff::SourceReaders`)。`--staged` では、
    /// 参照ファイルが index と同じときだけ (参照の位置を差分と同じ版で確かめる)、index の写しを走査する。
    fn readers_allow(&self, file_context: &FileContext, event: &RefEventMini, name: &str) -> bool {
        let Some(readers) = file_context.rust_free_function_diff.as_deref() else {
            return false;
        };
        let ordinary = *self
            .rust_readers
            .verdict
            .get_or_init(|| match self.rust_readers.staged {
                None => readers.allows(Path::new(self.dir), self.path_str),
                Some(project) => project.staged_bindings().is_some_and(|view| {
                    crate::engine::bounded_read::read_input_file(
                        &Path::new(self.dir).join(self.path_str),
                    )
                    .zip(crate::engine::bounded_read::read_input_file(
                        &view.root.join(self.path_str),
                    ))
                    .is_some_and(|(worktree, indexed)| {
                        super::rust_line_endings::same_text(&worktree, &indexed)
                    }) && readers.allows(&view.root, self.path_str)
                }),
            });
        ordinary
            || (event.rust_compiler_site
                && self.rust_readers.staged.is_none()
                && readers.allows_with_compiler_binding(Path::new(self.dir), self.path_str, name))
    }

    fn decide(
        &mut self,
        event: &RefEventMini,
        file_context: &FileContext,
        symbol_name: &str,
        has_parent_type: bool,
        base_route_low: bool,
        member_unchanged: bool,
    ) -> CallerRoute {
        // callee でない関数値渡し参照 (`register((a, my_system, b))` のタプル要素等) は、
        // シグネチャのみ変更 (arity 不変) ならトレイト境界に吸収されコンパイルが通る
        // ことが多いため informational へ。arity 変更は高階 API でも壊れ得るため、
        // また removed (存在破壊) は sig_changes に載らないため、どちらも blocking 維持。
        let kind_changed = file_context.rust_kind_changes.contains(symbol_name);
        let fn_value_informational = !kind_changed
            && file_context
                .narrowed_method()
                .is_none_or(|edit| edit.name != symbol_name)
            && event.fn_value_ref
            && file_context.sig_changes.iter().any(|change| {
                ci_key(file_context.lang_id, &change.name) == symbol_name
                    && same_top_level_arity(&change.old_signature, &change.new_signature)
            });
        // 定義が影響元ファイルへ移動し、この参照ファイルが旧公開パスを `pub use` で
        // 維持している場合、参照は同一 diff 内で新定義へ解決済みなので修正箇所は無い。
        // 成立条件 (自前定義の削除 + 再輸出の追加 + 移動先の定義追加 + パス解決) は
        // `ReexportMoveIndex` 側で連言として検証する。
        let reexport_move_informational = self.ref_lang == Some(LangId::Rust)
            && file_context.lang_id == LangId::Rust
            && self
                .reexport_moves
                .covers(self.path_str, symbol_name, &file_context.new_path);

        // 呼び出し側の契約が同じと旧新の宣言から証明した参照を informational に残す。
        let compatible_signature_informational =
            file_context.compatible_signature_keys.contains(symbol_name)
                || file_context.reach.is_compatible(symbol_name);
        // 初期値だけを変えた非公開の const / static は、`const` の付かない関数の本体で値を
        // そのまま使う参照を情報提供に回す (static は借用などの場所としての利用も。const を
        // 場所として使う参照は値が `'static` へ昇格できるかで変わるので通常のまま)。
        // 値変更のポリシー分類で、互換の証明ではない。
        let value_only_informational = file_context
            .rust_value_only_constants
            .get(symbol_name)
            .is_some_and(|constant| match event.rust_value_use {
                super::rust_const_value::RustValueUse::Read => true,
                super::rust_const_value::RustValueUse::Place => constant.is_static,
                super::rust_const_value::RustValueUse::Unproven => false,
            });

        let route_informational = compatible_signature_informational
            || value_only_informational
            || fn_value_informational
            || reexport_move_informational
            || (event.is_import
                && !event.rust_alias_import_used
                && !(event.unproven_module_ref
                    && file_context
                        .object_member_changes
                        .get(symbol_name)
                        .is_some_and(|change| !change.escaped))
                && file_context.affected.iter().any(|symbol| {
                    symbol.change_type == "modified"
                        && ci_key(file_context.lang_id, &symbol.name) == symbol_name
                }));

        // import-only 参照は modified シンボルだけ情報提供に分離する。
        // removed/rename 相当の import は存在破壊になり得るため通常側に残す。
        let route_low = if event.is_import {
            false
        } else {
            let js_signature_low = !self.filter_disabled
                && self.js_signature_sites_trusted
                && self.ref_lang.is_some_and(lang_is_ts_family)
                && lang_is_ts_family(file_context.lang_id)
                && ![".d.ts", ".d.mts", ".d.cts"]
                    .iter()
                    .any(|suffix| self.path_str.ends_with(suffix))
                && file_context
                    .js_modified_direct_function_names
                    .contains(symbol_name)
                && matches!(
                    event.js_signature_site,
                    JsSignatureSite::NonReference | JsSignatureSite::InsensitiveParamUse
                );
            // TS/TSX/JS 名前衝突の誤検出抑制:
            // 参照元と変更元がTS系で、変更元moduleの直接importがなければlowへ振り分ける。
            let ts_route_low = if !self.filter_disabled
                && self.ref_lang.is_some_and(lang_is_ts_family)
                && lang_is_ts_family(file_context.lang_id)
                && let Some(names) = file_context.reach.non_public(symbol_name)
                && !names.also_public
            {
                // 宣言とは別の文で公開した宣言。受けた名前からたどれた利用か、取り込んだ値の属性とみなせる
                // ものだけを数える。
                let at = tree_sitter::Point::new(event.line as usize, event.column as usize);
                event.alias_owner.is_none()
                    && !(names.is_member
                        && self.js_members.contains(&at)
                        && self.js_reached.contains(&file_context.new_path))
            } else if !self.filter_disabled
                && self.ref_lang.is_some_and(lang_is_ts_family)
                && lang_is_ts_family(file_context.lang_id)
            {
                let has_direct_import = ref_file_directly_imports_source(
                    self.dir,
                    self.path_str,
                    &file_context.new_path,
                    self.import_facts_cache,
                );
                should_route_ts_importless_ref_low(
                    true,
                    true,
                    event.alias_owner.is_some()
                        || has_direct_import
                        || (event.ts_import_binding_use
                            && !event.local_shadow_hint
                            && self.ts_barrels.proves_origin(
                                self.path_str,
                                symbol_name,
                                &file_context.new_path,
                            )),
                    event.alias_owner.is_none() && event.local_shadow_hint,
                )
            } else {
                false
            };

            // Rust 名前衝突の誤検出抑制:
            // 自由関数は別moduleからbareで呼べないため、import/qualified path/globの証拠が
            // なければlowへ振り分ける。メソッドはbare呼び出しが正当なので対象外。
            let rust_route_low = if !self.filter_disabled
                && !(event.rust_name_site == super::rust_macro_site::MacroSite::RuleBody
                    && file_context
                        .rust_private_root_functions
                        .contains(symbol_name))
                && !has_parent_type
                && self.ref_lang == Some(LangId::Rust)
                && file_context.lang_id == LangId::Rust
            {
                if event.rust_macro_callee {
                    true
                } else {
                    match rust_ref_file_symbol_evidence(
                        self.dir,
                        self.path_str,
                        symbol_name,
                        tree_sitter::Point::new(event.line as usize, event.column as usize),
                        self.import_facts_cache,
                    ) {
                        Some(evidence) => should_route_rust_ref_low(
                            // テストのモジュールの `use super::*;` は親に名前を足さないが、取り込み元や
                            // マクロが足す見えない import は参照ファイルから除けない。この glob だけが
                            // 証拠のときは、関数を指しえない位置の参照だけを証拠なしとする。差分の変更が
                            // 通常の自由関数の変更だけのとき (メソッド・フィールド・バリアント・生成
                            // される項目などが変わると、それらがこの位置に現れうる) に限る (Issue #648)。
                            match evidence.max(event.rust_macro_evidence) {
                                RustEvidence::Present => true,
                                RustEvidence::TestSuperGlobOnly => {
                                    !(event.rust_not_function_site
                                        && self.readers_allow(file_context, event, symbol_name))
                                }
                                RustEvidence::None => false,
                            },
                            // 関数向けの確定束縛は除外済み。行全体の推測で初期化子等を降格しない。
                            event.local_shadow_hint
                                && !rust_function_only(file_context, symbol_name)
                                && !kind_changed,
                            event.ref_in_macro,
                        ),
                        None => false,
                    }
                }
            } else {
                false
            };
            base_route_low || ts_route_low || rust_route_low || js_signature_low
        };

        if route_informational {
            CallerRoute::Informational
        } else if route_low {
            CallerRoute::Low
        } else if member_unchanged {
            CallerRoute::Informational
        } else {
            CallerRoute::Normal
        }
    }
}

/// `RefVisitor` の実装: per-file の ref 走査中は最小限の buffering だけ行い、
/// ファイル走査完了後に `finish_file` で参照位置ごとの filter を適用して
/// `local_maps` / `local_def_paths` へ流す。`SymbolReference` の Vec は生成しない。
pub(super) struct ImpactCollector<'a> {
    pub(super) new_side_is_worktree: bool,
    pub(super) java_constructors: &'a super::java_constructors::Changes,
    pub(super) constructors: &'a super::constructors::Index,
    pub(super) removals: &'a super::removed::Removals,
    pub(super) swift_targets: &'a super::swift_targets::ReadTargets,
    /// 参照ファイルに `@testable import` があり、別のモジュールの `internal` も見える。
    pub(super) sees_internals: bool,
    pub(super) removed_uses: &'a mut Vec<super::removed::FileUses>,
    pub(super) rejected_calls: &'a mut Vec<super::stale_calls::RejectedCall>,
    pub(super) narrowed: &'a [super::narrowed::Member],
    pub(super) narrowed_uses: &'a mut Vec<super::narrowed::FileUses>,
    /// このファイルで探す、消した宣言の名前。
    pub(super) removed_names: super::removed::Wanted,
    pub(super) removed_seen: super::removed::SeenNames,
    pub(super) java_types: &'a super::java_types::Project,
    pub(super) java_sites: super::java_types::Sites,
    /// 参照ファイルが Go のとき、名前ごとのローカルの宣言とパッケージ。
    pub(super) go_file: Option<GoFile>,
    /// 参照ファイルの、変えた関数を指さないと構文だけで言い切れる位置。
    pub(super) own_bindings: OwnBindings,
    /// 自クラスのメソッドを呼ぶ `self.method()` の名前の位置とクラス名。
    pub(super) python_self_calls: HashMap<tree_sitter::Point, std::sync::Arc<str>>,
    /// 末尾に省略できる引数を足しただけの関数の名前。
    pub(super) extended_names: &'a std::collections::HashSet<&'a str>,
    /// 参照ファイルでの、`extended_names` の使い方。
    pub(super) optional_sites: optional_params::Sites,
    pub(super) local_unaffected_maps: &'a mut [TypedCallerMap],
    pub(super) rivals: &'a mut Vec<(u32, u32)>,
    pub(super) c_includes: &'a super::c_includes::IncludeIndex<'a>,
    pub(super) jsx_shapes: Vec<super::jsx_props::JsxShape>,
    pub(super) jsx_parse_clean: std::cell::OnceCell<bool>,
    pub(super) import_spans: std::cell::OnceCell<filters::ImportSpans>,
    pub(super) python_imports:
        std::cell::OnceCell<Option<super::python_imports::PythonImportIndex>>,
    pub(super) rust_std_origin:
        std::cell::OnceCell<Option<super::rust_std_origin::RustStdOriginIndex>>,
    pub(super) rust_collections:
        std::cell::OnceCell<Option<super::rust_std_origin::CollectionBindings>>,
    /// 参照ファイルが差し替える標準マクロの名前 (`rust_const_value::LocalMacros`)。
    pub(super) rust_local_macros: std::cell::OnceCell<super::rust_const_value::LocalMacros>,
    pub(super) rust_opaque_attributes:
        std::cell::OnceCell<super::rust_macro_site::OpaqueAttributeScopes>,
    pub(super) rust_path_owner: std::cell::OnceCell<super::rust_path_owner::RustPathOwnerIndex>,
    pub(super) rust_scope_rebinds: super::rust_reexport_owner::ScopeRebinds,
    pub(super) rust_scope_attributes: super::rust_macro_site::ScopeAttributes,
    /// 標準のマクロの呼び出しを普通の式に書き換えた写し (`rust_path_owner::MacroCopy`)。
    /// 引数の中の参照の所有元の証明だけに使う。
    pub(super) rust_macro_copy: std::cell::OnceCell<Option<super::rust_path_owner::MacroCopy>>,
    /// 参照ファイルの token tree の範囲。非公開型の参照がマクロの引数の中かを引く (Issue #470)。
    pub(super) rust_token_trees:
        std::cell::OnceCell<crate::engine::rust_macro_name::TokenTreeSpans>,
    pub(super) rust_path_owner_project: &'a super::rust_path_owner::RustPathOwnerProjectProof,
    pub(super) rust_source_paths: &'a [Option<PathBuf>],
    pub(super) rust_path_owner_enabled: bool,
    pub(super) rust_nominal_names: &'a std::collections::HashSet<&'a str>,
    pub(super) rust_constant_names: &'a std::collections::HashSet<String>,
    pub(super) staged_rust_source_matches: std::cell::OnceCell<bool>,
    pub(super) rust_type_evidence:
        Option<&'a crate::engine::rust_type_evidence::VerifiedRustTypeEvidence>,
    pub(super) rust_evidence_source_matches: std::cell::OnceCell<bool>,
    /// 具象型と同名メソッドを確認したフィールド名の位置。
    pub(super) rust_method_sites:
        std::cell::OnceCell<std::collections::HashSet<tree_sitter::Point>>,
    /// この参照ファイルの読み手の判定 (`ReaderAccess`)。
    pub(super) rust_reader_verdict: std::cell::OnceCell<bool>,
    pub(super) rust_std_project_allowed: std::cell::OnceCell<bool>,
    pub(super) rust_std_project: &'a super::rust_std_origin::RustStdProjectProof,
    pub(super) rust_cargo_reachability: &'a super::rust_cargo_reachability::RustCargoReachability,
    pub(super) rust_owner_sources: &'a [super::rust_path_owner::OwnerSource],
    pub(super) rust_ref_module:
        std::cell::OnceCell<Option<std::sync::Arc<super::rust_path_owner::PrivateModule>>>,
    /// この参照ファイルと一致する作業ツリーまたは index のモジュール配置。
    pub(super) rust_binding_view:
        std::cell::OnceCell<Option<&'a super::rust_path_owner::RustPathOwnerProjectProof>>,
    /// [`Self::owner_layout_proved`] の結果 (参照ファイルごと)。
    pub(super) rust_ref_unrelocated: std::cell::OnceCell<bool>,
    pub(super) rust_private_calls: std::cell::OnceCell<Option<HashMap<usize, PrivateCall>>>,
    pub(super) rust_method_bindings:
        std::cell::OnceCell<Option<super::rust_owner_alias::MethodBindings>>,
    pub(super) python_import_cache: &'a super::python_imports::PythonImportCache,
    pub(super) changed_names: &'a std::collections::HashMap<String, usize>,
    pub(super) sym_to_fc: &'a [Vec<u32>],
    pub(super) file_contexts: &'a [FileContext],
    pub(super) all_symbol_names: &'a [String],
    /// 変更元ごとの、method の sym_ix → 親型の sym_ix。
    pub(super) method_parents: &'a [HashMap<u32, usize>],
    /// 所有型と Java のコンストラクターの名前の sym_ix。
    pub(super) owner_names: &'a std::collections::HashSet<usize>,
    pub(super) pool: &'a std::sync::Mutex<StringPool>,
    /// 出力・map key 用の workspace 相対 path。
    pub(super) path_str: &'a str,
    /// ファイル読み込みや AST 判定に使う実ファイル path。
    pub(super) source_path_str: &'a str,

    pub(super) local_maps: &'a mut [TypedCallerMap],
    /// Phase 4: 低確信度 caller の振り分け先 (`WorkerState::local_low_maps` の slice)。
    pub(super) local_low_maps: &'a mut [TypedCallerMap],
    /// import-only など情報提供 caller の振り分け先。
    pub(super) local_informational_maps: &'a mut [TypedCallerMap],
    /// 参照ファイルのテストコンテキストの範囲。
    pub(super) test_regions: std::cell::OnceCell<TestRegions>,

    pub(super) ref_hit: &'a mut [bool],
    pub(super) ref_events: &'a mut Vec<RefEventMini>,
    pub(super) def_events: &'a mut Vec<u32>,
    /// TS/TSX/JS 名前衝突 FP 抑制用。`finish_file` 時に ref file (= `path_str`) の
    /// import specifier basename 集合を参照して high vs low routing を切り替える。
    pub(super) import_facts_cache: &'a mut LruCache<String, Option<RefFileFacts>>,
    pub(super) alias_sources: &'a mut LruCache<String, Option<super::import_aliases::ParsedFile>>,
    /// `path_str` が属する workspace dir。`import_facts_cache` の構築で
    /// `dir/ref_path` を読むために使う。
    pub(super) dir: &'a str,
    /// 参照元の言語。パスから判定できない場合は走査の開始時に shebang から補う。
    pub(super) ref_lang: Option<LangId>,
    /// 「定義を別モジュールへ移動し旧公開パスを `pub use` で維持した」変更の索引。
    /// 旧パス側に残る未変更参照を informational へ降格するために参照する。
    pub(super) reexport_moves: &'a super::reexport_move::ReexportMoveIndex,
    pub(super) ts_barrels: &'a super::ts_barrels::TsBarrelIndex,
    pub(super) import_modules: &'a super::ts_barrels::TsBarrelIndex,
    /// この参照ファイルが import と `require` でたどり着く、JavaScript・TypeScript のファイル。
    pub(super) js_reached: HashSet<String>,
    /// この参照ファイルの、何の属性か分からない `value.convert` の位置。
    pub(super) js_members: HashSet<tree_sitter::Point>,
}

impl<'a> refs::RefVisitor for ImpactCollector<'a> {
    fn begin(&mut self, present: &std::collections::HashSet<usize>, source: &[u8]) {
        self.ref_lang = self
            .ref_lang
            .or_else(|| LangId::from_shebang_source(source));
        self.find_removed_names(present, source);
    }

    /// 言語の系統とファイルの場所だけで影響先にならないと分かる名前は探さない。`get` や `run` のような
    /// 小文字の Go の関数を変えたとき、ほかのパッケージのファイルをすべて構文解析しないで済む。
    fn wants(&self, sym_ix: usize) -> bool {
        if self.removed_names.contains(&self.all_symbol_names[sym_ix]) {
            return true;
        }
        if self.removals.is_only_reason(sym_ix) {
            return false;
        }
        let Some(ref_lang) = self.ref_lang else {
            return true;
        };
        let contexts = &self.sym_to_fc[sym_ix];
        // 所有型とコンストラクターの名前は、別の言語で同じ名前の関数を変えていても探す。
        contexts.is_empty()
            || self.owner_names.contains(&sym_ix)
            || contexts.iter().any(|&fc| {
                let ctx = &self.file_contexts[fc as usize];
                lang_compat_group(ctx.lang_id) == lang_compat_group(ref_lang)
                    && ctx
                        .reach
                        .may_reach(&self.all_symbol_names[sym_ix], self.path_str)
            })
    }

    fn needs_alias_scan(&self, lang: LangId, source: &[u8]) -> bool {
        self.import_modules.has_changes()
            && lang_is_ts_family(lang)
            && [b"import".as_slice(), b"require"]
                .iter()
                .any(|word| memchr::memmem::find(source, word).is_some())
    }

    fn on_tree(&mut self, root: tree_sitter::Node<'_>, source: &[u8]) {
        if root.has_error() {
            return;
        }
        let modules = self.import_modules;
        let path = self.path_str;
        let mut mentioned = Vec::new();
        let names = self.changed_names;
        let find = |file: &str, name: &str, used: &str| {
            let (Some(fc), Some(&symbol)) = (modules.changed_file(file), names.get(name)) else {
                return Found::Unchanged;
            };
            mentioned.push(symbol);
            if !self.sym_to_fc[symbol].contains(&fc) {
                return Found::Unchanged;
            }
            // 宣言と同じ名前で、取り込む先も確かめられる利用は、名前の走査で集まる。別の文で公開した宣言は、
            // 名前だけでは決められないので、ここで集める。
            let is_public = self.file_contexts[fc as usize]
                .reach
                .non_public(name)
                .is_none_or(|names| names.also_public);
            let is_found_by_name = is_public
                && used == name
                && (ref_file_directly_imports_source(
                    self.dir,
                    path,
                    file,
                    self.import_facts_cache,
                ) || modules.proves_origin(path, name, file));
            if is_found_by_name {
                Found::ByName
            } else {
                Found::Changed((fc, symbol as u32))
            }
        };
        let is_wanted = |name: &str| names.contains_key(name);
        let uses = js_import_uses::read(root, source, path, modules, find, is_wanted);
        self.js_reached = uses.reached;
        self.js_members = uses.members;
        for symbol in mentioned {
            self.ref_hit[symbol] = true;
        }
        let mut lines = None;
        for (node, (fc, symbol)) in uses.changed {
            self.collect_alias_ref(node, source, &mut lines, fc, symbol);
        }
    }

    fn on_ref(&mut self, event: refs::RefVisitEvent<'_>) {
        self.see_removed_name(&event);
        if self.removals.is_only_reason(event.sym_ix as usize) {
            self.ref_hit[event.sym_ix as usize] = true;
            return;
        }
        self.collect_ref(event, None);
    }

    fn finish_tree(&mut self, root: tree_sitter::Node<'_>, source: &[u8], lang: LangId) {
        self.sees_internals = memchr::memmem::find(source, b"@testable").is_some();
        self.collect_removed_uses(root, source, lang);
        self.narrowed_uses.extend(super::narrowed::read(
            self.narrowed,
            lang,
            self.path_str,
            root,
            source,
        ));
        if lang == LangId::Java && !self.java_constructors.is_empty() {
            let changes = self.java_constructors;
            super::java_constructors::visit_calls(root, source, |call| {
                if let Some(targets) = changes.get(call.owner) {
                    for &(fc, arity) in targets {
                        if call.count.is_none_or(|count| arity.accepts(count)) {
                            self.record_caller(
                                self.changed_names[call.owner] as u32,
                                call.line,
                                u32::MAX,
                                fc,
                                CallerRoute::Normal,
                            );
                        }
                    }
                }
            });
        }
        self.collect_constructor_calls(root, source, lang);
        if lang == LangId::Java && !self.ref_events.is_empty() {
            self.java_sites = self.java_types.resolve(root, source);
        }
        if lang == LangId::Go && !self.ref_events.is_empty() {
            let names = self.changed_names;
            self.go_file = Some(GoFile::read(root, source, |name| names.contains_key(name)));
        }
        // 直接の staged 解析は参照を作業ツリーから読むので、index の新しい証拠にしない。
        if !self.ref_events.is_empty() && (lang == LangId::Swift || self.new_side_is_worktree) {
            let names = self.changed_names;
            self.own_bindings = own_bindings::read(root, source, lang, &|name| {
                names.contains_key(&*normalize_identifier(lang, name))
            });
        }
        let is_used = !self.ref_events.is_empty() || !self.def_events.is_empty();
        if is_used && self.new_side_is_worktree && !self.extended_names.is_empty() {
            self.read_optional_sites(root, source, lang);
        }
        if lang == LangId::Python && !self.ref_events.is_empty() {
            let contexts = self.file_contexts;
            let names = self.changed_names;
            let sym_to_fc = self.sym_to_fc;
            let cache = self.python_import_cache;
            let (dir, path) = (self.dir, self.path_str);
            let mut lines = None;
            let search_path = std::cell::LazyCell::new(|| {
                super::python_imports::may_change_search_path(root, source)
            });
            let import_rows = super::python_imports::aliases::visit_reads(
                root,
                source,
                |module, remote| {
                    if !names.contains_key(remote) {
                        return Vec::new();
                    }
                    cache.alias_owners(dir, path, module, remote, *search_path, |name| {
                        let Some(&symbol) = names.get(name) else {
                            return Vec::new();
                        };
                        let changed = sym_to_fc[symbol].iter().filter_map(|&fc| {
                            let ctx = &contexts[fc as usize];
                            is_python_module_declaration(ctx, name).then_some(
                                super::python_imports::reexports::ChangedFunction {
                                    owner: fc,
                                    symbol: symbol as u32,
                                    file: &ctx.new_path,
                                },
                            )
                        });
                        changed.collect()
                    })
                },
                |node, fc, sym| self.collect_alias_ref(node, source, &mut lines, fc, sym),
            );
            if !import_rows.informational.is_empty() {
                for event in self.ref_events.iter_mut() {
                    let site = (event.line, event.column);
                    event.is_import |= import_rows.informational.contains(&site);
                }
            }
            for (name, fc, sym) in import_rows.unfollowed {
                self.collect_unfollowed_import(name, source, &mut lines, fc, sym);
            }
        }
        if super::import_aliases::follows(lang) {
            self.collect_import_aliases(root, source, lang);
        }
        if self.ref_events.is_empty() {
            return;
        }
        if lang == LangId::Python {
            self.mark_python_own_names(root, source);
        }
        if lang == LangId::Rust
            && let [ctx] = self.file_contexts
            && let Some(edit) = ctx.narrowed_method()
            && ctx.new_path != self.path_str
            && let Some(&symbol) = self.changed_names.get(&edit.name)
            && self
                .ref_events
                .iter()
                .any(|e| e.rust_plain_dot_call && e.sym_ix as usize == symbol)
            && self.binding_view(source).is_some_and(|view| {
                !view
                    .reexport_old_sources
                    .contains_key(Path::new(self.path_str))
            })
        {
            let local = super::rust_parameter_method::local_unit_calls(root, source, &edit.name);
            for event in self.ref_events.iter_mut() {
                let at = tree_sitter::Point::new(event.line as usize, event.column as usize);
                event.rust_local_owner |= event.rust_plain_dot_call && local.contains(&at);
            }
        }
        // `module.exports = { convert }` で公開し直すだけの行は、`export { convert } from` と同じ扱いにする。
        if lang_is_ts_family(lang) && memchr::memmem::find(source, b"exports").is_some() {
            let sites = ModuleExports::collect(root, source).sites;
            for event in self.ref_events.iter_mut() {
                let at = tree_sitter::Point::new(event.line as usize, event.column as usize);
                event.is_import |= sites.contains(&at);
            }
        }
        if self.ref_events.iter().any(|e| e.member_path_id != u32::MAX) {
            let mut owners = HashMap::new();
            super::ts_const_aliases::visit(
                root,
                source,
                |specifier, name| {
                    let i = *self.changed_names.get(name)?;
                    let contexts = &self.sym_to_fc[i];
                    if !contexts.iter().any(|&fc| {
                        self.file_contexts[fc as usize]
                            .object_member_changes
                            .contains_key(name)
                    }) {
                        return None;
                    }
                    let target = self
                        .import_modules
                        .object_read_source(self.path_str, specifier)?;
                    contexts.iter().copied().find(|&fc| {
                        let ctx = &self.file_contexts[fc as usize];
                        ctx.object_member_changes
                            .get(name)
                            .is_some_and(|c| c.public_binding)
                            && self
                                .import_modules
                                .exports_object(&target, name, &ctx.new_path)
                    })
                },
                |node, owner| {
                    owners.insert(node.start_position(), owner);
                },
            );
            for event in self
                .ref_events
                .iter_mut()
                .filter(|e| e.member_path_id != u32::MAX)
            {
                let point = tree_sitter::Point::new(event.line as usize, event.column as usize);
                if let Some(&owner) = owners.get(&point) {
                    event.member_owner = owner;
                }
            }
        }
        let callers = crate::engine::calls::EnclosingCallers::collect(root, source, lang);
        let mut ids = HashMap::new();
        for event in self.ref_events.iter_mut() {
            if let Some(name) = callers.at(event.line as usize, event.column as usize) {
                event.caller_name_id = *ids.entry(name).or_insert_with(|| {
                    self.pool
                        .lock()
                        .expect("string pool mutex poisoned")
                        .intern(name)
                });
            }
        }
    }
}

impl ImpactCollector<'_> {
    /// 末尾に省略できる引数を足した関数の使い方と、同じ名前の別の宣言を読む。
    fn read_optional_sites(&mut self, root: tree_sitter::Node<'_>, source: &[u8], lang: LangId) {
        let names = self.extended_names;
        let sites = optional_params::read(root, source, lang, &|name| names.contains(name));
        let contexts = self.file_contexts;
        for (fc, ctx) in contexts.iter().enumerate() {
            if lang_compat_group(ctx.lang_id) != lang_compat_group(lang)
                || filters::is_same_source_file(self.path_str, &ctx.new_path)
            {
                continue;
            }
            for name in ctx.reach.extended().names() {
                let is_rival = sites
                    .rivals(ctx.reach.extended(), name)
                    .any(|at| !self.is_own_name(ctx, name, at) && !self.is_hidden(ctx, name));
                if is_rival && let Some(&symbol) = self.changed_names.get(name) {
                    self.rivals.push((fc as u32, symbol as u32));
                }
            }
        }
        self.optional_sites = sites;
    }

    /// ファイル自身のメソッド呼び出し、変数、引数の名前を見分ける。
    fn mark_python_own_names(&mut self, root: tree_sitter::Node<'_>, source: &[u8]) {
        // 直接の staged 解析は参照を作業ツリーから読むので、index の新しい証拠にしない。
        if !self.new_side_is_worktree {
            return;
        }
        let mentions = |matches: fn(&FileContext, &str) -> bool| {
            self.ref_events.iter().any(|event| {
                let symbol = event.sym_ix as usize;
                self.sym_to_fc[symbol].iter().any(|&fc| {
                    matches(
                        &self.file_contexts[fc as usize],
                        &self.all_symbol_names[symbol],
                    )
                })
            })
        };
        if mentions(|ctx, name| ctx.reach.python_methods.contains_key(name)) {
            self.python_self_calls =
                super::python_imports::self_calls::sites(root, source, self.changed_names);
        }
        if !mentions(|ctx, name| ctx.python_modified_module_function_names.contains(name)) {
            return;
        }
        let own =
            super::python_imports::PythonImportIndex::own_names(root, source, self.changed_names);
        for event in self.ref_events.iter_mut() {
            let point = tree_sitter::Point::new(event.line as usize, event.column as usize);
            event.python_own_name = own.contains(&point);
        }
    }

    /// Kotlin・PHP・Zig の別名の import が取り込みうる変えた宣言に、別名の利用を参照として加える。
    fn collect_import_aliases(&mut self, root: tree_sitter::Node<'_>, source: &[u8], lang: LangId) {
        use super::import_aliases::{self, Changed, Sources};
        let imported: Vec<_> = self
            .ref_events
            .iter()
            .filter(|event| event.is_import)
            .map(|event| {
                let point = tree_sitter::Point::new(event.line as usize, event.column as usize);
                (point, event.sym_ix)
            })
            .collect();
        let mut sources = Sources::new(Path::new(self.dir), self.alias_sources);
        let aliases = import_aliases::read(root, source, lang, imported, |import, symbol| {
            let name = &self.all_symbol_names[symbol as usize];
            let mut owners = Vec::new();
            for &fc in &self.sym_to_fc[symbol as usize] {
                let parent = self.method_parents[fc as usize].get(&symbol);
                let changed = Changed::new(
                    &self.file_contexts[fc as usize],
                    name,
                    parent.is_some_and(|&parent| parent != symbol as usize),
                );
                let uses = import.uses(self.path_str, &changed, &mut sources);
                owners.extend(uses.map(|uses| (fc, uses)));
            }
            // 同じファイルに同名の宣言が複数あれば、同じ番号が続く。
            owners.dedup();
            owners
        });
        if aliases.is_empty() {
            return;
        }
        let mut lines = None;
        if root.has_error() {
            // 構文エラーに隠れて利用を見落としうるので、import の行を影響に残す。
            for alias in &aliases {
                for &(fc, _) in &alias.owners {
                    self.collect_unfollowed_import(
                        alias.name,
                        source,
                        &mut lines,
                        fc,
                        alias.symbol,
                    );
                }
            }
        }
        import_aliases::visit_uses(root, source, lang, &aliases, |node, fc, sym| {
            self.collect_alias_ref(node, source, &mut lines, fc, sym);
        });
    }

    /// 別名の利用を追い切れない import の名前を、情報扱いの import ではなく利用として加える。
    fn collect_unfollowed_import(
        &mut self,
        name: tree_sitter::Node<'_>,
        source: &[u8],
        lines: &mut Option<refs::LineIndex>,
        fc: u32,
        sym: u32,
    ) {
        self.collect_alias_ref(name, source, lines, fc, sym);
        if let Some(event) = self.ref_events.last_mut() {
            event.is_import = false;
        }
    }

    fn collect_alias_ref(
        &mut self,
        node: tree_sitter::Node<'_>,
        source: &[u8],
        lines: &mut Option<refs::LineIndex>,
        fc: u32,
        sym: u32,
    ) {
        let index = lines.get_or_insert_with(|| refs::LineIndex::new(source));
        let point = node.start_position();
        let line = refs::TrimmedLine::new(source, index, point.row);
        self.collect_ref(
            refs::RefVisitEvent {
                sym_ix: sym,
                line: point.row,
                column: point.column,
                context_column: line.column(point.column),
                context: &line.context(),
                is_def: false,
                confidence: crate::models::reference::RefConfidence::ExactOwner,
                rust_macro_callee: false,
                usage: refs::RefUsageRole::Other,
                lexical_binding: LexicalBinding::Unknown,
                js_signature_site: JsSignatureSite::Unknown,
                node: Some(node),
                rust_scope: None,
                rust_format_capture: None,
                source,
            },
            Some(fc),
        );
    }

    fn collect_ref(&mut self, event: refs::RefVisitEvent<'_>, alias_owner: Option<u32>) {
        let refs::RefVisitEvent {
            sym_ix,
            line,
            column,
            context_column,
            context,
            is_def,
            confidence,
            rust_macro_callee,
            usage,
            lexical_binding,
            rust_scope,
            js_signature_site,
            node,
            rust_format_capture,
            source,
        } = event;
        let ix = sym_ix as usize;
        if ix < self.ref_hit.len() {
            self.ref_hit[ix] = true;
        }
        if is_def {
            self.def_events.push(sym_ix);
            return;
        }
        if lexical_binding == LexicalBinding::FunctionLocal {
            return;
        }

        // 書式の暗黙キャプチャには識別子のノードが無い。所有元の索引はキャプチャを含む
        // token tree から作り、キャプチャ用の証明だけに使う。
        let rust_format_capture =
            rust_format_capture.filter(|_| self.ref_lang == Some(LangId::Rust));
        let scoped_function = self.ref_lang == Some(LangId::Rust)
            && self.sym_to_fc[ix].iter().any(|&fc| {
                self.file_contexts[fc as usize]
                    .rust_super_functions
                    .contains(&self.all_symbol_names[ix])
            });
        let check_module_scope = scoped_function
            || self.ref_lang == Some(LangId::Rust)
                && self.sym_to_fc[ix].iter().any(|&fc| {
                    self.file_contexts[fc as usize]
                        .rust_crate_functions
                        .contains(&self.all_symbol_names[ix])
                });
        if check_module_scope {
            self.binding_view(source);
        }
        let rust_owner_index = (self.ref_lang == Some(LangId::Rust)
            && self.rust_path_owner_enabled)
            .then(|| {
                node.or(rust_format_capture).map(|node| {
                    self.rust_path_owner.get_or_init(|| {
                        super::rust_path_owner::RustPathOwnerIndex::build(node, source)
                    })
                })
            })
            .flatten();
        // 標準のマクロ (`matches!`・`assert!`・書式のマクロ・`vec!` など) と証明できた呼び出しの
        // 引数の中の参照は、呼び出しを普通の式に書き換えたファイルの写しの構文木で、マクロの外と
        // 同じ所有元の証明を回す (Issue #310)。囲むマクロのどれかを標準と証明できない・書き換えた
        // 形が読めないときは、元の構文木のまま扱う。
        let macro_argument = self.ref_lang == Some(LangId::Rust)
            && !rust_macro_callee
            && node.is_some_and(|node| super::rust_path_owner::MacroCopy::candidate(node, source));
        let changed_free_function = || {
            self.sym_to_fc[ix].iter().any(|&fc| {
                self.file_contexts[fc as usize]
                    .rust_free_function_names
                    .contains(&self.all_symbol_names[ix])
            })
        };
        let macro_copy_site = || {
            let node = node?;
            let copy = self
                .rust_macro_copy
                .get_or_init(|| {
                    memchr::memchr(b'!', source)?;
                    let project = self.binding_view(source)?;
                    let index = self.rust_path_owner.get_or_init(|| {
                        super::rust_path_owner::RustPathOwnerIndex::build(node, source)
                    });
                    super::rust_path_owner::MacroCopy::build(
                        node,
                        source,
                        index,
                        &project.root,
                        self.path_str,
                        project,
                    )
                })
                .as_ref()?;
            let (site, in_use) = copy.site(node)?;
            Some((copy, site, in_use))
        };
        // 文の位置の標準のマクロの後の束縛も、写しでマクロを普通の式にして確かめ直す。字句スコープで
        // だけ確かめられる束縛 (クロージャの中の捕捉など。Issue #700) は、この写しでだけ値の束縛にする。
        // 写しは、本体を書き換え得る属性の付いた項目の中の参照を対応させない。
        let copied_site = if (macro_argument
            || matches!(
                lexical_binding,
                LexicalBinding::RustMacroValueBinding | LexicalBinding::RustScopedMacroValue
            ))
            && (self.rust_path_owner_enabled || changed_free_function())
        {
            macro_copy_site()
        } else {
            None
        };
        let rust_macro_site =
            copied_site.filter(|_| self.rust_path_owner_enabled && macro_argument);
        let copied_binding = copied_site.is_some_and(|(copy, site, _)| {
            if macro_argument && rust_expression_is_called(site) {
                return copy.local_closure_call(site);
            }
            (!macro_argument
                || site.parent().is_some_and(|p| {
                    p.kind() == "field_expression" && p.child_by_field_name("value") == Some(site)
                }))
                && copy.local_binding(site)
        }) || macro_argument
            && copied_site.is_none()
            && changed_free_function()
            && self
                .rust_macro_copy
                .get()
                .and_then(Option::as_ref)
                .is_some_and(|copy| {
                    node.is_some_and(|node| copy.local_format_receiver(node, source))
                });
        // 所有元の証明に使う識別子・ソース・索引。写しに対応できた参照は写しのものを使う。
        let (owner_node, owner_source, owner_index) = match rust_macro_site {
            Some((copy, site, _)) => (Some(site), copy.source(), Some(copy.index())),
            None => (node, source, rust_owner_index),
        };

        // import の範囲は構文木で確かめる。文字列・コメントの `; use` / `; import` や、`require(...)` の引数の
        // 呼び出しでは降格しない。識別子のノードが無い参照 (シンボルやマクロの本体の中の名前) も import ではない。
        // 標準マクロの写しに対応した参照は、写しで確かめた `use` の結果を使う。
        let is_import = match rust_macro_site {
            Some((_, _, in_use)) => in_use,
            None => node.is_some_and(|node| {
                self.import_spans
                    .get_or_init(|| {
                        self.ref_lang
                            .map(|lang| filters::ImportSpans::build(node, lang, source))
                            .unwrap_or_default()
                    })
                    .is_import(node, source, context, context_column)
            }),
        };
        let unproven_module_ref = is_import
            && self.ref_lang.is_some_and(lang_is_ts_family)
            && !node
                .zip(self.import_spans.get())
                .is_some_and(|(node, spans)| spans.same_named_specifier(node, source));
        // 対象のオブジェクトが無い参照では AST の追加走査も文字列確保もしない。
        let member_path = if self.ref_lang.is_some_and(lang_is_ts_family)
            && self.sym_to_fc.get(ix).is_some_and(|contexts| {
                contexts.iter().any(|&fc_ix| {
                    self.file_contexts[fc_ix as usize]
                        .object_member_changes
                        .get(&self.all_symbol_names[ix])
                        .is_some_and(|change| !change.escaped && !change.queried_type)
                })
            }) {
            node.and_then(|node| super::object_members::direct_member_read(node, source))
        } else {
            None
        };
        let member_path_id = member_path.as_deref().map_or(u32::MAX, |path| {
            self.pool
                .lock()
                .expect("string pool mutex poisoned")
                .intern(path)
        });

        let confidence_u8 = match confidence {
            crate::models::reference::RefConfidence::ExactOwner => 0,
            crate::models::reference::RefConfidence::InferredOwner => 1,
            crate::models::reference::RefConfidence::BareNameOnly => 2,
        };

        // context 行で identifier がローカル binding で shadow されているか判定する。軽量 heuristic。
        // TS/TSX/JS: interface / type / const / let / var / function / class / destructured params
        // (Issue 2026-06-05-multi-attachment-conversations-fp)。
        // Rust: `let json` / `let mut json` / `for json in` (Issue 2026-06-13-ai-status-json-symbol-fp)。
        let local_shadow_hint = if self.ref_lang.is_some_and(lang_is_ts_family) {
            let symbol_name = self
                .all_symbol_names
                .get(ix)
                .map(String::as_str)
                .unwrap_or("");
            is_ts_local_shadow_context(context, symbol_name)
        } else if self.ref_lang == Some(LangId::Rust) {
            let symbol_name = self
                .all_symbol_names
                .get(ix)
                .map(String::as_str)
                .unwrap_or("");
            is_rust_local_shadow_context(context, symbol_name)
        } else {
            false
        };
        let ts_import_binding_use = self.ref_lang.is_some_and(lang_is_ts_family)
            && node.is_some_and(|node| {
                matches!(
                    node.kind(),
                    "identifier" | "type_identifier" | "shorthand_property_identifier"
                )
            });
        let ts_rebound_const_owner = node
            .filter(|_| ts_import_binding_use)
            .and_then(|node| {
                self.sym_to_fc.get(ix)?.iter().copied().find(|&fc| {
                    self.file_contexts[fc as usize]
                        .rebound_const_callers
                        .get(self.path_str)
                        .and_then(|names| names.get(&self.all_symbol_names[ix]))
                        .is_some_and(|binding| binding.covers(node))
                })
            })
            .unwrap_or(u32::MAX);

        // Rust の証拠なし bare identifier を low に落とす際、macro 引数だけは high 維持するため
        // context 行の macro 呼び出し有無を見ておく (non-Rust では使わないので Rust のみ算出)。
        // 標準のマクロと証明して写しに対応できた引数は、展開で参照の形が変わらないので
        // マクロの外と同じに振り分ける。
        let ref_in_macro = self.ref_lang == Some(LangId::Rust)
            && context_line_has_macro_invocation(context)
            && !rust_macro_callee
            && rust_macro_site.is_none();
        // 行の字面の `let NAME` は書式の文字列にも一致するので、写しに対応した参照では使わない
        // (束縛は写しの構文木の証明で確かめる)。
        let local_shadow_hint = local_shadow_hint && rust_macro_site.is_none();
        let rust_macro_evidence = rust_macro_site.map_or(RustEvidence::None, |(copy, site, _)| {
            copy.symbol_evidence(&self.all_symbol_names[ix], site)
        });
        // 行内の別マクロ (`vec![...].into_iter().collect()`) で macro hint が立っても、
        // この識別子自身が receiver の field 位置なら自由関数を指すことはない。
        // token_tree 内はマクロ展開で参照形が変わり得るため証明しない (標準のマクロの写しでは
        // 普通の式として確かめる)。
        let rust_receiver_member = self.ref_lang == Some(LangId::Rust)
            && (owner_node.is_some_and(is_rust_receiver_member)
                || scoped_function
                    && copied_site.is_some_and(|(_, site, _)| is_rust_receiver_member(site)));
        let rust_dot_call = rust_receiver_member && owner_node.is_some_and(rust_member_is_called);
        let source_dot_call = rust_dot_call && rust_macro_site.is_none();
        let token_name =
            self.ref_lang == Some(LangId::Rust) && node.is_some_and(|n| n.kind() == "identifier");
        let rust_function_target = (source_dot_call || token_name)
            && self.sym_to_fc.get(ix).is_some_and(|contexts| {
                contexts.iter().any(|&fc| {
                    let ctx = &self.file_contexts[fc as usize];
                    ctx.affected_name_by_cikey
                        .get(&self.all_symbol_names[ix])
                        .is_some_and(|name| rust_function_only(ctx, name))
                })
            });
        let rust_attribute_call = rust_function_target
            && node.is_some_and(|node| {
                let scopes = self.rust_opaque_attributes.get_or_init(|| {
                    super::rust_macro_site::OpaqueAttributeScopes::build(node, source)
                });
                source_dot_call && scopes.contains(node)
                    || token_name && scopes.rewrites_token_call(node)
            });
        let rust_plain_dot_call = source_dot_call && !rust_attribute_call;
        // 型検査が通るコードでは関数を指しえない位置 (Issue #648)。標準のマクロの写しに対応した
        // 参照は写しの構文木で確かめ、ほかのマクロの token tree の中は確かめない。属性マクロが
        // 書き換えうる項目の中も除く。
        let compiler_site = self.rust_type_evidence.and_then(|evidence| {
            let site = node?;
            let name = site.utf8_text(source).ok()?;
            (self.ref_lang == Some(LangId::Rust)
                && rust_macro_site.is_none()
                && !rust_attribute_call
                && *self
                    .rust_evidence_source_matches
                    .get_or_init(|| evidence.matches_source(self.path_str, source)))
            .then(|| (evidence, site, site.start_position(), name))
        });
        let compiler_method = rust_plain_dot_call
            && compiler_site
                .is_some_and(|(proof, _, at, name)| proof.proves_method(self.path_str, at, name));
        let library_argument = compiler_site.is_some_and(|(proof, site, at, name)| {
            site.kind() == "identifier"
                && site
                    .parent()
                    .is_some_and(|parent| parent.kind() == "arguments")
                && proof.proves_library_argument(self.path_str, at, name)
        });
        let rust_compiler_site = compiler_site.is_some_and(|(proof, site, at, name)| {
            if rust_plain_dot_call {
                proof.proves_method_body(self.path_str, at, name)
            } else {
                rust_not_function_position(site) && proof.proves_binding(self.path_str, at, name)
            }
        });
        let verified_method = rust_plain_dot_call
            && self.sym_to_fc[ix].iter().any(|&fc| {
                self.file_contexts[fc as usize]
                    .rust_free_function_diff
                    .is_some()
            })
            && node.is_some_and(|member| {
                compiler_method
                    || self
                        .rust_method_sites
                        .get_or_init(|| {
                            let Some(project) = self.binding_view(source) else {
                                return Default::default();
                            };
                            let mut root = member;
                            while let Some(parent) = root.parent() {
                                root = parent;
                            }
                            super::rust_parameter_method::sites(
                                project,
                                Path::new(self.path_str),
                                root,
                                source,
                                self.all_symbol_names,
                            )
                        })
                        .contains(&member.start_position())
            });
        let rust_not_function_site = self.ref_lang == Some(LangId::Rust)
            && (rust_receiver_member
                && !rust_attribute_call
                && (!(rust_dot_call
                    || copied_site.is_some_and(|(_, site, _)| {
                        is_rust_receiver_member(site) && rust_member_is_called(site)
                    }))
                    || verified_method)
                || owner_node.is_some_and(rust_not_function_position))
            && node.is_some_and(|node| {
                !self
                    .rust_opaque_attributes
                    .get_or_init(|| {
                        super::rust_macro_site::OpaqueAttributeScopes::build(node, source)
                    })
                    .contains(node)
            });
        let private_method_target = self.ref_lang == Some(LangId::Rust)
            && self.sym_to_fc.get(ix).is_some_and(|contexts| {
                contexts.iter().any(|&fc_ix| {
                    let ctx = &self.file_contexts[fc_ix as usize];
                    let name = &self.all_symbol_names[ix];
                    ctx.rust_private_method_owners.contains_key(name)
                        || ctx
                            .narrowed_method()
                            .is_some_and(|method| &method.name == name)
                })
            });
        // AST ノードを持たない参照 (属性の文字列 `"super::Limits::is_unset"` など) は構文で
        // メソッドを指さないと証明できないので、メソッドを指し得る側に倒す。捨てるのは
        // 素の関数呼び出しや import のように構文で否定できた参照だけで、ノードの無い参照は
        // 部分木・葉モジュールの判定へ進める (判定できなければ低確信度)。
        let rust_method_syntax = private_method_target
            && owner_node.is_none_or(|node| {
                rust_dot_call
                    || node.parent().is_some_and(|parent| {
                        parent.kind() == "scoped_identifier"
                            && parent
                                .child_by_field_name("name")
                                .is_some_and(|name| name.id() == node.id())
                    })
                    || {
                        let mut ancestor = node.parent();
                        let mut in_token_tree = false;
                        while let Some(parent) = ancestor {
                            if parent.kind() == "token_tree" {
                                in_token_tree = true;
                                break;
                            }
                            ancestor = parent.parent();
                        }
                        in_token_tree
                    }
            });
        let rust_explicit_method_owner_id = if private_method_target && !rust_attribute_call {
            owner_node
                .and_then(|node| rust_explicit_method_owner(node, owner_source))
                .map_or(u32::MAX, |owner| {
                    self.pool
                        .lock()
                        .expect("string pool mutex poisoned")
                        .intern(owner)
                })
        } else {
            u32::MAX
        };
        let mut rust_private_call_target = node
            .filter(|_| {
                !is_import
                    && rust_macro_site.is_none()
                    && (rust_explicit_method_owner_id != u32::MAX
                        || rust_plain_dot_call
                            && self.sym_to_fc[ix].iter().any(|&fc| {
                                self.file_contexts[fc as usize]
                                    .rust_private_method_owners
                                    .get(&self.all_symbol_names[ix])
                                    .is_some_and(|owner| owner.peers.is_some())
                            }))
            })
            .and_then(|node| {
                self.rust_private_calls
                    .get_or_init(|| {
                        let project = self.rust_path_owner_project.private_call_project()?;
                        if !self.rust_path_owner_enabled
                            && !self.indexed_rust_source_matches(project, source)
                        {
                            return None;
                        }
                        super::rust_owner_alias::private_calls(
                            node,
                            source,
                            Path::new(self.path_str),
                            self.file_contexts,
                            project,
                        )
                    })
                    .as_ref()?
                    .get(&node.id())
                    .copied()
                    .filter(|call| {
                        !matches!(call, PrivateCall::Unchanged(_))
                            || !self
                                .rust_opaque_attributes
                                .get_or_init(|| {
                                    super::rust_macro_site::OpaqueAttributeScopes::build(
                                        node, source,
                                    )
                                })
                                .contains(node)
                    })
            })
            .unwrap_or_default();
        // 変更した inherent メソッドの参照だけ、パスの修飾が指す型の名前を確かめる (Issue #470)。
        let rust_call_owner_id = if self.ref_lang == Some(LangId::Rust)
            && !is_import
            && !rust_attribute_call
            && rust_macro_site.is_none()
            && self.sym_to_fc[ix].iter().any(|&fc| {
                self.file_contexts[fc as usize]
                    .rust_inherent_method_owners
                    .contains_key(&self.all_symbol_names[ix])
                    && self.same_owner_package(fc as usize)
            }) {
            node.and_then(|node| {
                let bindings = self
                    .rust_method_bindings
                    .get_or_init(|| {
                        let methods: std::collections::HashSet<_> = self
                            .file_contexts
                            .iter()
                            .enumerate()
                            .filter(|(fc, ctx)| {
                                !ctx.rust_inherent_method_owners.is_empty()
                                    && self.same_owner_package(*fc)
                            })
                            .flat_map(|(_, ctx)| {
                                ctx.rust_inherent_method_owners.keys().map(String::as_str)
                            })
                            .collect();
                        // 別のワーカーが門の失敗を確定させ、対象のメソッドが残らなければ索引を作らない。
                        if methods.is_empty() {
                            return None;
                        }
                        super::rust_owner_alias::MethodBindings::build(
                            node,
                            source,
                            self.path_str,
                            self.reference_module()?,
                            self.rust_path_owner_project,
                            |name| methods.contains(name),
                        )
                    })
                    .as_ref()?;
                bindings.call_owner(node)
            })
            .map_or(u32::MAX, |owner| {
                self.pool
                    .lock()
                    .expect("string pool mutex poisoned")
                    .intern(owner)
            })
        } else {
            u32::MAX
        };
        // マクロの位置は、非公開の自由関数の除外の候補 (`rust_private_root_functions`) の参照でだけ
        // 求める (ほかでは使わない。参照ごとに根までの内側の属性を読み直さない)。
        let rust_private_function_candidate = self.sym_to_fc.get(ix).is_some_and(|contexts| {
            contexts.iter().any(|&fc_ix| {
                self.file_contexts[fc_ix as usize]
                    .rust_private_root_functions
                    .contains(&self.all_symbol_names[ix])
            })
        });
        // include! で同じモジュールに入る自由関数は use なしで直接呼べる (Issue #944)。
        if rust_private_function_candidate
            && let (Some(node), Some((_, ancestors))) = (node, rust_scope)
            && node.kind() == "identifier"
            && rust_expression_is_called(node)
        {
            let index = self
                .rust_path_owner
                .get_or_init(|| super::rust_path_owner::RustPathOwnerIndex::build(node, source));
            if let Some(&fc) = self.sym_to_fc[ix].iter().find(|&&fc| {
                self.file_contexts[fc as usize]
                    .rust_private_root_functions
                    .contains(&self.all_symbol_names[ix])
                    && self.rust_source_paths[fc as usize]
                        .as_deref()
                        .is_some_and(|changed| {
                            index.directly_includes(
                                ancestors,
                                source,
                                Path::new(self.path_str),
                                self.rust_path_owner_project,
                                changed,
                            )
                        })
            }) {
                rust_private_call_target = PrivateCall::Changed(fc);
            }
        }
        let rust_name_site = match (node, rust_format_capture) {
            (Some(node), _)
                if self.ref_lang == Some(LangId::Rust) && rust_private_function_candidate =>
            {
                super::rust_macro_site::macro_site(node, source, &self.rust_scope_attributes)
            }
            (Some(_), _) if self.ref_lang == Some(LangId::Rust) => {
                super::rust_macro_site::MacroSite::Unknown
            }
            // 書式の暗黙キャプチャは書式のマクロの引数の中にある。文字列から読んだ参照
            // (`#[serde(default = "crate::translate")]`) は、属性の文字列が公開マクロの本体で別の
            // クレートへ運ばれ得るので、名前を解決する場所を決めない。
            (None, _) if self.ref_lang == Some(LangId::Rust) => {
                super::rust_macro_site::MacroSite::Unknown
            }
            (None, Some(_)) => super::rust_macro_site::MacroSite::Unknown,
            _ => super::rust_macro_site::MacroSite::Plain,
        };
        let rust_impl_trait_name = self.ref_lang == Some(LangId::Rust)
            && node.is_some_and(|node| {
                node.kind() == "type_identifier"
                    && self.sym_to_fc[ix].iter().any(|&fc| {
                        self.file_contexts[fc as usize]
                            .rust_private_root_items
                            .get(&self.all_symbol_names[ix])
                            .is_some_and(|item| item.plain_type_alias)
                    })
                    && super::rust_private_items::is_impl_trait_name(node)
                    && !self
                        .rust_opaque_attributes
                        .get_or_init(|| {
                            super::rust_macro_site::OpaqueAttributeScopes::build(node, source)
                        })
                        .contains(node)
                    && self.binding_view(source).is_some()
            });
        let rust_private_type_site = self.ref_lang == Some(LangId::Rust)
            && self.sym_to_fc.get(ix).is_some_and(|contexts| {
                contexts.iter().any(|&fc_ix| {
                    self.file_contexts[fc_ix as usize]
                        .rust_private_types
                        .contains(&self.all_symbol_names[ix])
                })
            })
            && match rust_macro_site {
                // 写しに対応した参照は、書き換えていない token tree の外にある (`MacroCopy::site`)。
                Some(_) => true,
                None => node.is_some_and(|node| {
                    !self
                        .rust_token_trees
                        .get_or_init(|| {
                            let mut root = node;
                            while let Some(parent) = root.parent() {
                                root = parent;
                            }
                            crate::engine::rust_macro_name::TokenTreeSpans::build(root)
                        })
                        .has_ancestor(node)
                }),
            };
        let rust_std_origin = self.ref_lang == Some(LangId::Rust)
            && node.is_some_and(|node| {
                self.rust_std_origin
                    .get_or_init(|| super::rust_std_origin::RustStdOriginIndex::build(node, source))
                    .as_ref()
                    .is_some_and(|index| index.proves_std_owner(node, source))
                    && *self
                        .rust_std_project_allowed
                        .get_or_init(|| self.rust_std_project.allows(self.source_path_str))
            });

        let collection_value = self.ref_lang == Some(LangId::Rust)
            && self.all_symbol_names[ix] == "new"
            && self.sym_to_fc[ix].iter().any(|&fc| {
                self.file_contexts[fc as usize]
                    .rust_receiverless_associated_names
                    .contains("new")
            })
            && node.is_some_and(|node| {
                self.rust_collections
                    .get_or_init(|| {
                        let bindings = super::rust_std_origin::CollectionBindings::build(
                            node,
                            source,
                            self.rust_std_origin.get()?.as_ref(),
                            |root| {
                                self.binding_view(source).is_some_and(|view| {
                                    view.parent_glob_preserves_collections(
                                        Path::new(self.path_str),
                                        root,
                                    )
                                    .is_some()
                                })
                            },
                        )?;
                        self.binding_view(source)?
                            .allows_collection_constructors(Path::new(self.path_str))
                            .then_some(bindings)
                    })
                    .as_ref()
                    .is_some_and(|b| b.proves(node, source))
                    && !self
                        .rust_opaque_attributes
                        .get_or_init(|| {
                            super::rust_macro_site::OpaqueAttributeScopes::build(node, source)
                        })
                        .contains(node)
            });
        let python_import_owner_id = if self.ref_lang == Some(LangId::Python) {
            node.and_then(|node| {
                self.python_imports
                    .get_or_init(|| {
                        super::python_imports::PythonImportIndex::build(
                            node,
                            source,
                            self.dir,
                            self.path_str,
                            self.changed_names,
                            self.python_import_cache,
                            self.new_side_is_worktree,
                        )
                    })
                    .as_ref()?
                    .owner(node, source)
            })
            .and_then(|owner| owner.to_str())
            .map_or(u32::MAX, |owner| {
                self.pool
                    .lock()
                    .expect("string pool mutex poisoned")
                    .intern(&crate::git_support::normalize_workspace_separators(owner))
            })
        } else {
            u32::MAX
        };

        let original_site = rust_macro_site.is_none();
        let rust_owner = if let (Some(index), Some(node)) = (owner_index, owner_node) {
            let path = Path::new(self.dir);
            let type_owner = || {
                index
                    .type_owner(
                        node,
                        owner_source,
                        path,
                        self.path_str,
                        self.rust_path_owner_project,
                    )
                    .or_else(|| {
                        original_site
                            .then(|| {
                                super::rust_reexport_owner::owner(
                                    node,
                                    owner_source,
                                    path,
                                    self.path_str,
                                    self.rust_path_owner_project,
                                    super::rust_reexport_owner::Namespace::Type,
                                    &self.rust_scope_rebinds,
                                )
                            })
                            .flatten()
                    })
                    .map(|owner| (owner, false))
            };
            let function_owner = || {
                let imported = |site, text: &[u8]| {
                    super::rust_reexport_owner::owner(
                        site,
                        text,
                        path,
                        self.path_str,
                        self.rust_path_owner_project,
                        super::rust_reexport_owner::Namespace::Function,
                        &self.rust_scope_rebinds,
                    )
                };
                index
                    .free_function_owner(
                        node,
                        owner_source,
                        path,
                        self.path_str,
                        self.rust_path_owner_project,
                    )
                    .or_else(|| {
                        original_site
                            .then(|| imported(node, owner_source))
                            .flatten()
                    })
                    .or_else(|| {
                        if !original_site
                            || is_import
                            || node.kind() != "identifier"
                            || !rust_expression_is_called(node)
                            || !changed_free_function()
                        {
                            return None;
                        }
                        let (scope, ancestors) = rust_scope?;
                        let name = &self.all_symbol_names[ix];
                        if scope.has_lexical_name(name, node, ancestors) {
                            return None;
                        }
                        index.imported_library_function(
                            ancestors,
                            name,
                            source,
                            Path::new(self.path_str),
                            self.rust_path_owner_project,
                        )
                    })
                    .or_else(|| {
                        // 標準マクロの引数内や同じブロックの呼び出しは、写しで
                        // 内側の use を確かめてから元のファイル直下の import を辿る。
                        if node.kind() != "identifier"
                            || !rust_expression_is_called(node)
                            || !changed_free_function()
                        {
                            return None;
                        }
                        let (copy, site, _) = rust_macro_site.or_else(macro_copy_site)?;
                        imported(site, copy.source())
                    })
                    .or_else(|| {
                        // 同じブロックの標準マクロを式に戻し、子モジュールへの呼び出しを再確認する。
                        let callee = node.parent()?;
                        if !original_site
                            || callee.kind() != "scoped_identifier"
                            || callee.child_by_field_name("name") != Some(node)
                            || callee.child_by_field_name("path")?.kind() != "identifier"
                            || !rust_expression_is_called(callee)
                            || !changed_free_function()
                        {
                            return None;
                        }
                        let (copy, site, _) = macro_copy_site()?;
                        copy.index().free_function_owner(
                            site,
                            copy.source(),
                            path,
                            self.path_str,
                            self.rust_path_owner_project,
                        )
                    })
                    .map(|owner| (owner, true))
            };
            let owner = if is_import && self.ref_lang == Some(LangId::Rust) {
                match (type_owner(), function_owner()) {
                    (Some(owner), None) => Some(owner),
                    (None, Some(owner)) => Some(owner),
                    _ => None,
                }
            } else if node.kind() == "type_identifier" {
                type_owner()
            } else {
                function_owner()
            };
            owner.or_else(|| {
                index
                    .enum_variant_owner(
                        node,
                        owner_source,
                        path,
                        self.path_str,
                        self.rust_path_owner_project,
                    )
                    .map(|owner| (owner, false))
            })
        } else {
            None
        };
        let rust_owner = rust_owner.or_else(|| {
            if self.rust_path_owner_enabled
                || self.ref_lang != Some(LangId::Rust)
                || !changed_free_function()
            {
                return None;
            }
            let node = node?;
            let callee = node.parent()?;
            if callee.kind() != "scoped_identifier"
                || callee.child_by_field_name("name") != Some(node)
                || !rust_expression_is_called(callee)
            {
                return None;
            }
            // 作業ツリーで見つけた呼び出しは、ファイル全体が index と一致したときだけ使う。
            self.binding_view(source)?;
            self.rust_path_owner
                .get_or_init(|| super::rust_path_owner::RustPathOwnerIndex::build(node, source))
                .free_function_owner(
                    node,
                    source,
                    Path::new(self.dir),
                    self.path_str,
                    self.rust_path_owner_project,
                )
                .map(|path| (path, true))
        });
        let rust_owner = rust_owner.or_else(|| {
            if self.ref_lang != Some(LangId::Rust)
                || !self
                    .rust_nominal_names
                    .contains(self.all_symbol_names[ix].as_str())
            {
                return None;
            }
            let view = self.binding_view(source)?;
            let node = owner_node?;
            let index = owner_index.unwrap_or_else(|| {
                self.rust_path_owner.get_or_init(|| {
                    super::rust_path_owner::RustPathOwnerIndex::build(node, owner_source)
                })
            });
            index
                .nominal_owner(
                    node,
                    owner_source,
                    Path::new(self.path_str),
                    view,
                    self.rust_nominal_names,
                    self.file_contexts,
                )
                .map(|path| (path, false))
        });
        let rust_independent_pointer = self.ref_lang == Some(LangId::Rust)
            && node.is_some_and(|n| {
                n.kind() == "identifier"
                    && n.parent().is_some_and(|p| {
                        p.kind() == "scoped_identifier" && p.child_by_field_name("name") == Some(n)
                    })
                    && self.sym_to_fc[ix].iter().any(|&fc| {
                        !self.file_contexts[fc as usize].sig_changes.is_empty()
                            && self.file_contexts[fc as usize]
                                .rust_function_names
                                .contains(&self.all_symbol_names[ix])
                    })
                    && super::rust_path_owner::RustPathOwnerIndex::in_pointer_initializer(n)
                    && self.binding_view(source).is_some_and(|view| {
                        self.rust_path_owner
                            .get_or_init(|| {
                                super::rust_path_owner::RustPathOwnerIndex::build(n, source)
                            })
                            .independent_pointer(n, source, Path::new(self.path_str), view)
                    })
            });
        let scoped_node = node.filter(|n| {
            check_module_scope
                && !self
                    .rust_opaque_attributes
                    .get_or_init(|| {
                        super::rust_macro_site::OpaqueAttributeScopes::build(*n, source)
                    })
                    .contains(*n)
        });
        let scoped_view = self.rust_binding_view.get().copied().flatten();
        let rust_module_scope_site = check_module_scope
            && (copied_site.is_some()
                || scoped_node.is_some_and(|node| {
                    !node
                        .parent()
                        .is_some_and(|p| matches!(p.kind(), "token_tree" | "token_repetition"))
                        || scoped_view.is_some_and(|view| {
                            view.macro_tokens_stay_in_module()
                                || self
                                    .rust_path_owner
                                    .get_or_init(|| {
                                        super::rust_path_owner::RustPathOwnerIndex::build(
                                            node, source,
                                        )
                                    })
                                    .json_expression(node, source, Path::new(self.path_str), view)
                        })
                }));
        // 修飾パスと字句束縛の照合には名前を渡すので、index との行末の違いは許せる。
        let name_view = scoped_view.or_else(|| {
            scoped_node?;
            let name = &self.all_symbol_names[ix];
            if !self.sym_to_fc[ix].iter().any(|&fc| {
                self.file_contexts[fc as usize]
                    .rust_explicit_widenings
                    .contains_key(name)
            }) {
                return None;
            }
            let view = self.rust_path_owner_project.staged_bindings()?;
            self.indexed_rust_source_matches(view, source)
                .then_some(view)
        });
        let known_owner = scoped_node
            .filter(|_| scoped_function)
            .filter(|node| node.kind() == "identifier")
            .zip(name_view)
            .and_then(|(node, view)| {
                self.rust_path_owner
                    .get_or_init(|| super::rust_path_owner::RustPathOwnerIndex::build(node, source))
                    .qualified_call_owner(node, source, Path::new(self.path_str), view)
            });
        use super::rust_path_owner::QualifiedCallOwner;
        let definite_type = matches!(known_owner, Some(QualifiedCallOwner::Type));
        let rust_owner = rust_owner.or(match known_owner {
            Some(QualifiedCallOwner::Function(path)) => Some((path, true)),
            _ => None,
        });
        let rule_name = node
            .filter(|node| {
                rust_private_function_candidate
                    && matches!(
                        rust_name_site,
                        super::rust_macro_site::MacroSite::Unknown
                            | super::rust_macro_site::MacroSite::RuleBody
                    )
                    && node.kind() == "identifier"
            })
            .and_then(|node| {
                let index = self.rust_path_owner.get_or_init(|| {
                    super::rust_path_owner::RustPathOwnerIndex::build(node, source)
                });
                index.rule_name(node, source)
            });
        use super::rust_path_owner::RuleName;
        let rust_name_site =
            if matches!(rule_name, Some(RuleName::Macro)) && self.binding_view(source).is_some() {
                super::rust_macro_site::MacroSite::RuleMacroName
            } else {
                rust_name_site
            };
        let rust_owner = rust_owner.or_else(|| {
            let (
                super::rust_macro_site::MacroSite::Unknown,
                Some(RuleName::DefinitionCratePath(path)),
            ) = (rust_name_site, rule_name)
            else {
                return None;
            };
            self.binding_view(source)?
                .macro_function(Path::new(self.path_str), path)
                .map(|file| (file, true))
        });
        let rust_owner_path_id = rust_owner
            .as_ref()
            .and_then(|(owner, _)| owner.to_str())
            .map_or(u32::MAX, |owner| {
                self.pool
                    .lock()
                    .expect("string pool mutex poisoned")
                    .intern(owner)
            });
        let rust_owner_is_free_function = rust_owner.is_some_and(|(_, is_free)| is_free);
        let rust_alias_import_used = self.ref_lang == Some(LangId::Rust)
            && node.is_some_and(|node| {
                super::rust_reexport_owner::alias_import_used(
                    node,
                    source,
                    Path::new(self.dir),
                    self.path_str,
                    self.rust_path_owner_project,
                )
            });
        let tracing_field = self.ref_lang == Some(LangId::Rust)
            && node.is_some_and(|n| {
                n.kind() == "identifier" && n.parent().is_some_and(|p| p.kind() == "token_tree")
            })
            && changed_free_function()
            && node.is_some_and(|node| {
                self.rust_path_owner
                    .get_or_init(|| super::rust_path_owner::RustPathOwnerIndex::build(node, source))
                    .tracing_field(node, source, Path::new(self.path_str), || {
                        self.binding_view(source)
                    })
            });
        // `detail::visible` の `detail` と、メソッドも指せる `Screen::detail` の末尾を区別する。
        let rust_path_qualifier = (owner_index.is_some() || rust_function_target)
            && owner_node
                .is_some_and(super::rust_path_owner::RustPathOwnerIndex::is_nonterminal_path);
        let rust_nonterminal_path = rust_path_qualifier
            && rust_function_target
            && node.is_some_and(|node| {
                !self
                    .rust_opaque_attributes
                    .get_or_init(|| {
                        super::rust_macro_site::OpaqueAttributeScopes::build(node, source)
                    })
                    .contains(node)
            })
            && self.binding_view(source).is_some();
        let rust_non_function_path = definite_type
            || tracing_field
            || (rust_private_function_candidate
                && rust_name_site == super::rust_macro_site::MacroSite::Plain
                && node.zip(rust_scope).is_some_and(|(site, (_, ancestors))| {
                    let [.., call, path] = ancestors else {
                        return false;
                    };
                    call.kind() == "call_expression"
                        && call.child_by_field_name("function") == Some(*path)
                        && path.kind() == "scoped_identifier"
                        && path.child_by_field_name("name") == Some(site)
                        && self.binding_view(source).is_some_and(|view| {
                            self.rust_path_owner
                                .get_or_init(|| {
                                    super::rust_path_owner::RustPathOwnerIndex::build(site, source)
                                })
                                .nested_associated_call(
                                    *path,
                                    source,
                                    Path::new(self.path_str),
                                    view,
                                )
                        })
                }))
            || owner_index.zip(owner_node).is_some_and(|(index, node)| {
                rust_path_qualifier
                    || index.is_local_associated_path(
                        node,
                        owner_source,
                        Path::new(self.dir),
                        self.path_str,
                        self.rust_path_owner_project,
                        self.rust_cargo_reachability,
                    )
            });
        let rust_registry_qualified_call = !rust_non_function_path
            && rust_owner_index.zip(node).is_some_and(|(index, node)| {
                index.is_registry_qualified_call(
                    node,
                    source,
                    Path::new(self.dir),
                    self.path_str,
                    self.rust_path_owner_project,
                )
            });
        let rust_plain_name = self.ref_lang == Some(LangId::Rust)
            && !rust_macro_callee
            && owner_node.is_some_and(|node| {
                matches!(node.kind(), "identifier" | "type_identifier")
                    && node.parent().is_none_or(|parent| {
                        !matches!(
                            parent.kind(),
                            "scoped_identifier" | "scoped_type_identifier"
                        )
                    })
            });
        let constant_read = rust_plain_name
            && !is_import
            && self
                .rust_constant_names
                .contains(&self.all_symbol_names[ix])
            && node.is_some_and(|n| {
                refs::is_rust_shadowable_value_identifier(n)
                    && !n
                        .parent()
                        .is_some_and(|p| matches!(p.kind(), "token_tree" | "token_repetition"))
            });
        let attribute_constant = constant_read
            && node.is_some_and(|n| {
                self.rust_opaque_attributes
                    .get_or_init(|| super::rust_macro_site::OpaqueAttributeScopes::build(n, source))
                    .contains(n)
            });
        let staged_local_value = constant_read && !attribute_constant
            && !self.rust_path_owner_enabled
            && node.is_some_and(|n| {
                self.rust_path_owner
                    .get_or_init(|| super::rust_path_owner::RustPathOwnerIndex::build(n, source))
                    .plain_local_value_owner(n, source, &self.all_symbol_names[ix])
                    // 字句束縛は同じファイルの木で確定する。行末だけの差では束縛は変わらない。
                    && self.rust_path_owner_project.staged_bindings().is_some_and(|view| self.indexed_rust_source_matches(view, source))
            });
        let rust_local_owner = staged_local_value
            || (rust_plain_name
                && owner_index.zip(owner_node).is_some_and(|(index, node)| {
                    index.plain_local_owner(node, owner_source, &self.all_symbol_names[ix])
                        || index.plain_local_value_owner(
                            node,
                            owner_source,
                            &self.all_symbol_names[ix],
                        )
                        || index.format_local_value_owner(
                            node,
                            owner_source,
                            &self.all_symbol_names[ix],
                            Path::new(self.dir),
                            self.path_str,
                            self.rust_path_owner_project,
                        )
                }))
            || rust_owner_index
                .zip(rust_format_capture)
                .is_some_and(|(index, tree)| {
                    index.format_capture_local_owner(
                        tree,
                        source,
                        &self.all_symbol_names[ix],
                        Path::new(self.dir),
                        self.path_str,
                        self.rust_path_owner_project,
                    )
                });
        let visibility_independent = scoped_node.zip(name_view).is_some_and(|(node, view)| {
            let ([fc], Some((scope, ancestors))) = (self.sym_to_fc[ix].as_slice(), rust_scope)
            else {
                return false;
            };
            let ctx = &self.file_contexts[*fc as usize];
            let name = &self.all_symbol_names[ix];
            !is_import
                && refs::is_rust_shadowable_value_identifier(node)
                && ctx.rust_super_functions.contains(name)
                && ctx.rust_explicit_widenings.contains_key(name)
                && ctx.new_path != self.path_str
                && self
                    .rust_path_owner
                    .get_or_init(|| super::rust_path_owner::RustPathOwnerIndex::build(node, source))
                    .outside_widened_binding(
                        ancestors,
                        scope.has_lexical_name(name, node, ancestors),
                        source,
                        (Path::new(&ctx.new_path), name),
                        Path::new(self.path_str),
                        view,
                    )
        });
        let separate_inherent = self.ref_lang == Some(LangId::Rust)
            && !is_import
            && node.is_some_and(|node| {
                let [fc] = self.sym_to_fc[ix].as_slice() else {
                    return false;
                };
                let ctx = &self.file_contexts[*fc as usize];
                let name = &self.all_symbol_names[ix];
                let visibility_edit = ctx
                    .rust_method_visibility
                    .as_ref()
                    .filter(|edit| &edit.name == name);
                if node.kind() != "identifier" {
                    return false;
                }
                let explicit_trait = visibility_edit.is_some() && explicit_rust_trait_member(node);
                let check_owner = (ctx.rust_receiverless_associated_names.contains(name)
                    && ctx.rust_inherent_method_owners.contains_key(name))
                    || ctx.narrowed_method().is_some_and(|edit| &edit.name == name);
                if !explicit_trait && !check_owner {
                    return false;
                }
                let view = self.binding_view(source).or_else(|| {
                    visibility_edit?;
                    let view = self.rust_path_owner_project.staged_bindings()?;
                    self.indexed_rust_source_matches(view, source)
                        .then_some(view)
                });
                view.is_some_and(|view| {
                    (explicit_trait
                        && !self
                            .rust_opaque_attributes
                            .get_or_init(|| {
                                super::rust_macro_site::OpaqueAttributeScopes::build(node, source)
                            })
                            .contains(node))
                        || (check_owner
                            && self
                                .rust_path_owner
                                .get_or_init(|| {
                                    super::rust_path_owner::RustPathOwnerIndex::build(node, source)
                                })
                                .separate_inherent_call(
                                    node,
                                    source,
                                    Path::new(self.path_str),
                                    ctx,
                                    view,
                                ))
                })
            });
        let rust_local_owner = rust_local_owner
            || separate_inherent
            || visibility_independent
            || (rust_name_site == super::rust_macro_site::MacroSite::RuleBody
                && rust_owner_index
                    .zip(node)
                    .is_some_and(|(index, node)| index.closed_local_rule_calls(node, source))
                && self
                    .reference_module()
                    .is_some_and(|module| module.path.is_empty() && module.library_only)
                && self.owner_layout_proved());
        let rust_direct_import_site = rust_owner_index.zip(node).is_some_and(|(index, node)| {
            index.is_tracked_direct_import_site(node, source, &self.all_symbol_names[ix])
        });
        let rust_import_binding_safe = (rust_plain_name
            && owner_index.zip(owner_node).is_some_and(|(index, node)| {
                index.plain_import_binding_safe(node, owner_source, &self.all_symbol_names[ix])
            }))
            || rust_owner_index
                .zip(rust_format_capture)
                .is_some_and(|(index, tree)| {
                    index.format_capture_import_binding_safe(
                        tree,
                        source,
                        &self.all_symbol_names[ix],
                        Path::new(self.dir),
                        self.path_str,
                        self.rust_path_owner_project,
                    )
                });
        // 直接 import の証明は、参照と同じ名前空間の宣言が import の先にあることを求める。
        let rust_import_namespace = if rust_direct_import_site {
            super::rust_path_owner::ImportNamespace::Any
        } else if owner_node.is_some_and(|node| node.kind() == "type_identifier") {
            super::rust_path_owner::ImportNamespace::Type
        } else {
            super::rust_path_owner::ImportNamespace::Value
        };
        // 初期値だけを変えた非公開の const / static の参照だけ、値の使われ方を構文で確かめる。
        let rust_value_use = match node {
            Some(node)
                if self.ref_lang == Some(LangId::Rust)
                    && self.sym_to_fc.get(ix).is_some_and(|contexts| {
                        contexts.iter().any(|&fc_ix| {
                            self.file_contexts[fc_ix as usize]
                                .rust_value_only_constants
                                .contains_key(&self.all_symbol_names[ix])
                        })
                    }) =>
            {
                let local_macros = self
                    .rust_local_macros
                    .get_or_init(|| super::rust_const_value::LocalMacros::collect(node, source));
                super::rust_const_value::classify(node, source, local_macros)
            }
            _ => super::rust_const_value::RustValueUse::Unproven,
        };

        let prelude_value = matches!(
            lexical_binding,
            LexicalBinding::RustCapturedClosure | LexicalBinding::RustReboundParameter
        ) && self.binding_view(source).is_some_and(|view| {
            node.is_some_and(|node| {
                self.rust_path_owner
                    .get_or_init(|| super::rust_path_owner::RustPathOwnerIndex::build(node, source))
                    .unshadowed_prelude_types(Path::new(self.path_str), view)
            })
        });

        let jsx_shape_id = if self.ref_lang == Some(LangId::Tsx) {
            node.and_then(|node| {
                let clean = *self
                    .jsx_parse_clean
                    .get_or_init(|| super::jsx_props::parse_is_clean(node));
                super::jsx_props::caller_shape(node, source, clean)
            })
            .and_then(|shape| {
                let id = u32::try_from(self.jsx_shapes.len()).ok()?;
                self.jsx_shapes.push(shape);
                Some(id)
            })
            .unwrap_or(u32::MAX)
        } else {
            u32::MAX
        };
        self.ref_events.push(RefEventMini {
            python_non_method_site: self.ref_lang == Some(LangId::Python)
                && node.is_some_and(|node| {
                    self.python_imports
                        .get()
                        .and_then(Option::as_ref)
                        .is_some_and(|index| index.is_non_method_site(node))
                }),
            python_attribute_write: self.ref_lang == Some(LangId::Python)
                && self.new_side_is_worktree
                && self
                    .python_imports
                    .get()
                    .is_some_and(|index| index.is_some())
                && node.is_some_and(super::python_imports::attribute_is_plain_write),
            python_own_name: false,
            js_signature_site,
            sym_ix,
            line: line as u32,
            column: column as u32,
            caller_name_id: u32::MAX,
            is_import,
            rust_alias_import_used,
            confidence: confidence_u8,
            local_shadow_hint,
            ts_import_binding_use,
            ts_rebound_const_owner,
            alias_owner,
            ref_in_macro: ref_in_macro || rust_attribute_call || attribute_constant,
            rust_macro_evidence,
            rust_not_function_site,
            rust_compiler_site,
            rust_macro_callee,
            rust_receiver_member: rust_receiver_member && !rust_attribute_call,
            rust_plain_dot_call,
            rust_attribute_call,
            rust_method_syntax,
            rust_explicit_method_owner_id,
            rust_private_call_target,
            rust_call_owner_id,
            rust_private_type_site,
            rust_impl_trait_name,
            rust_name_site,
            rust_module_scope_site,
            rust_std_origin,
            fn_value_ref: usage == refs::RefUsageRole::FunctionValue,
            member_path_id,
            member_owner: u32::MAX,
            jsx_shape_id,
            unproven_module_ref,
            rust_collection_value: collection_value,
            rust_independent_pointer,
            rust_value_binding: library_argument
                || lexical_binding == LexicalBinding::RustValueBinding
                || copied_binding
                || prelude_value
                || lexical_binding == LexicalBinding::RustScopedValue
                    && node.is_some_and(|node| {
                        !self
                            .rust_opaque_attributes
                            .get_or_init(|| {
                                super::rust_macro_site::OpaqueAttributeScopes::build(node, source)
                            })
                            .contains(node)
                    })
                || (lexical_binding == LexicalBinding::RustMacroValueBinding
                    && self.rust_path_owner_enabled
                    && self.rust_path_owner_project.allows_macro_value_bindings()),
            python_import_owner_id,
            rust_owner_path_id,
            rust_owner_is_free_function,
            rust_nonterminal_path,
            rust_non_function_path,
            rust_registry_qualified_call,
            rust_local_owner: rust_local_owner && !attribute_constant,
            rust_direct_import_site,
            rust_import_binding_safe,
            rust_import_namespace,
            rust_value_use,
        });
    }
}

/// `name` の変更が、モジュールから import できる関数かクラスのものか。
fn is_python_module_declaration(context: &FileContext, name: &str) -> bool {
    context.python_modified_module_function_names.contains(name)
        || context.lang_id == LangId::Python
            && context.affected.iter().any(|symbol| {
                symbol.name == name && symbol.kind == "class" && symbol.change_type == "modified"
            })
}

/// 同名の別 kind をまとめて除外しない。変更後 kind も含めて全件を確認する。
fn rust_function_only(context: &FileContext, name: &str) -> bool {
    context.lang_id == LangId::Rust && context.rust_function_names.contains(name)
}

/// 識別子 `node` が、型検査が通るコードでは関数のアイテムを指しえない位置にあるか。関数の
/// アイテムはフィールドを持たず、二項演算子の左辺・`*`・`-`・`!`・添字の基・`?`・`.await` に
/// 使えず (演算子は関数のアイテムの型に実装されておらず、孤児規則で足せない。関数ポインタへの
/// 実装にも変換されない)、代入の左辺にもならず、パターンにも書けない。
/// 呼び出しの引数・タプルの要素・`&`・`as`・二項演算子の右辺などは関数の値でもありうるので
/// 含めない (`impl<F: Fn(u32) -> u32> Shr<F> for Pipeline` なら `pipeline >> run` が書ける)。
fn rust_not_function_position(node: tree_sitter::Node<'_>) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    match parent.kind() {
        // `run.id` (呼び出しでないフィールドの参照の値)。`run.clone()`・`run.pipe::<u32>()` は
        // 関数の値のメソッドでもありうる。
        "field_expression" => {
            parent.child_by_field_name("value") == Some(node) && !rust_expression_is_called(parent)
        }
        // 右辺は両辺が bool の `&&`・`||` のときだけ。
        "binary_expression" => {
            parent.child_by_field_name("left") == Some(node)
                || parent
                    .child_by_field_name("operator")
                    .is_some_and(|operator| matches!(operator.kind(), "&&" | "||"))
        }
        "unary_expression" | "try_expression" => true,
        // Rust 2015 の `run.await()` は `await` という名前のメソッドの呼び出しで、関数の値を受け手に
        // できる (`impl<F: Fn(u32) -> u32> Invoke for F`)。
        "await_expression" => !rust_expression_is_called(parent),
        "index_expression" => parent.named_child(0) == Some(node),
        "assignment_expression" | "compound_assignment_expr" => {
            parent.child_by_field_name("left") == Some(node)
        }
        _ => rust_pattern_binding(node, parent),
    }
}

/// パターンの深さの上限。これより深い入れ子はパターンと確かめない (保守側)。
const MAX_PATTERN_DEPTH: usize = 32;

/// 識別子 `node` (親は `parent`) が、`let`・引数・クロージャの引数・match の腕・`for`・`if let` の
/// パターンの名前か。パターンの名前は束縛・定数・構造体やバリアントで、関数のアイテムは書けない
/// (型検査で弾かれる)。パターンの包みをたどり、パターンを持つ構文のパターンの位置に着けば真。
/// パターンの中の式 (match のガード・経路の一部・範囲の端など) は偽。
fn rust_pattern_binding(node: tree_sitter::Node<'_>, parent: tree_sitter::Node<'_>) -> bool {
    let (mut child, mut current) = (node, parent);
    for _ in 0..MAX_PATTERN_DEPTH {
        match current.kind() {
            "tuple_pattern"
            | "slice_pattern"
            | "ref_pattern"
            | "mut_pattern"
            | "reference_pattern"
            | "captured_pattern"
            | "or_pattern"
            | "tuple_struct_pattern"
            | "struct_pattern"
            | "field_pattern" => {}
            "match_pattern" => {
                if current.child_by_field_name("condition") == Some(child) {
                    return false;
                }
            }
            "closure_parameters" => return true,
            "let_declaration" | "parameter" | "for_expression" | "let_condition" | "match_arm" => {
                return current.child_by_field_name("pattern") == Some(child);
            }
            _ => return false,
        }
        child = current;
        let Some(next) = current.parent() else {
            return false;
        };
        current = next;
    }
    false
}

fn is_rust_receiver_member(node: tree_sitter::Node<'_>) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    if parent.kind() != "field_expression"
        || !parent
            .child_by_field_name("field")
            .is_some_and(|field| field.id() == node.id())
    {
        return false;
    }
    let mut ancestor = Some(parent);
    while let Some(current) = ancestor {
        if current.kind() == "token_tree" {
            return false;
        }
        ancestor = current.parent();
    }
    true
}

/// `is_rust_receiver_member` で確認したフィールドが呼び出し先か。
fn rust_member_is_called(node: tree_sitter::Node<'_>) -> bool {
    node.parent().is_some_and(rust_expression_is_called)
}

/// 式 `expr` が呼び出し先か (`expr()`・`expr::<T>()`。`recv.f()` のメソッドの呼び出しを含む)。
fn rust_expression_is_called(expr: tree_sitter::Node<'_>) -> bool {
    let callee = expr
        .parent()
        .filter(|generic| {
            generic.kind() == "generic_function"
                && generic
                    .child_by_field_name("function")
                    .is_some_and(|function| function.id() == expr.id())
        })
        .unwrap_or(expr);
    callee.parent().is_some_and(|call| {
        call.kind() == "call_expression"
            && call
                .child_by_field_name("function")
                .is_some_and(|function| function.id() == callee.id())
    })
}

/// `<T as Trait>::member` は inherent メソッドを選ばない。
fn explicit_rust_trait_member(node: tree_sitter::Node<'_>) -> bool {
    node.parent().is_some_and(|member| {
        member.kind() == "scoped_identifier"
            && member.child_by_field_name("name") == Some(node)
            && member.child_by_field_name("path").is_some_and(|path| {
                path.kind() == "bracketed_type"
                    && path
                        .named_children(&mut path.walk())
                        .any(|ty| ty.kind() == "qualified_type")
            })
    })
}

fn enclosing_rust_impl_owner<'a>(node: tree_sitter::Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    let mut ancestor = node.parent();
    while let Some(parent) = ancestor {
        if parent.kind() == "impl_item" {
            let owner = parent.child_by_field_name("type")?;
            let owner = if owner.kind() == "generic_type" {
                owner.named_child(0)?
            } else {
                owner
            };
            return (owner.kind() == "type_identifier")
                .then(|| owner.utf8_text(source).ok())
                .flatten();
        }
        ancestor = parent.parent();
    }
    None
}

/// A written receiver type is only a hint: aliases can refer to the changed type.
/// Use a mismatch to lower confidence, never to erase the reference.
fn rust_explicit_method_owner<'a>(
    node: tree_sitter::Node<'_>,
    source: &'a [u8],
) -> Option<&'a str> {
    let parent = node.parent()?;
    if is_rust_receiver_member(node) {
        let receiver = parent.child_by_field_name("value")?;
        return (receiver.utf8_text(source).ok()? == "self")
            .then(|| enclosing_rust_impl_owner(node, source))
            .flatten();
    }
    if parent.kind() != "scoped_identifier"
        || !parent
            .child_by_field_name("name")
            .is_some_and(|name| name.id() == node.id())
    {
        return None;
    }
    let path = parent.child_by_field_name("path")?;
    let owner = match path.kind() {
        "identifier" | "type_identifier" => path,
        "scoped_identifier" => path.child_by_field_name("name")?,
        _ => return None,
    };
    let owner = owner.utf8_text(source).ok()?;
    if owner == "Self" {
        enclosing_rust_impl_owner(node, source)
    } else {
        Some(owner)
    }
}

/// 参照 1 件 × 変更元 1 件 (候補) の判定結果。
enum CandidateDecision {
    /// 別の所有元・スコープの外・テストの中などと証明できたので caller にしない。
    Exclude,
    /// caller として残す。値は振り分け先。
    Keep(CallerRoute),
}

/// 読み直した参照ファイルの中身 (読めなければ `None`)。
type RustReferenceSource = std::cell::OnceCell<Option<Vec<u8>>>;

/// `finish_file` の間だけ使う、参照ファイル単位の証拠とキャッシュ。
struct RefFileEvidence<'a> {
    filter_disabled: bool,
    /// 変更元ごとに、Cargo の依存関係で参照ファイルから届かないと証明できたか。
    rust_cargo_unreachable: Vec<bool>,
    /// 変更元ごとの Python ソースの実体パス (symlink を解決済み)。
    python_source_paths: &'a [Option<String>],
    /// 変更元 × シンボルごとの [`ImpactCollector::python_function_only`]。
    python_functions: HashMap<(usize, u32), bool>,
    rust_owner_paths: HashMap<u32, Option<PathBuf>>,
    /// 変更元ごとに、参照ファイルが旧 private 宣言のモジュール部分木に入るか。
    /// `None` は証明できないことを表し、`Some(false)` とは区別する。
    rust_private_scope: HashMap<usize, Option<bool>>,
    rust_private_widening_child: HashMap<usize, bool>,
    /// 変更元 × シンボルごとの、可視性だけの拡大から見た参照ファイルの位置。
    /// `None` は証明できないことを表す。
    rust_explicit_widening_scope:
        HashMap<(usize, usize), Option<super::rust_visibility_scope::WideningScope>>,
    /// 変更元 × シンボル × 名前空間ごとの、直接 import が別の所有元を指すかの証明。
    rust_private_import_owners:
        HashMap<(usize, usize, super::rust_path_owner::ImportNamespace), bool>,
    /// 変更元ごとの、参照ファイルが変更元の非公開の関数を名指せない別のクレートにあるか
    /// ([`ImpactCollector::private_function_unreachable`])。
    rust_private_function_unreachable: HashMap<usize, bool>,
    /// 変更元と、定数・型・trait のシンボル (関数は全部まとめて `None`) ごとの、依存でつながらない別の
    /// package の証明 ([`ImpactCollector::separate_package`])。
    rust_separate_package: HashMap<(usize, Option<u32>), Option<ReaderTokens>>,
    /// 参照ファイルのマクロと属性の中の位置。
    rust_reader_sites: std::cell::OnceCell<Option<ReaderSites>>,
    rust_private_constant_unreachable: HashMap<usize, bool>,
    /// 参照ファイルの `define_class!` が objc2 0.6 のものか ([`ImpactCollector::define_class_verified`])。
    rust_define_class: std::cell::OnceCell<bool>,
    outside_parent: HashMap<usize, bool>,
    outside_private_parent: HashMap<(usize, bool), bool>,
    rust_ref_source: RustReferenceSource,
}

/// 参照 1 件について、変更元に依らない事実。
struct EventFacts {
    python_owner: Option<String>,
    base_route_low: bool,
}

/// 除外しなかった候補の振り分けに使う、Rust の private スコープの証拠。
struct ScopeEvidence {
    /// 可視性を広げただけの変更で、旧 private 部分木の中の参照と証明できた。
    visibility_only_informational: bool,
    private_method_candidate: bool,
    /// private メソッドの所有型・部分木を証明できなかった。
    private_method_low: bool,
}

impl<'a> ImpactCollector<'a> {
    /// 行単位の Rust 構文には CRLF / LF 差を許す。バイト位置を写す証明は binding_view に限る。
    fn indexed_rust_source_matches(
        &self,
        view: &super::rust_path_owner::RustPathOwnerProjectProof,
        source: &[u8],
    ) -> bool {
        *self.staged_rust_source_matches.get_or_init(|| {
            crate::engine::bounded_read::read_input_file(&view.root.join(self.path_str))
                .is_some_and(|indexed| super::rust_line_endings::same_text(source, &indexed))
        })
    }

    fn binding_view(
        &self,
        source: &[u8],
    ) -> Option<&'a super::rust_path_owner::RustPathOwnerProjectProof> {
        *self.rust_binding_view.get_or_init(|| {
            if self.rust_path_owner_enabled {
                return Some(self.rust_path_owner_project);
            }
            let view = self.rust_path_owner_project.staged_bindings()?;
            (crate::engine::bounded_read::read_input_file(&view.root.join(self.path_str))?
                .as_slice()
                == source)
                .then_some(view)
        })
    }

    fn owner_source(&self, fc: usize) -> Option<&super::rust_path_owner::PrivateModule> {
        self.rust_owner_sources[fc]
            .get_or_init(|| {
                self.rust_path_owner_project
                    .owner_source(&self.file_contexts[fc])
            })
            .as_deref()
    }

    fn reference_module(&self) -> Option<&super::rust_path_owner::PrivateModule> {
        self.rust_ref_module
            .get_or_init(|| {
                self.rust_path_owner_project
                    .ordinary_private_module(Path::new(self.path_str))
            })
            .as_deref()
    }

    fn same_owner_package(&self, fc: usize) -> bool {
        !self
            .rust_path_owner_project
            .owner_proof_refuted(&self.file_contexts[fc])
            && self.owner_source(fc).is_some_and(|source| {
                Path::new(self.path_str).starts_with(&source.src)
                    && self
                        .reference_module()
                        .is_some_and(|reference| reference.src == source.src)
            })
    }

    /// 参照ファイルが、変更元 `fc` の非公開の関数を名指せない別のクレートにあるか (Issue #472)。
    /// 参照ファイルが変更元と別の package (proc-macro のクレートでない) にあり、参照元から変更元へ
    /// Cargo の path の依存でたどり着けないこと、どのファイルも `#[path]`・`include!` で別のモジュールに
    /// 入らないことを確かめる。参照の名前を参照元のクレートで解決すること (マクロで別のクレートへ
    /// 運ばれないこと) は、参照ごとに [`super::rust_macro_site::macro_site`] で確かめる。参照元が
    /// 変更元に依存すると、変更元の公開の別名 (`pub const CALL: fn(u8) = super::translate; pub use
    /// CALL as translate;`) や `#[macro_export]` のマクロを経て、参照元の `translate(..)` が変更した
    /// 関数に着き得る。
    fn private_function_unreachable(&self, fc: usize) -> bool {
        self.owner_source(fc)
            .zip(self.reference_module())
            .is_some_and(|(source, reference)| {
                reference.src != source.src
                    && source.src.parent().zip(reference.src.parent()).is_some_and(
                        |(owner, referrer)| {
                            // proc-macro のクレートのコードは、使う側のクレートで展開される。
                            self.rust_path_owner_project.is_proc_macro_package(referrer)
                                == Some(false)
                                && self
                                    .rust_path_owner_project
                                    .package_reaches(referrer, owner)
                                    == Some(false)
                        },
                    )
            })
            && self.owner_layout_proved()
            // 木の中の `macro_rules!` は、字句を組み立てて変更元のファイルを参照元のクレートに
            // 取り込み得る (`include!`・`#[path]`・子の `mod`)。木の中に 1 つも無いときだけ除く。
            && self.rust_path_owner_project.macro_free()
            && self
                .rust_path_owner_project
                .owner_derive_proved(&self.file_contexts[fc])
    }

    /// 参照ファイルと変更元 `fc` が、参照元から依存でたどり着けない別々の package でだけコンパイルされるとき
    /// の、参照ファイルのトークンの行き先 (Issue #833・#845)。`name` は変えた定数・型・trait の名前で、関数は
    /// `None` にしてファイルの全部をまとめて確かめる。[`Self::private_function_unreachable`] と違い、
    /// 変更元の package に中身を確かめた `include!` があっても、差分のほかのファイルで関数の本体のマクロの中を
    /// 直していてもよい。代わりに、旧新で `mod`・`use`・属性の並びが同じことを求める (葉モジュールの証明と同じ)。
    fn separate_package(
        &self,
        fc: usize,
        name: Option<&str>,
        evidence: &RustReferenceSource,
    ) -> Option<ReaderTokens> {
        let changed = Path::new(&self.file_contexts[fc].new_path);
        let reader = Path::new(self.path_str);
        let project = self.rust_path_owner_project;
        // 同じ package の参照では、index の写しを作らない。
        if project.enclosing_package(changed)? == project.enclosing_package(reader)? {
            return None;
        }
        project.private_call_project()?;
        let ctx = &self.file_contexts[fc];
        // 影響の分析に現れたファイルの参照は、差分で直したとみなされる (`DiffCallerResolution`)。
        let updated = |file: &Path| {
            self.file_contexts
                .iter()
                .any(|ctx| !ctx.affected.is_empty() && Path::new(&ctx.new_path) == file)
        };
        let declaration = match name {
            None => PrivateDeclaration::Functions {
                names: &ctx.rust_private_root_functions,
                restricted: !ctx
                    .rust_private_root_functions
                    .is_subset(&ctx.rust_private_root_names),
            },
            Some(name) => PrivateDeclaration::Item {
                name,
                item: ctx.rust_private_root_items.get(name)?,
                updated: &updated,
            },
        };
        self.placement_view(evidence)?
            .separate_packages(changed, declaration, reader)
    }

    /// 参照ファイルの配置を確かめる木。直接の staged は作業ツリーの参照を読むので、index と同じ内容の
    /// ファイルに限って index の写しを使う。
    fn placement_view(
        &self,
        evidence: &RustReferenceSource,
    ) -> Option<&'a super::rust_path_owner::RustPathOwnerProjectProof> {
        if self.rust_path_owner_enabled {
            return Some(self.rust_path_owner_project);
        }
        let view = self.rust_path_owner_project.private_call_project()?;
        self.indexed_rust_source_matches(view, self.reference_source(evidence)?)
            .then_some(view)
    }

    /// 参照ファイルの中身。走査を終えた後の判定で要るときに、1 度だけ読み直す。
    fn reference_source<'e>(&self, evidence: &'e RustReferenceSource) -> Option<&'e [u8]> {
        evidence
            .get_or_init(|| {
                crate::engine::bounded_read::read_input_file(
                    &Path::new(self.dir).join(self.path_str),
                )
            })
            .as_deref()
    }

    /// 参照ファイルの `define_class!` が objc2 0.6 のものか: ファイルの裸の `define_class!` が
    /// `objc2` から import した名前だけを指し ([`super::rust_macro_site::define_class_imported`])、
    /// 参照元の package が registry の `objc2` 0.6 に依存し、木のどこにも `macro_rules!
    /// define_class` が無い。
    fn define_class_verified(&self, source: &[u8]) -> bool {
        let Some(reference) = self.reference_module() else {
            return false;
        };
        let Some(package) = reference.src.parent() else {
            return false;
        };
        crate::engine::parser::parse_source(source, LangId::Rust)
            .ok()
            .is_some_and(|tree| {
                !tree.root_node().has_error()
                    && super::rust_macro_site::define_class_imported(tree.root_node(), source)
            })
            && self.rust_path_owner_project.objc2_define_class(package) == Some(true)
    }

    /// 変更元・参照元と差分のほかの Rust ソースを、`#[path]` や `include!` で別のモジュールに
    /// 入れ得ないか。プロジェクト全体の走査を使うので、所有元で参照を除く直前にだけ確かめる。
    fn owner_layout_proved(&self) -> bool {
        *self.rust_ref_unrelocated.get_or_init(|| {
            self.rust_path_owner_project.changed_sources_unrelocated()
                && self
                    .rust_path_owner_project
                    .unrelocated(Path::new(self.path_str))
        })
    }

    /// ファイル走査完了時に呼ぶ。buffered events に対して参照位置ごとの
    /// filter を適用し、呼び出し元を集約する。バッファは clear して
    /// 次ファイルで再利用する。
    ///
    /// 定義の記録 → 参照ファイル単位の証拠の準備 → 参照 × 変更元ごとの判定
    /// (`candidate_decision`) → 振り分け先への集約 (`record_caller`) の順に行う。
    pub(super) fn finish_file(self) {
        let mut collector = self;
        // 参照の走査で借りたソースはもう無い。索引が覚えたソースの場所を忘れる
        // (`RustPathOwnerIndex::forget_verified_source`)。
        if let Some(index) = collector.rust_path_owner.get() {
            index.forget_verified_source();
        }
        collector.def_events.sort_unstable();

        // References: 1 件ずつ参照位置ごとの filter を適用し local_maps へ流す。
        // import 判定と呼び出し元の特定は参照ファイルの走査で済ませてあるため、
        // ここでは flag / ID で判定する。Phase 4: confidence == BareNameOnly + シンボル名が
        // generic (new/update/...) なら local_low_maps へ振り分け、強い impact 信号を汚染しない。
        // バッファは取り出して drain し、ヒープを次のファイルで再利用するため戻す。
        let mut events = std::mem::take(&mut *collector.ref_events);
        let mut evidence = collector.prepare_file_evidence(&events);
        let sym_to_fc = collector.sym_to_fc;
        let mut aliases = std::collections::HashSet::new();
        for e in events.drain(..) {
            let fc_ixs = &sym_to_fc[e.sym_ix as usize];
            if fc_ixs.is_empty() {
                continue;
            }
            let facts = collector.event_facts(&e, evidence.filter_disabled);
            for &fc_ix_raw in fc_ixs {
                let fc_ix = fc_ix_raw as usize;
                if let CandidateDecision::Keep(route) =
                    collector.candidate_decision(&e, &facts, fc_ix, &mut evidence)
                {
                    collector.record_caller(
                        e.sym_ix,
                        e.line as usize,
                        e.caller_name_id,
                        fc_ix,
                        route,
                    );
                    if e.alias_owner.is_some() && collector.ref_lang.is_some_and(lang_is_ts_family)
                    {
                        aliases.insert((fc_ix, e.sym_ix));
                    }
                }
            }
        }
        if !aliases.is_empty() {
            let mut reads = collector
                .ts_barrels
                .ts_alias_references
                .lock()
                .expect("TS aliases");
            reads.extend(aliases.into_iter().map(|(fc, sym)| {
                (
                    collector.file_contexts[fc].new_path.clone(),
                    collector.all_symbol_names[sym as usize].clone(),
                )
            }));
        }
        *collector.ref_events = events;
        collector.def_events.clear();

        // ref_hit のクリア（次ファイル向け）
        for v in collector.ref_hit.iter_mut() {
            *v = false;
        }
    }

    /// 参照ファイル単位で 1 回だけ求める証拠と、候補の判定で共有するキャッシュを用意する。
    fn prepare_file_evidence(&self, events: &[RefEventMini]) -> RefFileEvidence<'a> {
        let filter_disabled = confidence_filter_disabled();
        let rust_cargo_unreachable = if self.ref_lang == Some(LangId::Rust) && !events.is_empty() {
            self.file_contexts
                .iter()
                .map(|context| {
                    context.lang_id == LangId::Rust
                        && self
                            .rust_cargo_reachability
                            .proves_unreachable(self.path_str, &context.new_path)
                        && self.rust_path_owner_project.layout_cargo_settings_known()
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        // symlink 経由の同一ファイルを別の所有元と判定しない。変更元ごとに1回だけ解決する。
        let python_import_cache = self.python_import_cache;
        let python_source_paths = if events
            .iter()
            .any(|event| event.python_import_owner_id != u32::MAX)
        {
            python_import_cache
                .source_paths
                .get_or_init(|| {
                    self.file_contexts
                        .iter()
                        .map(|context| {
                            (context.lang_id == LangId::Python
                                && !camino::Utf8Path::new(&context.new_path)
                                    .extension()
                                    .is_some_and(|extension| extension.eq_ignore_ascii_case("pyi")))
                            .then(|| {
                                std::path::Path::new(self.dir)
                                    .join(&context.new_path)
                                    .canonicalize()
                                    .ok()
                                    .and_then(|path| {
                                        path.to_str()
                                            .map(crate::git_support::normalize_workspace_separators)
                                    })
                            })
                            .flatten()
                        })
                        .collect()
                })
                .as_slice()
        } else {
            &[]
        };
        RefFileEvidence {
            filter_disabled,
            rust_cargo_unreachable,
            python_source_paths,
            python_functions: HashMap::new(),
            rust_owner_paths: HashMap::new(),
            rust_private_scope: HashMap::new(),
            rust_private_widening_child: HashMap::new(),
            rust_explicit_widening_scope: HashMap::new(),
            rust_private_import_owners: HashMap::new(),
            rust_private_function_unreachable: HashMap::new(),
            rust_separate_package: HashMap::new(),
            rust_reader_sites: std::cell::OnceCell::new(),
            rust_private_constant_unreachable: HashMap::new(),
            rust_define_class: std::cell::OnceCell::new(),
            outside_parent: Default::default(),
            outside_private_parent: Default::default(),
            rust_ref_source: std::cell::OnceCell::new(),
        }
    }

    /// 変更元 `fc_ix` の、参照 `e` と同じ名前の宣言が method なら、親型の名前がこのファイルに出るか。
    /// method でないか、親型が 1 つに決まらなければ `None`。
    fn parent_type_in_this_file(&self, e: &RefEventMini, fc_ix: usize) -> Option<bool> {
        let parent = *self.method_parents[fc_ix].get(&e.sym_ix)?;
        Some(self.ref_hit.get(parent).copied().unwrap_or(false))
    }

    /// 参照 1 件について、変更元に依らない事実を求める。
    fn event_facts(&self, e: &RefEventMini, filter_disabled: bool) -> EventFacts {
        let python_owner = (e.python_import_owner_id != u32::MAX).then(|| {
            self.pool
                .lock()
                .expect("string pool mutex poisoned")
                .get(e.python_import_owner_id)
                .to_owned()
        });
        let base_route_low = !filter_disabled && is_low_confidence_caller(e, self.all_symbol_names);
        EventFacts {
            python_owner,
            base_route_low,
        }
    }

    /// 参照 `e` を変更元 `fc_ix` の caller にするか、するならどこへ振り分けるかを決める。
    ///
    /// 除外の証拠を所有元 → private スコープ → 参照位置の順に確かめ、残った候補だけ振り分け先を
    /// 決める。除外には confidence filter を無効にしても効くものと止まるものが混在するので、
    /// 各証拠の中の `filter_disabled` の条件は個別に保つ。
    fn candidate_decision(
        &mut self,
        e: &RefEventMini,
        facts: &EventFacts,
        fc_ix: usize,
        evidence: &mut RefFileEvidence<'a>,
    ) -> CandidateDecision {
        if e.alias_owner.is_some_and(|owner| owner as usize != fc_ix)
            || !evidence.filter_disabled
                && e.rust_private_call_target == PrivateCall::Unchanged(fc_ix as u32)
            || self.excluded_by_owner_evidence(e, facts, fc_ix, evidence)
        {
            return CandidateDecision::Exclude;
        }
        let Some(scope) = self.private_scope_evidence(e, fc_ix, evidence) else {
            return CandidateDecision::Exclude;
        };
        if self.excluded_by_reference_site(e, fc_ix, scope.private_method_candidate) {
            return CandidateDecision::Exclude;
        }
        let route = self.route(e, facts, fc_ix, &scope, evidence.filter_disabled);
        let name = &self.all_symbol_names[e.sym_ix as usize];
        let at = tree_sitter::Point::new(e.line as usize, e.column as usize);
        let extended = self.file_contexts[fc_ix].reach.extended();
        if route == CallerRoute::Normal
            && !evidence.filter_disabled
            && self.optional_sites.is_unaffected(extended, name, at)
        {
            return CandidateDecision::Keep(CallerRoute::Unaffected);
        }
        CandidateDecision::Keep(route)
    }

    /// 参照が別の所有元を指すと証明できたか (Python の import 先、Rust の値束縛・
    /// receiver member・std 起点・所有元のパス・Cargo の到達性)。
    fn excluded_by_owner_evidence(
        &self,
        e: &RefEventMini,
        facts: &EventFacts,
        fc_ix: usize,
        evidence: &mut RefFileEvidence<'a>,
    ) -> bool {
        let file_contexts = self.file_contexts;
        let ctx = &file_contexts[fc_ix];
        let all_symbol_names = self.all_symbol_names;
        let name = &all_symbol_names[e.sym_ix as usize];
        let filter_disabled = evidence.filter_disabled;
        if !filter_disabled
            && e.rust_impl_trait_name
            && ctx
                .rust_private_root_items
                .get(name)
                .is_some_and(|item| item.plain_type_alias)
        {
            return true;
        }
        if ctx.lang_id == LangId::Python && e.python_non_method_site {
            return true;
        }
        if e.python_own_name && self.changes_python_function_only(ctx, fc_ix, e.sym_ix, evidence) {
            return true;
        }
        if ctx.lang_id == LangId::Rust
            && !filter_disabled
            && e.rust_local_owner
            && !filters::is_same_source_file(self.path_str, &ctx.new_path)
        {
            return true;
        }
        if e.python_attribute_write && ctx.python_modified_direct_function_names.contains(name) {
            return true;
        }
        if let Some(owner) = facts.python_owner.as_deref()
            && let Some(Some(source_path)) = evidence.python_source_paths.get(fc_ix)
            && owner != source_path
            && (owner != super::python_imports::EXTERNAL_VALUE
                || self.changes_python_function_only(ctx, fc_ix, e.sym_ix, evidence))
        {
            return true;
        }
        if (e.rust_value_binding
            || e.rust_independent_pointer
            || !filter_disabled
                && e.rust_nonterminal_path
                && !ctx.rust_free_function_names.contains(name)
            || e.rust_collection_value && ctx.rust_receiverless_associated_names.contains(name))
            && rust_function_only(ctx, name)
        {
            return true;
        }
        if e.rust_module_scope_site
            && !ctx.rust_explicit_widenings.contains_key(name)
            && ctx.rust_super_functions.contains(name)
            && ctx.rust_free_function_names.contains(name)
            && *evidence.outside_parent.entry(fc_ix).or_insert_with(|| {
                self.rust_binding_view
                    .get()
                    .copied()
                    .flatten()
                    .is_some_and(|view| {
                        view.outside_parent(Path::new(&ctx.new_path), Path::new(self.path_str))
                    })
            })
        {
            return true;
        }
        if !filter_disabled
            && (e.rust_module_scope_site
                || e.rust_name_site == super::rust_macro_site::MacroSite::Unknown)
            && e.rust_name_site != super::rust_macro_site::MacroSite::RuleBody
            && ctx.rust_crate_functions.contains(name)
            && ctx.rust_free_function_names.contains(name)
            && *evidence
                .outside_private_parent
                .entry((fc_ix, e.rust_module_scope_site))
                .or_insert_with(|| {
                    self.rust_binding_view
                        .get()
                        .copied()
                        .flatten()
                        .is_some_and(|view| {
                            view.outside_private_parent(
                                Path::new(&ctx.new_path),
                                Path::new(self.path_str),
                                e.rust_module_scope_site,
                            )
                        })
                })
        {
            return true;
        }
        if e.rust_receiver_member && ctx.rust_free_function_names.contains(name) {
            return true;
        }
        if e.rust_plain_dot_call && ctx.rust_receiverless_associated_names.contains(name) {
            return true;
        }
        if e.rust_std_origin && ctx.lang_id == LangId::Rust {
            return true;
        }
        // 同じクレート内で、呼び出し先が変更した inherent メソッドの所有型から外れる。
        if e.rust_call_owner_id != u32::MAX
            && ctx.lang_id == LangId::Rust
            && !filter_disabled
            && let Some(owners) = ctx.rust_inherent_method_owners.get(name)
        {
            let other_owner = {
                let pool = self.pool.lock().expect("string pool mutex poisoned");
                let qualifier = pool.get(e.rust_call_owner_id);
                !owners.iter().any(|owner| owner == qualifier)
            };
            if other_owner
                && self.same_owner_package(fc_ix)
                && self.owner_layout_proved()
                && self.rust_path_owner_project.owner_derive_proved(ctx)
            {
                return true;
            }
        }
        if ctx.lang_id == LangId::Rust
            && !filter_disabled
            && ctx.rust_free_function_names.contains(name)
            && (e.rust_non_function_path
                || (e.rust_registry_qualified_call
                    && ctx.rust_private_root_names.contains(name)
                    && !filters::is_same_source_file(self.path_str, &ctx.new_path)))
        {
            return true;
        }
        if e.rust_owner_path_id != u32::MAX
            && ctx.lang_id == LangId::Rust
            && !filter_disabled
            && (e.rust_owner_is_free_function == ctx.rust_free_function_names.contains(name))
        {
            let owner = evidence
                .rust_owner_paths
                .entry(e.rust_owner_path_id)
                .or_insert_with(|| {
                    let owner = {
                        let pool = self.pool.lock().expect("string pool mutex poisoned");
                        pool.get(e.rust_owner_path_id).to_owned()
                    };
                    Path::new(self.dir).join(owner).canonicalize().ok()
                });
            if let (Some(owner), Some(Some(source))) =
                (owner.as_ref(), self.rust_source_paths.get(fc_ix))
                && owner != source
            {
                return true;
            }
        }
        evidence.rust_cargo_unreachable.get(fc_ix) == Some(&true)
    }

    /// [`Self::python_function_only`] を、変更元とシンボルごとに 1 回だけ求める。
    fn changes_python_function_only(
        &self,
        context: &FileContext,
        fc_ix: usize,
        sym_ix: u32,
        evidence: &mut RefFileEvidence<'a>,
    ) -> bool {
        *evidence
            .python_functions
            .entry((fc_ix, sym_ix))
            .or_insert_with(|| {
                self.python_function_only(context, &self.all_symbol_names[sym_ix as usize])
            })
    }

    /// Python の変更元で、`name` の変更がモジュール直下の関数だけか。
    ///
    /// クラスの変数の変更は affected に出ないので、旧新とも同名の束縛がその関数だけか、差分がクラスに
    /// 触れていないことを求める。型スタブは、宣言した関数を実装のファイルが自分の変数として読むので除く。
    fn python_function_only(&self, context: &FileContext, name: &str) -> bool {
        let path = &context.new_path;
        let is_stub = camino::Utf8Path::new(path)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("pyi"));
        let changes_only_functions = || {
            context
                .affected
                .iter()
                .filter(|symbol| symbol.name == name)
                .all(|symbol| {
                    symbol.kind == "function"
                        && symbol.change_type == "modified"
                        && symbol.qualified_name.is_none()
                })
        };
        !is_stub
            && (context.python_modified_direct_function_names.contains(name)
                || context.python_modified_module_function_names.contains(name)
                    && changes_only_functions()
                    && !self
                        .python_import_cache
                        .edits_class(self.dir, path, &context.hunks))
    }

    /// Rust の private 宣言のスコープの証拠。参照が旧 private 部分木の外・葉モジュールの外・
    /// 別の所有元の import などと証明できたら `None` (除外)。残すなら振り分けに使う証拠を返す。
    fn private_scope_evidence(
        &self,
        e: &RefEventMini,
        fc_ix: usize,
        evidence: &mut RefFileEvidence<'a>,
    ) -> Option<ScopeEvidence> {
        let file_contexts = self.file_contexts;
        let ctx = &file_contexts[fc_ix];
        let all_symbol_names = self.all_symbol_names;
        let sym_ix_usize = e.sym_ix as usize;
        let name = &all_symbol_names[sym_ix_usize];
        let filter_disabled = evidence.filter_disabled;
        let source_path = &ctx.new_path;
        if e.rust_private_type_site
            && !filter_disabled
            && ctx.rust_private_types.contains(name)
            && source_path != self.path_str
            && self
                .owner_source(fc_ix)
                .zip(self.reference_module())
                .is_some_and(|(source, reference)| {
                    reference.src != source.src || !reference.path.starts_with(&source.path)
                })
            && self.owner_layout_proved()
            && self.rust_path_owner_project.owner_derive_proved(ctx)
        {
            return None;
        }
        let visibility_only_widening = ctx.lang_id == LangId::Rust
            && !filter_disabled
            && !filters::is_same_source_file(self.path_str, source_path)
            && ctx.rust_private_widening_names.contains(name)
            && self
                .rust_path_owner_project
                .allows_private_widening_paths(name);
        let private_visibility_informational = if visibility_only_widening {
            let old_scope = *evidence
                .rust_private_scope
                .entry(fc_ix)
                .or_insert_with(|| self.private_subtree_contains(source_path));
            if old_scope == Some(false) {
                return None;
            }
            old_scope == Some(true)
        } else {
            false
        };
        // private から pub(crate) / pub への拡大の証明 (`visibility_only_widening`) が条件と
        // ゲートをすべて満たすときは、その結果だけを使う。満たさないときに、可視性だけの
        // 拡大の証明で参照ファイルの位置を分類する。
        let explicit_scope = if ctx.lang_id == LangId::Rust
            && !filter_disabled
            && !visibility_only_widening
            && !filters::is_same_source_file(self.path_str, source_path)
        {
            ctx.rust_explicit_widenings.get(name).and_then(|proof| {
                *evidence
                    .rust_explicit_widening_scope
                    .entry((fc_ix, sym_ix_usize))
                    .or_insert_with(|| {
                        self.rust_path_owner_project.explicit_widening_scope(
                            source_path,
                            self.path_str,
                            name,
                            proof,
                        )
                    })
            })
        } else {
            None
        };
        // 新しい範囲の外の参照は、変更の前も後もこの宣言を指せない。
        if explicit_scope == Some(super::rust_visibility_scope::WideningScope::OutsideNew) {
            return None;
        }
        let explicit_visibility_informational =
            explicit_scope == Some(super::rust_visibility_scope::WideningScope::InsideOld);
        let parent_glob_visibility_informational = ctx.lang_id == LangId::Rust
            && !filter_disabled
            && ctx.rust_private_widening_names.contains(name)
            && *evidence
                .rust_private_widening_child
                .entry(fc_ix)
                .or_insert_with(|| {
                    self.rust_path_owner_project
                        .private_widening_direct_child(source_path, self.path_str)
                });
        let visibility_only_informational = private_visibility_informational
            || explicit_visibility_informational
            || parent_glob_visibility_informational;
        if !filter_disabled
            && e.rust_name_site == super::rust_macro_site::MacroSite::RuleMacroName
            && ctx.rust_private_root_functions.contains(name)
        {
            return None;
        }
        if ctx.lang_id == LangId::Rust
            && !filter_disabled
            && !filters::is_same_source_file(self.path_str, source_path)
            && ctx.rust_private_root_functions.contains(name)
            && *evidence
                .rust_private_function_unreachable
                .entry(fc_ix)
                .or_insert_with(|| self.private_function_unreachable(fc_ix))
            && (e.rust_name_site == super::rust_macro_site::MacroSite::Plain
                || (e.rust_name_site == super::rust_macro_site::MacroSite::DefineClassBody
                    && self.in_define_class_body(evidence)))
        {
            return None;
        }
        let private_item = ctx.rust_private_root_items.contains_key(name);
        if ctx.lang_id == LangId::Rust
            && !filter_disabled
            && !filters::is_same_source_file(self.path_str, source_path)
            && (private_item || ctx.rust_private_root_functions.contains(name))
            && let Some(tokens) = *evidence
                .rust_separate_package
                .entry((fc_ix, private_item.then_some(e.sym_ix)))
                .or_insert_with(|| {
                    let name = private_item.then_some(name.as_str());
                    self.separate_package(fc_ix, name, &evidence.rust_ref_source)
                })
            && self.misses_changed_declaration(e, private_item, tokens, evidence)
        {
            return None;
        }
        if ctx.lang_id == LangId::Rust
            && !filter_disabled
            && !filters::is_same_source_file(self.path_str, source_path)
            && ctx.rust_private_root_names.contains(name)
            && !(e.rust_name_site == super::rust_macro_site::MacroSite::RuleBody
                && ctx.rust_private_root_functions.contains(name))
        {
            if self
                .rust_path_owner_project
                .private_source_is_leaf(source_path)
            {
                return None;
            }
            if e.rust_name_site == super::rust_macro_site::MacroSite::Unknown
                && ctx.rust_private_root_functions.contains(name)
                && ctx.rust_free_function_names.contains(name)
                && self.independent_test_method(e, ctx, evidence)
            {
                return None;
            }
            let outside_subtree = evidence
                .rust_private_scope
                .entry(fc_ix)
                .or_insert_with(|| self.private_subtree_contains(source_path))
                == &Some(false);
            if outside_subtree {
                return None;
            }
            if self.rust_path_owner_enabled
                && ctx.rust_value_only_constants.contains_key(name)
                && *evidence
                    .rust_private_constant_unreachable
                    .entry(fc_ix)
                    .or_insert_with(|| {
                        self.rust_path_owner_project
                            .independent_binary(Path::new(source_path), Path::new(self.path_str))
                            .is_some()
                    })
            {
                return None;
            }
            let rust_ref_source = &evidence.rust_ref_source;
            let other_import = (e.rust_import_binding_safe || e.rust_direct_import_site)
                && *evidence
                    .rust_private_import_owners
                    .entry((fc_ix, sym_ix_usize, e.rust_import_namespace))
                    .or_insert_with(|| {
                        self.rust_path_owner.get().is_some_and(|index| {
                            rust_ref_source
                                .get_or_init(|| {
                                    crate::engine::bounded_read::read_input_file(
                                        &Path::new(self.dir).join(self.path_str),
                                    )
                                })
                                .as_ref()
                                .is_some_and(|source| {
                                    index.imports_other_private_owner(
                                        Path::new(self.dir),
                                        source_path,
                                        self.path_str,
                                        source,
                                        name,
                                        e.rust_import_namespace,
                                        self.rust_path_owner_project,
                                    )
                                })
                        })
                    });
            if other_import {
                return None;
            }
        }
        let private_method_candidate = ctx.lang_id == LangId::Rust
            && !filter_disabled
            && ctx.rust_private_method_owners.contains_key(name);
        if private_method_candidate && (!e.rust_method_syntax || e.is_import) {
            return None;
        }
        let private_method_owner_mismatch = private_method_candidate
            && e.rust_explicit_method_owner_id != u32::MAX
            && ctx
                .rust_private_method_owners
                .get(name)
                .is_some_and(|owner| {
                    let pool = self.pool.lock().expect("string pool mutex poisoned");
                    !owner
                        .names
                        .iter()
                        .any(|ty| ty == pool.get(e.rust_explicit_method_owner_id))
                });
        let private_method_unanchored = private_method_candidate
            && !e.rust_attribute_call
            && self.parent_type_in_this_file(e, fc_ix) == Some(false)
            && e.rust_explicit_method_owner_id == u32::MAX;
        let mut private_method_scope_uncertain = false;
        if private_method_candidate && !filters::is_same_source_file(self.path_str, source_path) {
            if self
                .rust_path_owner_project
                .private_source_is_leaf(source_path)
            {
                return None;
            }
            let subtree = *evidence
                .rust_private_scope
                .entry(fc_ix)
                .or_insert_with(|| self.private_subtree_contains(source_path));
            if subtree == Some(false) {
                return None;
            }
            private_method_scope_uncertain = subtree.is_none();
        }
        Some(ScopeEvidence {
            visibility_only_informational,
            private_method_candidate,
            private_method_low: private_method_scope_uncertain
                || private_method_owner_mismatch
                || private_method_unanchored,
        })
    }

    /// 生成物の取り込みで木全体の配置が分からなくても、別の package の独立した結合テストで
    /// 標準マクロの引数のメソッド呼び出しと確かめられれば、非公開の自由関数は指さない。
    fn independent_test_method(
        &self,
        e: &RefEventMini,
        ctx: &FileContext,
        evidence: &RefFileEvidence<'a>,
    ) -> bool {
        let prove = || {
            let path = Path::new(self.path_str);
            if path.parent()?.file_name()? != "tests" {
                return None;
            }
            let readers = ctx.rust_free_function_diff.as_ref()?;
            let project = self.rust_path_owner_project.private_call_project()?;
            let source = self.reference_source(&evidence.rust_ref_source)?;
            if !self.rust_path_owner_enabled && !self.indexed_rust_source_matches(project, source) {
                return None;
            }
            let sites = evidence
                .rust_reader_sites
                .get_or_init(|| ReaderSites::parse(source))
                .as_ref()?;
            let at = tree_sitter::Point::new(e.line as usize, e.column as usize);
            let member = sites.test_method_site(source, at, path, project)?;
            let owner = project.enclosing_package(Path::new(&ctx.new_path))?;
            let reader = project.enclosing_package(path)?;
            Some(
                is_rust_receiver_member(member)
                    && rust_member_is_called(member)
                    && owner != reader
                    && !project.is_proc_macro_package(reader)?
                    && !project.package_reaches(reader, owner)?
                    && readers.allows_test_method(&project.root, self.path_str),
            )
        };
        prove() == Some(true)
    }

    /// 参照ファイルの `define_class!` を 1 度だけ確かめる ([`Self::define_class_verified`])。
    fn in_define_class_body(&self, evidence: &RefFileEvidence<'a>) -> bool {
        *evidence.rust_define_class.get_or_init(|| {
            self.reference_source(&evidence.rust_ref_source)
                .is_some_and(|source| self.define_class_verified(source))
        })
    }

    /// 変更した宣言を名指せない package の参照が、マクロや属性を通しても変更した宣言に着かないと言えるか。
    ///
    /// 関数の側は、objc2 の `define_class!` のメソッドの本体と、標準のマクロの引数だけを数える (知らないマクロの
    /// 引数は残す)。トークンが名指せるクレートに入り得るなら、同じ名前の別のマクロが運び得るので、標準の
    /// マクロであることも確かめる。定数・型・trait の側は、外部の derive を付けた型のフィールドのように、
    /// 知らないマクロや属性に渡る位置に普通に現れる。トークンが名指せるクレートに入らなければ、それらが何に
    /// 展開しても着かないので、位置を問わない。
    fn misses_changed_declaration(
        &self,
        e: &RefEventMini,
        private_item: bool,
        tokens: ReaderTokens,
        evidence: &RefFileEvidence<'a>,
    ) -> bool {
        use super::rust_macro_site::MacroSite;
        let position = tree_sitter::Point::new(e.line as usize, e.column as usize);
        let at_site = |holds: &dyn Fn(&ReaderSites, &[u8]) -> bool| {
            self.reference_source(&evidence.rust_ref_source)
                .is_some_and(|source| {
                    evidence
                        .rust_reader_sites
                        .get_or_init(|| ReaderSites::parse(source))
                        .as_ref()
                        .is_some_and(|sites| holds(sites, source))
                })
        };
        let view = || self.placement_view(&evidence.rust_ref_source);
        if private_item {
            return tokens == ReaderTokens::Stay
                || at_site(&|sites, source| {
                    view().is_some_and(|view| sites.in_place(source, position, self.path_str, view))
                });
        }
        match e.rust_name_site {
            MacroSite::Plain => true,
            MacroSite::DefineClassBody => self.in_define_class_body(evidence),
            MacroSite::Unknown => at_site(&|sites, source| match tokens {
                ReaderTokens::Stay => sites.named(source, position),
                ReaderTokens::MayTravel => {
                    view().is_some_and(|view| sites.proved(source, position, self.path_str, view))
                }
            }),
            MacroSite::RuleBody | MacroSite::RuleMacroName => false,
        }
    }

    /// 参照ファイルが変更元の旧 private 宣言のモジュール部分木に入るか (`None` は証明できない)。
    fn private_subtree_contains(&self, source_path: &str) -> Option<bool> {
        self.rust_path_owner.get().and_then(|index| {
            index.private_subtree_contains(
                Path::new(self.dir),
                source_path,
                self.path_str,
                self.rust_path_owner_project,
            )
        })
    }

    /// 参照の位置から caller にならないと分かるか (変更元と同じファイル、言語の系統が違う、
    /// 親型の参照がこのファイルに無い、テストの中)。
    fn excluded_by_reference_site(
        &self,
        e: &RefEventMini,
        fc_ix: usize,
        private_method_candidate: bool,
    ) -> bool {
        let file_contexts = self.file_contexts;
        let ctx = &file_contexts[fc_ix];
        let source_lang_group = lang_compat_group(ctx.lang_id);
        if filters::is_same_source_file(self.path_str, &ctx.new_path) {
            return true;
        }
        if let Some(ref_lang) = self.ref_lang
            && lang_compat_group(ref_lang) != source_lang_group
        {
            return true;
        }
        if ctx.lang_id == LangId::Java
            && self.java_types.excludes(
                &self.java_sites,
                fc_ix,
                &self.all_symbol_names[e.sym_ix as usize],
                (e.line, e.column),
            )
        {
            return true;
        }
        let name = &self.all_symbol_names[e.sym_ix as usize];
        let at = tree_sitter::Point::new(e.line as usize, e.column as usize);
        if ctx
            .reach
            .excludes_go_name(name, self.path_str, self.go_file.as_ref(), at)
            || e.alias_owner.is_none() && self.is_own_name(ctx, name, at)
            || self.is_hidden(ctx, name)
            || ctx.reach.is_c_static(name)
                && !self.c_includes.may_share_unit(&ctx.new_path, self.path_str)
        {
            return true;
        }
        // C++ は auto・factory・型別名で所有型の名前を書かずに呼べる。
        let lacks_owner = ctx.lang_id != LangId::Python
            && ctx.lang_id != LangId::Cpp
            && self.parent_type_in_this_file(e, fc_ix) == Some(false)
            && !private_method_candidate
            && !e.rust_attribute_call;
        // 公開 API でない宣言の所有型は `Reach` が持つ。同じ名前の公開の宣言も変えていれば、どちらの所有型も
        // 無いときだけ外す。
        let lacks_owner = ctx.reach.non_public(name).map_or(lacks_owner, |names| {
            (lacks_owner || !names.also_public) && names.lacks_owner(|owner| self.mentions(owner))
        });
        if lacks_owner {
            return true;
        }
        self.test_regions
            .get_or_init(|| TestRegions::read(self.source_path_str))
            .contains(tree_sitter::Point::new(e.line as usize, e.column as usize))
    }

    /// 変えた宣言 `name` が Swift の別のモジュールにあり、参照ファイルから見えないか。
    fn is_hidden(&self, ctx: &FileContext, name: &str) -> bool {
        !self.sees_internals
            && ctx
                .reach
                .is_hidden_from(name, self.path_str, self.swift_targets)
    }

    /// `at` の `name` が、変えた関数ではなく、参照ファイル自身の変数・メンバー・関数を指すか。
    fn is_own_name(&self, ctx: &FileContext, name: &str, at: tree_sitter::Point) -> bool {
        if let Some(owner) = ctx.reach.python_methods.get(name)
            && let Some(local) = self.python_self_calls.get(&at)
        {
            return owner != local.as_ref();
        }
        // Kotlin は、Java の `isReady()` を `row.isReady` と読む。
        let is_java_property = ctx.lang_id == LangId::Java
            && self.ref_lang == Some(LangId::Kotlin)
            && name.starts_with("is");
        !is_java_property
            && ctx
                .reach
                .function(name)
                .is_some_and(|function| self.own_bindings.excludes(function, at))
    }

    /// 参照ファイルに名前 `name` が現れたか (`name` は検索する名前に限る)。
    fn mentions(&self, name: &str) -> bool {
        self.changed_names
            .get(name)
            .is_some_and(|&index| self.ref_hit[index])
    }

    /// 除外しなかった候補の振り分け先。外側の優先順位 (可視性拡大の informational →
    /// private メソッドの Low) を先に見て、残りを `RouteDecisionContext::decide`
    /// (informational → Low → 不変メンバーの informational → Normal) に任せる。
    fn route(
        &mut self,
        e: &RefEventMini,
        facts: &EventFacts,
        fc_ix: usize,
        scope: &ScopeEvidence,
        filter_disabled: bool,
    ) -> CallerRoute {
        let file_contexts = self.file_contexts;
        let ctx = &file_contexts[fc_ix];
        let all_symbol_names = self.all_symbol_names;
        let sym_key_canonical = &all_symbol_names[e.sym_ix as usize];
        // pool の lock 中には比較だけを行い、import 解析前に解放する。
        let unchanged_object = ctx
            .object_member_changes
            .get(sym_key_canonical)
            .filter(|change| {
                e.member_path_id != u32::MAX && {
                    let pool = self.pool.lock().expect("string pool mutex poisoned");
                    change.read_is_unchanged(pool.get(e.member_path_id))
                }
            });
        let member_unchanged = (unchanged_object.is_some() && e.member_owner == fc_ix as u32)
            || self
                .jsx_shapes
                .get(e.jsx_shape_id as usize)
                .is_some_and(|shape| {
                    ctx.jsx_prop_changes
                        .get(sym_key_canonical)
                        .is_some_and(|change| change.is_omitted_by(shape))
                });
        if scope.visibility_only_informational || e.ts_rebound_const_owner == fc_ix as u32 {
            CallerRoute::Informational
        } else if scope.private_method_low
            && e.rust_private_call_target != PrivateCall::Changed(fc_ix as u32)
        {
            CallerRoute::Low
        } else {
            let bound_call = e.rust_private_call_target == PrivateCall::Changed(fc_ix as u32);
            let has_parent_type = self.parent_type_in_this_file(e, fc_ix).is_some();
            let mut route = RouteDecisionContext {
                filter_disabled,
                js_signature_sites_trusted: self.new_side_is_worktree,
                ref_lang: self.ref_lang,
                dir: self.dir,
                path_str: self.path_str,
                import_facts_cache: &mut *self.import_facts_cache,
                reexport_moves: self.reexport_moves,
                ts_barrels: self.import_modules,
                js_reached: &self.js_reached,
                js_members: &self.js_members,
                rust_readers: ReaderAccess {
                    verdict: &self.rust_reader_verdict,
                    staged: (!self.rust_path_owner_enabled).then_some(self.rust_path_owner_project),
                },
            }
            .decide(
                e,
                ctx,
                sym_key_canonical,
                has_parent_type || bound_call,
                facts.base_route_low && !bound_call,
                member_unchanged,
            );
            if route == CallerRoute::Low
                && e.member_path_id != u32::MAX
                && ctx.object_member_changes.contains_key(sym_key_canonical)
                && self.import_modules.may_import_object(
                    self.path_str,
                    sym_key_canonical,
                    &ctx.new_path,
                )
            {
                route = if member_unchanged {
                    CallerRoute::Informational
                } else {
                    CallerRoute::Normal
                };
            }
            if route == CallerRoute::Normal
                && let Some(change) = unchanged_object
                && e.member_owner != fc_ix as u32
            {
                change
                    .unproved_read
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
            if route == CallerRoute::Normal
                && !bound_call
                && !e.rust_attribute_call
                && ctx
                    .rust_private_method_owners
                    .contains_key(sym_key_canonical)
                && self.def_events.binary_search(&e.sym_ix).is_ok()
            {
                CallerRoute::Low
            } else {
                route
            }
        }
    }

    /// 残した候補を振り分け先の map へ足す。同じ行では最初の caller 名を保ち、
    /// 同じ (シンボル, 表示名) の組は 1 回だけ足す。
    fn record_caller(
        &mut self,
        ix_u32: u32,
        line: usize,
        caller_id: u32,
        fc_ix: usize,
        route: CallerRoute,
    ) {
        let file_contexts = self.file_contexts;
        let ctx = &file_contexts[fc_ix];
        let all_symbol_names = self.all_symbol_names;
        let sym_key_canonical = &all_symbol_names[ix_u32 as usize];
        // 事前 index (ci_key→元名) で O(1) 参照。per-ref の線形 find + ci_key String 割当を排除。
        let affected_sym_name = ctx
            .affected_name_by_cikey
            .get(sym_key_canonical.as_str())
            .cloned()
            .unwrap_or_else(|| sym_key_canonical.clone());

        let (path_id, sym_name_id, caller_name_id) = {
            let mut p = self.pool.lock().expect("string pool mutex poisoned");
            let caller = if caller_id == u32::MAX {
                p.intern(sym_key_canonical)
            } else {
                caller_id
            };
            (
                p.intern(self.path_str),
                p.intern(&affected_sym_name),
                caller,
            )
        };

        let key = (path_id, line);
        let target_map = match route {
            CallerRoute::Normal => &mut self.local_maps[fc_ix],
            CallerRoute::Low => &mut self.local_low_maps[fc_ix],
            CallerRoute::Informational => &mut self.local_informational_maps[fc_ix],
            CallerRoute::Unaffected => &mut self.local_unaffected_maps[fc_ix],
        };
        let entry = target_map
            .entry(key)
            .or_insert_with(|| (caller_name_id, SymEntries::new()));
        if !entry.1.iter().any(|(existing_ix, existing_name_id)| {
            *existing_ix == ix_u32 && *existing_name_id == sym_name_id
        }) {
            entry.1.push((ix_u32, sym_name_id));
        }
    }

    /// visit に失敗したファイルでも buffer だけは空にして次ファイルに備える。
    pub(super) fn reset_buffers(self) {
        self.ref_events.clear();
        self.def_events.clear();
        for v in self.ref_hit.iter_mut() {
            *v = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::impact::{AffectedSymbol, SignatureChange};

    fn ev(sym_ix: u32, confidence: u8) -> RefEventMini {
        RefEventMini {
            js_signature_site: JsSignatureSite::Unknown,
            sym_ix,
            line: 0,
            column: 0,
            caller_name_id: 0,
            is_import: false,
            rust_alias_import_used: false,
            confidence,
            local_shadow_hint: false,
            ts_import_binding_use: false,
            ts_rebound_const_owner: u32::MAX,
            alias_owner: None,
            ref_in_macro: false,
            rust_macro_evidence: RustEvidence::None,
            rust_not_function_site: false,
            rust_compiler_site: false,
            rust_macro_callee: false,
            rust_receiver_member: false,
            rust_plain_dot_call: false,
            rust_attribute_call: false,
            rust_method_syntax: false,
            rust_explicit_method_owner_id: u32::MAX,
            rust_private_call_target: PrivateCall::Unknown,
            rust_call_owner_id: u32::MAX,
            rust_private_type_site: false,
            rust_impl_trait_name: false,
            rust_name_site: super::super::rust_macro_site::MacroSite::Plain,
            rust_module_scope_site: false,
            rust_std_origin: false,
            fn_value_ref: false,
            member_path_id: u32::MAX,
            member_owner: u32::MAX,
            jsx_shape_id: u32::MAX,
            unproven_module_ref: false,
            rust_independent_pointer: false,
            rust_value_binding: false,
            rust_collection_value: false,
            python_import_owner_id: u32::MAX,
            python_attribute_write: false,
            python_non_method_site: false,
            python_own_name: false,
            rust_owner_path_id: u32::MAX,
            rust_owner_is_free_function: false,
            rust_nonterminal_path: false,
            rust_non_function_path: false,
            rust_registry_qualified_call: false,
            rust_local_owner: false,
            rust_direct_import_site: false,
            rust_import_binding_safe: false,
            rust_import_namespace: super::super::rust_path_owner::ImportNamespace::Value,
            rust_value_use: super::super::rust_const_value::RustValueUse::Unproven,
        }
    }

    #[test]
    fn js_signature_route_requires_each_source_and_reference_boundary() {
        let mut context = file_context(
            vec![AffectedSymbol {
                qualified_name: None,
                change_evidence: None,
                name: "target".to_owned(),
                kind: "function".to_owned(),
                change_type: "modified".to_owned(),
            }],
            Vec::new(),
        );
        context.lang_id = LangId::Typescript;
        context.new_path = "src/days.ts".to_owned();
        context
            .js_modified_direct_function_names
            .insert("target".to_owned());
        let decide = |event: &RefEventMini, ctx: &FileContext, trusted, disabled, path: &str| {
            let mut cache = LruCache::unbounded();
            // None は import 不明として扱い、既存の importless 降格を止める。
            cache.put(path.to_owned(), None);
            let moves = super::super::reexport_move::ReexportMoveIndex::build("");
            let barrels = super::super::ts_barrels::TsBarrelIndex::default();
            RouteDecisionContext {
                filter_disabled: disabled,
                js_signature_sites_trusted: trusted,
                ref_lang: Some(LangId::Typescript),
                dir: ".",
                path_str: path,
                import_facts_cache: &mut cache,
                reexport_moves: &moves,
                ts_barrels: &barrels,
                js_reached: &HashSet::new(),
                js_members: &HashSet::new(),
                rust_readers: ReaderAccess {
                    verdict: &std::cell::OnceCell::new(),
                    staged: None,
                },
            }
            .decide(event, ctx, "target", false, false, false)
        };
        for site in [
            JsSignatureSite::NonReference,
            JsSignatureSite::InsensitiveParamUse,
        ] {
            let mut event = ev(0, 0);
            event.js_signature_site = site;
            assert_eq!(
                decide(&event, &context, true, false, "src/badge.ts"),
                CallerRoute::Low
            );
            assert_eq!(
                decide(&event, &context, false, false, "src/badge.ts"),
                CallerRoute::Normal
            );
            assert_eq!(
                decide(&event, &context, true, true, "src/badge.ts"),
                CallerRoute::Normal
            );
            for path in ["src/badge.d.ts", "src/badge.d.mts", "src/badge.d.cts"] {
                assert_eq!(
                    decide(&event, &context, true, false, path),
                    CallerRoute::Normal
                );
            }
            let other = file_context(Vec::new(), Vec::new());
            assert_eq!(
                decide(&event, &other, true, false, "src/badge.ts"),
                CallerRoute::Normal
            );
            event.is_import = true;
            assert_eq!(
                decide(&event, &context, true, false, "src/badge.ts"),
                CallerRoute::Informational
            );
        }
        assert_eq!(
            decide(&ev(0, 0), &context, true, false, "src/badge.ts"),
            CallerRoute::Normal
        );
    }

    /// テストのモジュールの `use super::*;` だけが証拠のファイル (Issue #648) では、関数を指しえない
    /// 位置の参照だけを低確信度にする。差分の変更が通常の自由関数の変更だけのとき
    /// (`rust_free_function_diff`) に限る。関数を指しうる位置・ほかの変更も含む差分・
    /// ほかの証拠がある・テストのモジュールの中の参照は、従来どおり通常の caller に残す。
    #[test]
    fn test_super_glob_lowers_only_non_function_sites_of_functions() {
        let outer = "pub fn f(x: Row) -> u32 {\n    x.id + run(1)\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    fn t() -> u32 {\n        run(2)\n    }\n}\n";
        let named = outer.replacen("pub fn f", "use crate::ui::run;\npub fn f", 1);
        let decide = |source: &str, line: u32, not_function: bool, safe: bool| {
            let mut cache = LruCache::unbounded();
            cache.put(
                "src/caller.rs".to_owned(),
                Some(super::super::import_facts::RefFileFacts {
                    lang_id: LangId::Rust,
                    import_basenames: Default::default(),
                    rust_evidence: super::super::import_facts::extract_rust_ref_facts(
                        source.as_bytes(),
                    )
                    .unwrap(),
                }),
            );
            let moves = super::super::reexport_move::ReexportMoveIndex::build("");
            let barrels = super::super::ts_barrels::TsBarrelIndex::default();
            let mut context = file_context(
                vec![AffectedSymbol {
                    qualified_name: None,
                    change_evidence: None,
                    name: "run".to_owned(),
                    kind: "function".to_owned(),
                    change_type: "modified".to_owned(),
                }],
                Vec::new(),
            );
            context.rust_free_function_diff = safe.then(|| {
                std::sync::Arc::new(super::super::rust_free_function_diff::SourceReaders::new(
                    Vec::new(),
                    false,
                    &[],
                ))
            });
            let mut event = ev(0, 0);
            event.line = line;
            event.column = 8;
            event.rust_not_function_site = not_function;
            RouteDecisionContext {
                filter_disabled: false,
                js_signature_sites_trusted: false,
                ref_lang: Some(LangId::Rust),
                dir: ".",
                path_str: "src/caller.rs",
                import_facts_cache: &mut cache,
                reexport_moves: &moves,
                ts_barrels: &barrels,
                js_reached: &HashSet::new(),
                js_members: &HashSet::new(),
                // 解析するソースの読み手の判定は `rust_free_function_diff` の単体テストで確かめる。
                rust_readers: ReaderAccess {
                    verdict: &std::cell::OnceCell::from(true),
                    staged: None,
                },
            }
            .decide(&event, &context, "run", false, false, false)
        };
        assert_eq!(decide(outer, 1, true, true), CallerRoute::Low);
        assert_eq!(decide(outer, 1, false, true), CallerRoute::Normal);
        assert_eq!(decide(outer, 1, true, false), CallerRoute::Normal);
        assert_eq!(decide(&named, 2, true, true), CallerRoute::Normal);
        assert_eq!(decide(outer, 9, true, true), CallerRoute::Normal);
        // 対照: 証拠の無いファイルは位置によらず低確信度 (従来どおり)。
        let plain = "pub fn f(x: Row) -> u32 {\n    x.id + run(1)\n}\n";
        assert_eq!(decide(plain, 1, false, false), CallerRoute::Low);
    }

    /// `source` の識別子 `run` (フィールドの省略形の束縛を含む) ごとの
    /// [`rust_not_function_position`] (出現順)。
    fn not_function_positions(source: &str) -> Vec<bool> {
        use crate::engine::tree_walk::{Children, Walk, walk_preorder};
        use std::ops::ControlFlow;
        let tree = crate::engine::parser::parse_source(source.as_bytes(), LangId::Rust).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error(), "{source}");
        let mut found = Vec::new();
        let _ = walk_preorder(root, Children::Named, |node, _| {
            if matches!(node.kind(), "identifier" | "shorthand_field_identifier")
                && node.utf8_text(source.as_bytes()) == Ok("run")
            {
                found.push(rust_not_function_position(node));
            }
            ControlFlow::<(), Walk>::Continue(Walk::Descend)
        });
        assert!(!found.is_empty(), "{source}");
        found
    }

    /// 関数のアイテムを指しえない位置: 呼び出しでないフィールドの参照の値、二項演算子の左辺
    /// (`&&`・`||` は右辺も)、`*`・`-`・`!`・`?`・`.await` の対象、添字の基、代入の左辺、パターンの
    /// 名前 (束縛・タプル構造体や構造体のパターンの型の名前)。
    #[test]
    fn rust_not_function_position_accepts_only_non_function_syntax() {
        for source in [
            "fn f() -> u32 { run.id }",
            "fn f() -> u32 { run.0 }",
            "fn f() -> String { run.id.clone() }",
            "fn f() -> bool { *run + 1 <= 2 }",
            "fn f() -> i32 { -run }",
            "fn f() -> bool { !run }",
            "fn f() -> bool { run < 2 }",
            "fn f(ok: bool) -> bool { ok && run }",
            "fn f(ok: bool) -> bool { ok || run }",
            "fn f() -> Option<u32> { run? }",
            "async fn f() -> u32 { run.await }",
            "fn f() -> u32 { run[0] }",
            "fn f() { run = 1; }",
            "fn f() { run += 1; }",
            "fn f() { let run = 1; }",
            "fn f() { let (run, _) = (1, 2); }",
            "fn f(x: [u32; 2]) { let [run, _] = x; }",
            "fn f(run: u32) {}",
            "fn f() { let g = |run| 1; }",
            "fn f() { let g = |run: u32| 1; }",
            "fn f() { let g = |(run, _): (u32, u32)| 1; }",
            "fn f() { for run in 0..3 {} }",
            "fn f(x: Option<u32>) { if let Some(run) = x {} }",
            "fn f(x: Option<u32>) -> u32 { match x { Some(run) => 1, None => 0 } }",
            "fn f(x: u32) -> u32 { match x { run => 1 } }",
            "fn f(x: Result<u32, u32>) -> u32 { match x { Ok(run) | Err(run) => 1 } }",
            "fn f(x: u32) -> u32 { match x { run @ 1..=2 => 1, _ => 0 } }",
            "fn f(x: Row) { let Row { run, .. } = x; }",
            "fn f(x: Row) { let Row { id: run } = x; }",
            "fn f(x: &u32) { let &run = x; }",
            "fn f(x: u32) { let ref run = x; }",
            "fn f(x: u32) { let mut run = x; }",
            "fn f(x: Tag) { let run(y) = x; }",
        ] {
            assert!(
                not_function_positions(source).into_iter().all(|site| site),
                "{source}"
            );
        }
    }

    /// 対照: 関数の値でもありうる位置と、パターンの中の式は含めない (呼び出し・メソッドの受け手・
    /// 引数・束縛の初期化子・タプルの要素・`&`・`as`・二項演算子や代入の右辺・添字の中・構造体の
    /// 初期化子・match の腕の値とガード・`if` の条件・範囲・マクロの token tree・`let`・`for` の値)。
    #[test]
    fn rust_not_function_position_keeps_function_values() {
        for source in [
            "fn f() -> u32 { run(1) }",
            "fn f() -> u32 { (run)(1) }",
            "fn f() -> u32 { run.clone()(1) }",
            "fn f() -> u32 { run.pipe::<u32>() }",
            "fn f() -> u32 { run.await() }",
            "fn f() { g(run); }",
            "fn f() { let g = run; }",
            "fn f() { let g: fn(u32) -> u32 = run; }",
            "fn f() { let g = (run, 1); }",
            "fn f() { let g = &run; }",
            "fn f() { let g = run as usize; }",
            "fn f(p: Pipeline) { let q = p >> run; }",
            "fn f(p: Pipeline) -> bool { p == run }",
            "fn f(mut p: Pipeline) { p >>= run; }",
            "fn f(mut g: fn(u32) -> u32) { g = run; }",
            "fn f(x: Table) -> u32 { x[run] }",
            "fn f() -> Row { Row { run } }",
            "fn f() -> Row { Row { id: run } }",
            "fn f(x: u32) -> fn(u32) -> u32 { match x { _ => run } }",
            "fn f(x: Option<u32>) -> u32 { match x { Some(v) if run(v) => 1, _ => 0 } }",
            "fn f(x: u32) -> u32 { match x { _ if run => 0, _ => 1 } }",
            "fn f() -> u32 { if run { 1 } else { 0 } }",
            "fn f() { let r = run..2; }",
            "fn f() { m!(run.id); }",
            "fn f() { let g = || run; }",
            "fn f(x: u32) { let Row { id } = run; }",
            "fn f() { for x in run {} }",
        ] {
            assert!(
                not_function_positions(source).into_iter().all(|site| !site),
                "{source}"
            );
        }
    }

    /// 判定に使うノード名・フィールド名が Rust の文法に実在すること。
    #[test]
    fn not_function_position_node_kinds_exist_in_the_rust_grammar() {
        let language = LangId::Rust.ts_language();
        for kind in [
            "field_expression",
            "call_expression",
            "generic_function",
            "binary_expression",
            "unary_expression",
            "try_expression",
            "await_expression",
            "index_expression",
            "assignment_expression",
            "compound_assignment_expr",
            "tuple_pattern",
            "slice_pattern",
            "ref_pattern",
            "mut_pattern",
            "reference_pattern",
            "captured_pattern",
            "or_pattern",
            "tuple_struct_pattern",
            "struct_pattern",
            "field_pattern",
            "match_pattern",
            "closure_parameters",
            "let_declaration",
            "parameter",
            "for_expression",
            "let_condition",
            "match_arm",
        ] {
            assert_ne!(language.id_for_node_kind(kind, true), 0, "{kind}");
        }
        for kind in ["&&", "||"] {
            assert_ne!(language.id_for_node_kind(kind, false), 0, "{kind}");
        }
        for field in [
            "value",
            "function",
            "left",
            "operator",
            "condition",
            "pattern",
        ] {
            assert!(language.field_id_for_name(field).is_some(), "{field}");
        }
    }

    /// generic method name 判定: 仕様の全名・大文字混在・該当外の確認
    #[test]
    fn generic_method_name_recognizes_all_keywords() {
        for name in [
            "new", "update", "save", "delete", "get", "set", "find", "create", "make", "build",
            "init", "add", "remove",
        ] {
            assert!(
                is_generic_method_name(name),
                "{name} は generic 判定されるべき"
            );
        }
        // PHP は基本 case-sensitive だが、防御的に ASCII 大文字混在も拾う。
        assert!(is_generic_method_name("New"));
        assert!(is_generic_method_name("UPDATE"));
        // 該当外
        assert!(!is_generic_method_name("doSomethingSpecific"));
        assert!(!is_generic_method_name(""));
    }

    /// `BareNameOnly` + generic name のみが low_confidence 振り分け対象になる
    #[test]
    fn low_confidence_routing_requires_bare_and_generic_name() {
        let names = vec!["new".to_string(), "doSpecific".to_string()];

        // BareNameOnly + generic → 振り分け対象
        assert!(is_low_confidence_caller(&ev(0, 2), &names));
        // BareNameOnly だが non-generic → 対象外 (シンボル名で十分一意)
        assert!(!is_low_confidence_caller(&ev(1, 2), &names));
        // ExactOwner / InferredOwner は generic でも振り分けない (受信側が確定)
        assert!(!is_low_confidence_caller(&ev(0, 0), &names));
        assert!(!is_low_confidence_caller(&ev(0, 1), &names));
        // sym_ix が範囲外 → false (panic させない)
        assert!(!is_low_confidence_caller(&ev(99, 2), &names));
    }

    fn file_context(
        affected: Vec<AffectedSymbol>,
        sig_changes: Vec<SignatureChange>,
    ) -> FileContext {
        FileContext {
            rebound_const_callers: Default::default(),
            python_modified_direct_function_names: Default::default(),
            python_modified_module_function_names: Default::default(),
            js_modified_direct_function_names: Default::default(),
            new_path: "src/changed.rs".to_string(),
            lang_id: LangId::Rust,
            rust_function_names: super::super::rust_function_names(LangId::Rust, &affected),
            rust_free_function_names: Default::default(),
            rust_super_functions: Default::default(),
            rust_receiverless_associated_names: Default::default(),
            rust_free_function_diff: None,
            rust_method_visibility: None,
            affected,
            sig_changes,
            compatible_signature_keys: Default::default(),
            hunks: Vec::new(),
            call_edges: Vec::new(),
            cross_file_symbol_keys: Default::default(),
            method_parent_types: Default::default(),
            changed_methods: Default::default(),
            reach: Default::default(),
            affected_name_by_cikey: Default::default(),
            object_member_changes: Default::default(),
            jsx_prop_changes: Default::default(),
            rust_kind_changes: Default::default(),
            rust_private_root_names: Default::default(),
            rust_private_root_functions: Default::default(),
            rust_crate_functions: Default::default(),
            rust_private_root_items: Default::default(),
            rust_private_method_owners: Default::default(),
            rust_inherent_method_owners: Default::default(),
            rust_private_types: Default::default(),
            rust_owner_derive: false,
            rust_private_widening_names: Default::default(),
            rust_explicit_widenings: Default::default(),
            rust_value_only_constants: Default::default(),
        }
    }

    #[test]
    fn rust_scope_kind_proof_is_per_context_and_requires_all_same_named_kinds() {
        let symbol = |kind: &str| AffectedSymbol {
            qualified_name: None,
            change_evidence: None,
            name: "comments".to_owned(),
            kind: kind.to_owned(),
            change_type: "modified".to_owned(),
        };
        let functions = file_context(vec![symbol("function"), symbol("method")], Vec::new());
        let constants = file_context(vec![symbol("constant")], Vec::new());
        let mixed = file_context(vec![symbol("function"), symbol("constant")], Vec::new());
        assert!(rust_function_only(&functions, "comments"));
        assert!(!rust_function_only(&constants, "comments"));
        assert!(!rust_function_only(&mixed, "comments"));
        assert!(!rust_function_only(&functions, "unknown"));
        assert!(!rust_function_only(
            &file_context(Vec::new(), Vec::new()),
            "comments"
        ));
        for kind in ["struct", "enum", "type", "variable"] {
            assert!(!rust_function_only(
                &file_context(vec![symbol(kind)], Vec::new()),
                "comments"
            ));
        }
    }

    fn decide_route(event: &RefEventMini, context: &FileContext, base_low: bool) -> CallerRoute {
        let mut cache = LruCache::unbounded();
        // 再輸出移動の索引は空 = 降格なし。本テストは3バケットの優先順位だけを固定する
        // (再輸出移動の判定は `reexport_move` のユニットテストと E2E が担当)。
        let reexport_moves = super::super::reexport_move::ReexportMoveIndex::build("");
        let ts_barrels = super::super::ts_barrels::TsBarrelIndex::default();
        RouteDecisionContext {
            js_signature_sites_trusted: false,
            // TS/Rust のファイル解析を伴う補正は既存の import_facts テストに任せ、
            // ここでは3バケットの優先順位だけを固定する。
            filter_disabled: true,
            ref_lang: None,
            dir: ".",
            path_str: "src/caller.rs",
            import_facts_cache: &mut cache,
            reexport_moves: &reexport_moves,
            ts_barrels: &ts_barrels,
            js_reached: &HashSet::new(),
            js_members: &HashSet::new(),
            rust_readers: ReaderAccess {
                verdict: &std::cell::OnceCell::new(),
                staged: None,
            },
        }
        .decide(event, context, "target", false, base_low, false)
    }

    /// informational は low より優先し、import は modified 以外を low に落とさない。
    #[test]
    fn route_decision_preserves_bucket_priority_and_import_boundary() {
        let empty = file_context(Vec::new(), Vec::new());
        assert_eq!(decide_route(&ev(0, 0), &empty, false), CallerRoute::Normal);
        assert_eq!(decide_route(&ev(0, 0), &empty, true), CallerRoute::Low);

        let mut import = ev(0, 0);
        import.is_import = true;
        assert_eq!(decide_route(&import, &empty, true), CallerRoute::Normal);

        let modified = file_context(
            vec![AffectedSymbol {
                qualified_name: None,
                change_evidence: None,
                name: "target".to_string(),
                kind: "function".to_string(),
                change_type: "modified".to_string(),
            }],
            Vec::new(),
        );
        assert_eq!(
            decide_route(&import, &modified, true),
            CallerRoute::Informational
        );
        import.unproven_module_ref = true;
        assert_eq!(
            decide_route(&import, &modified, true),
            CallerRoute::Informational
        );

        let mut function_value = ev(0, 0);
        function_value.fn_value_ref = true;
        let same_arity = file_context(
            Vec::new(),
            vec![SignatureChange {
                name: "target".to_string(),
                old_signature: "fn target(a: i32)".to_string(),
                new_signature: "fn target(a: i64)".to_string(),
            }],
        );
        assert_eq!(
            decide_route(&function_value, &same_arity, true),
            CallerRoute::Informational
        );

        let mut changed_kind = same_arity;
        changed_kind.rust_kind_changes.insert("target".to_owned());
        assert_eq!(
            decide_route(&function_value, &changed_kind, false),
            CallerRoute::Normal
        );

        let changed_arity = file_context(
            Vec::new(),
            vec![SignatureChange {
                name: "target".to_string(),
                old_signature: "fn target(a: i32)".to_string(),
                new_signature: "fn target(a: i32, b: i32)".to_string(),
            }],
        );
        assert_eq!(
            decide_route(&function_value, &changed_arity, false),
            CallerRoute::Normal
        );

        let mut transparent_alias = file_context(Vec::new(), Vec::new());
        transparent_alias
            .compatible_signature_keys
            .insert("target".to_string());
        assert_eq!(
            decide_route(&ev(0, 0), &transparent_alias, true),
            CallerRoute::Informational,
            "証明済み alias 導入は low/high より優先して informational に残す"
        );
    }

    /// 初期値だけを変えた非公開の const / static は、関数の本体で値をそのまま使う参照と、static を
    /// 場所として使う参照だけを情報提供に回す (Issue #257)。
    #[test]
    fn route_decision_demotes_only_runtime_uses_of_value_only_constants() {
        use super::super::rust_const_value::RustValueUse;
        let constant = |is_static: bool| {
            let mut context = file_context(Vec::new(), Vec::new());
            context.rust_value_only_constants.insert(
                "target".to_owned(),
                super::super::declaration::RustValueOnlyConstant {
                    is_static,
                    type_names: Default::default(),
                },
            );
            context
        };
        let event = |value_use: RustValueUse| {
            let mut event = ev(0, 0);
            event.rust_value_use = value_use;
            event
        };
        for is_static in [false, true] {
            assert_eq!(
                decide_route(&event(RustValueUse::Read), &constant(is_static), false),
                CallerRoute::Informational
            );
            assert_eq!(
                decide_route(&event(RustValueUse::Unproven), &constant(is_static), false),
                CallerRoute::Normal
            );
        }
        assert_eq!(
            decide_route(&event(RustValueUse::Place), &constant(true), false),
            CallerRoute::Informational
        );
        assert_eq!(
            decide_route(&event(RustValueUse::Place), &constant(false), false),
            CallerRoute::Normal,
            "const を場所として使う参照は値が 'static へ昇格できるかで変わる"
        );
        // 対照: 初期値だけの変更の証明が無ければ、値の読み出しでも通常のまま。
        assert_eq!(
            decide_route(
                &event(RustValueUse::Read),
                &file_context(Vec::new(), Vec::new()),
                false
            ),
            CallerRoute::Normal
        );
    }
}
