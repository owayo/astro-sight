//! 統合参照ウォーカーと、その照合戦略 (matcher) / 出力先 (sink)。
//!
//! 単一名検索・バッチ検索・visitor callback・件数カウントの 4 経路を `walk_refs`
//! 1 本に集約する。照合差は [`RefMatcher`]、出力差は [`RawRefSink`] の実装に閉じ込め、
//! ref 源を追加するときは `walk_refs` 1 箇所だけを編集すればよい。

use tree_sitter::Node;

use crate::engine::bash_trap_refs::bash_trap_handler_ref_segments;
use crate::engine::phpunit_refs::phpunit_metadata_ref_segments;
use crate::engine::tree_walk::{self, Children, Walk, walk_preorder};
use crate::language::{LangId, normalize_identifier};
use crate::models::reference::{RefConfidence, RefKind, SymbolReference};

use super::definition::bash::{BashDeclarationCache, classify_bash_occurrence};
use super::definition::cpp::cpp_macro_body_ref_segments;
use super::definition::php::php_name_is_case_insensitive;
use super::definition::php::{
    php_callable_array_method_segment, php_string_callable_method_segment,
};
use super::definition::ruby::ruby_symbol_ref_segment;
use super::definition::rust::{
    RustPatternBindingCache, is_rust_cfg_condition_identifier, is_rust_closure_bound_identifier,
    is_rust_struct_field_non_callable, rust_attr_string_ref_segments,
};
use super::definition::{is_definition_context, is_identifier_kind, is_ignored_identifier_context};
use super::line_index::{LineIndex, TrimmedLine};
use super::occurrence;
use super::role::{
    PhpReceiverCache, RefUsageRole, classify_method_ref_confidence, classify_ref_usage_role,
    is_rust_macro_invocation_callee,
};

/// 参照ノード / 文字列セグメントを対象シンボル名と突き合わせる際の照合ドメイン。
///
/// single 経路 (テキスト比較) と batch 経路 (index lookup) が**同じ判定を共有する**ために
/// 置く。旧実装は single が `php_name_is_case_insensitive(node)` を都度見る一方、batch は
/// 折りたたみキーと原文キーを 1 つの map に混在させていたため、同じ入力で異なる結果を返した
/// (`$this->foo` が シンボル `Foo` の折りたたみキーにヒットする)。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RefKeyDomain {
    /// `normalize_identifier` 済みキーで厳密一致。
    Exact,
    /// ASCII 大小無視で照合する (PHP の関数/メソッド/クラス系の名前)。
    AsciiCaseInsensitive,
}

/// identifier ノードの照合ドメインを決める。PHP の関数/メソッド/クラス系の名前だけ
/// case-insensitive で、変数・プロパティ・定数名は case-sensitive (PHP の言語仕様)。
fn node_ref_domain(lang_id: LangId, node: Node<'_>) -> RefKeyDomain {
    if lang_id == LangId::Php && php_name_is_case_insensitive(node) {
        RefKeyDomain::AsciiCaseInsensitive
    } else {
        RefKeyDomain::Exact
    }
}

/// 文字列セグメント由来の参照 (PHPUnit metadata / callable array / `'Class@method'`) の
/// 照合ドメイン。PHP のこれらのセグメントは常にメソッド名なので case-insensitive。
/// Rust / Bash / Ruby / C・C++ のセグメントは従来どおり `normalize_identifier` に従う。
fn seg_ref_domain(lang_id: LangId) -> RefKeyDomain {
    if lang_id == LangId::Php {
        RefKeyDomain::AsciiCaseInsensitive
    } else {
        RefKeyDomain::Exact
    }
}

/// batch 検索用の名前 index。照合ドメインごとに**別の map**を持つ。
///
/// 1 つの参照ノードは `RefKeyDomain` で選ばれた片方の map だけを引くため、両方に登録しても
/// カウント二重化は起きない。逆に 1 つの map に混在させると、case-sensitive 文脈の lookup が
/// 別シンボルの折りたたみキーへ誤ヒットする (single 経路との乖離)。
pub(crate) struct NameIndex<'a> {
    lang_id: LangId,
    /// `normalize_identifier` 済みキー (Xojo は小文字化、PHP を含む他言語は原文)。
    exact: std::collections::HashMap<std::borrow::Cow<'a, str>, Vec<usize>>,
    /// ASCII 小文字化キー。`AsciiCaseInsensitive` ドメインを取りうる PHP でのみ構築する。
    folded: std::collections::HashMap<String, Vec<usize>>,
}

impl NameIndex<'_> {
    /// 照合ドメインに対応する map から `text` に一致するシンボル index 集合を引く。
    #[inline]
    fn lookup(&self, domain: RefKeyDomain, text: &str) -> Option<&[usize]> {
        match domain {
            RefKeyDomain::Exact => self
                .exact
                .get(&*normalize_identifier(self.lang_id, text))
                .map(Vec::as_slice),
            RefKeyDomain::AsciiCaseInsensitive => self
                .folded
                .get(text.to_ascii_lowercase().as_str())
                .map(Vec::as_slice),
        }
    }
}

/// present_indices のシンボルから [`NameIndex`] を構築する。
pub(crate) fn build_name_index<'a>(
    lang_id: LangId,
    symbol_names: &'a [String],
    present_indices: &std::collections::HashSet<usize>,
) -> NameIndex<'a> {
    let mut exact: std::collections::HashMap<std::borrow::Cow<'a, str>, Vec<usize>> =
        std::collections::HashMap::with_capacity(present_indices.len());
    // PHP 以外は AsciiCaseInsensitive ドメインを取らないので folded を構築しない。
    let build_folded = lang_id == LangId::Php;
    let mut folded: std::collections::HashMap<String, Vec<usize>> = if build_folded {
        std::collections::HashMap::with_capacity(present_indices.len())
    } else {
        std::collections::HashMap::new()
    };
    for &i in present_indices {
        let raw = symbol_names[i].as_str();
        exact
            .entry(normalize_identifier(lang_id, raw))
            .or_default()
            .push(i);
        if build_folded {
            folded.entry(raw.to_ascii_lowercase()).or_default().push(i);
        }
    }
    NameIndex {
        lang_id,
        exact,
        folded,
    }
}

/// 単一参照検索で identifier ノードのテキストが target に一致するか判定する。
/// PHP の case-insensitive 文脈では大小無視で比較する。`target` は呼び出し側で
/// `normalize_identifier` 済み (PHP では原文のまま) を前提とする。
fn ident_ref_matches(lang_id: LangId, node: Node<'_>, text: &str, target: &str) -> bool {
    match node_ref_domain(lang_id, node) {
        RefKeyDomain::AsciiCaseInsensitive => text.eq_ignore_ascii_case(target),
        RefKeyDomain::Exact => normalize_identifier(lang_id, text).as_ref() == target,
    }
}

/// 単一参照検索で文字列セグメント (PHP method 名等) が target に一致するか判定する。
fn seg_ref_matches(lang_id: LangId, seg: &str, target: &str) -> bool {
    match seg_ref_domain(lang_id) {
        RefKeyDomain::AsciiCaseInsensitive => seg.eq_ignore_ascii_case(target),
        RefKeyDomain::Exact => normalize_identifier(lang_id, seg).as_ref() == target,
    }
}

/// `visit_refs_and_defs_in_file_cb` が visitor に渡す最小参照イベント。
pub(crate) struct RefVisitEvent<'a> {
    pub(crate) sym_ix: u32,
    pub(crate) line: usize,
    /// ファイル絶対 byte 列 (tree-sitter Point と同じ座標系)。
    /// AST の point 照合 (test context 判定等) にはこちらを使う。
    pub(crate) column: usize,
    /// trim 済み `context` 行内の相対列。`context` 文字列に対する
    /// statement 単位の判定 (import/re-export 分類等) にはこちらを使う。
    pub(crate) context_column: usize,
    pub(crate) context: &'a str,
    pub(crate) is_def: bool,
    /// receiver-aware 解析の確信度。Phase 3 より前は常に ExactOwner。
    pub(crate) confidence: RefConfidence,
    /// Rust macro invocation の callee identifier かどうか。
    pub(crate) rust_macro_callee: bool,
    /// 参照の AST 上の使われ方 (identifier 経路のみ分類、他経路は `Other`)。
    pub(crate) usage: RefUsageRole,
    pub(crate) lexical_binding: crate::engine::lexical_binding::LexicalBinding,
    pub(crate) js_signature_site: crate::engine::js_occurrence::JsSignatureSite,
    /// callback の間だけ有効な AST とソース。impact 固有の証明は collector 側で行う。
    pub(crate) node: Option<Node<'a>>,
    pub(crate) rust_scope: Option<(
        &'a crate::engine::rust_scope::RustScopeIndex,
        &'a [Node<'a>],
    )>,
    /// Rust の書式マクロの暗黙キャプチャのとき、キャプチャを含む書式マクロの token tree。
    /// キャプチャには識別子のノードが無いので `node` は `None` のまま。
    pub(crate) rust_format_capture: Option<Node<'a>>,
    pub(crate) source: &'a [u8],
}

/// `visit_refs_and_defs_in_file_cb` が内部で呼び出す訪問者 trait。
/// Xojo の case-insensitive 多重 index (`name_to_ix[key]` が `Vec<usize>`) や
/// Rust attribute 文字列内参照の場合も、ヒットしたすべての sym_ix について
/// 1 回ずつ `on_ref` が呼ばれる。
pub(crate) trait RefVisitor {
    /// ファイルを読んだ直後に、綴りの現れる名前の番号 `present` を渡す。
    fn begin(&mut self, _present: &std::collections::HashSet<usize>, _source: &[u8]) {}
    /// 番号 `sym_ix` の名前を、このファイルで探すか。探す名前が無いファイルは構文解析もしない。
    fn wants(&self, _sym_ix: usize) -> bool {
        true
    }
    fn needs_alias_scan(&self, _lang: LangId, _source: &[u8]) -> bool {
        false
    }
    fn on_tree(&mut self, _root: Node<'_>, _source: &[u8]) {}
    fn on_ref(&mut self, event: RefVisitEvent<'_>);
    fn finish_tree(&mut self, _root: Node<'_>, _source: &[u8], _lang: LangId) {}
}

// ---------------------------------------------------------------------------
// 統合参照ウォーカー
//
// 従来 4 本 (collect_identifier_refs / collect_refs_and_defs_indexed_cb /
// collect_identifier_refs_indexed / count_identifier_refs) にコピペされていた
// 「identifier ガード + synthetic ref 源抽出 + 子への再帰」を 1 本の
// `walk_refs` に集約する。出力差 (単一 Vec / index 別 Vec / callback / カウント) は
// `RawRefSink` 実装に、単一名照合と index 照合の差は `RefMatcher` 実装に閉じ込める。
// ref 源を追加するときは walk_refs 1 箇所だけを編集すればよい。
// ---------------------------------------------------------------------------

/// 1 hit で一致した「シンボル index 集合」。単一名検索は借用を生まない `One`、
/// batch 検索は `name_to_ix` の `Vec<usize>` を借用する `Many`。
pub(crate) enum MatchSet<'idx> {
    One(usize),
    Many(&'idx [usize]),
}

impl MatchSet<'_> {
    /// 一致した全 index に対して f を呼ぶ (One は 1 回、Many は要素数分)。
    #[inline]
    fn for_each_index(&self, mut f: impl FnMut(usize)) {
        match *self {
            MatchSet::One(ix) => f(ix),
            MatchSet::Many(ixs) => {
                for &ix in ixs {
                    f(ix);
                }
            }
        }
    }
}

/// hit の発生源。identifier ノード由来か、文字列セグメント由来 (synthetic) か。
/// VisitorAdapter が confidence / usage role / macro callee 判定を行うため、
/// identifier のときだけ元ノードを保持する。synthetic は参照源が決めた確信度を持つ
/// (PHP の callable 配列 `[$x, 'm']` は受け手に応じて `$x->m()` と同じ確信度にする)。
pub(crate) enum HitOrigin<'tree> {
    Identifier(Node<'tree>),
    Synthetic(RefConfidence),
    /// Rust の書式マクロの暗黙キャプチャ。ノードはキャプチャを含む書式マクロの token tree で、
    /// impact が束縛を確かめるときだけ使う (出現と件数は synthetic と同じに扱う)。
    RustFormatCapture(Node<'tree>),
}

/// walk_refs が sink に渡す最小 hit 情報。context 抽出や列補正は sink 側で
/// 必要なときだけ行う (count 経路では一切行わない)。
pub(crate) struct RawRefHit<'idx, 'tree> {
    matches: MatchSet<'idx>,
    origin: HitOrigin<'tree>,
    /// identifier ノードの祖先 (根から親まで)。文字列セグメント由来では空。
    ancestors: &'idx [Node<'tree>],
    line: usize,
    column: usize,
    is_def: bool,
}

/// walk 中に sink が共有参照する読み取り専用コンテキスト。`line_index` は context を
/// 必要とする sink (NEEDS_LINE_INDEX=true) のときだけ `Some`。count 経路では `None` で、
/// LineIndex 構築自体を省く。
pub(crate) struct RefEnvironment<'a> {
    source: &'a [u8],
    line_index: Option<&'a LineIndex>,
    last_line: std::cell::Cell<Option<(usize, TrimmedLine<'a>)>>,
    lang_id: LangId,
    inline_test: bool,
    /// Rust の closure 束縛判定で使う名前別メモ。walk 1 回 (= 1 ファイル) の寿命に
    /// 閉じることで、ポインタ再利用による前ファイル結果の誤用を構造的に防ぐ。
    rust_binding_cache: RustPatternBindingCache,
    python_scope_index: std::cell::OnceCell<Option<crate::engine::python_scope::PythonScopeIndex>>,
    rust_scope_index: std::cell::OnceCell<Option<crate::engine::rust_scope::RustScopeIndex>>,
    js_occurrence_index: std::cell::OnceCell<crate::engine::js_occurrence::JsOccurrenceIndex>,
    bash_declaration_cache: BashDeclarationCache,
    bash_declarations: Vec<crate::engine::bash_parse_recovery::UnparsedBashDeclaration>,
    php_receivers: PhpReceiverCache,
}

impl<'a> RefEnvironment<'a> {
    /// 同じ行に出現が続くときは、行全体の UTF-8 検証と空白の除去を一度で済ませる。
    fn line(&self, row: usize) -> TrimmedLine<'a> {
        if let Some((previous, line)) = self.last_line.get()
            && previous == row
        {
            return line;
        }
        let line = self
            .line_index
            .map(|index| TrimmedLine::new(self.source, index, row))
            .unwrap_or_default();
        self.last_line.set(Some((row, line)));
        line
    }
}

/// identifier / segment を対象シンボルに照合する戦略。単一名検索 (テキスト比較) と
/// batch 検索 (name_to_ix lookup) の差をここに閉じ込める。
pub(crate) trait RefMatcher {
    fn identifier_matches(&self, node: Node<'_>, text: &str) -> Option<MatchSet<'_>>;
    fn segment_matches(&self, segment: &str) -> Option<MatchSet<'_>>;
}

/// 単一名検索用 matcher。`refs --name` の小規模検索で HashMap を作らずテキスト比較で
/// 照合する (1 要素 HashMap 化による退行を避ける)。一致時の index は常に 0。
pub(crate) struct SingleMatcher<'a> {
    pub(crate) lang_id: LangId,
    pub(crate) target: &'a str,
}

impl RefMatcher for SingleMatcher<'_> {
    #[inline]
    fn identifier_matches(&self, node: Node<'_>, text: &str) -> Option<MatchSet<'_>> {
        if ident_ref_matches(self.lang_id, node, text, self.target) {
            Some(MatchSet::One(0))
        } else {
            None
        }
    }

    #[inline]
    fn segment_matches(&self, segment: &str) -> Option<MatchSet<'_>> {
        if seg_ref_matches(self.lang_id, segment, self.target) {
            Some(MatchSet::One(0))
        } else {
            None
        }
    }
}

/// batch 検索用 matcher。照合ドメインに対応する map を引き、一致した全 index を返す。
/// ドメイン判定 (`node_ref_domain` / `seg_ref_domain`) は [`SingleMatcher`] と共有する。
pub(crate) struct IndexedMatcher<'map, 'name> {
    pub(crate) name_index: &'map NameIndex<'name>,
}

impl RefMatcher for IndexedMatcher<'_, '_> {
    #[inline]
    fn identifier_matches(&self, node: Node<'_>, text: &str) -> Option<MatchSet<'_>> {
        self.name_index
            .lookup(node_ref_domain(self.name_index.lang_id, node), text)
            .map(MatchSet::Many)
    }

    #[inline]
    fn segment_matches(&self, segment: &str) -> Option<MatchSet<'_>> {
        self.name_index
            .lookup(seg_ref_domain(self.name_index.lang_id), segment)
            .map(MatchSet::Many)
    }
}

/// walk_refs が hit ごとに呼ぶ出力先。context を必要とするか (NEEDS_LINE_INDEX) を
/// 型レベルで宣言し、不要な sink (CountSink) では呼び出し側が LineIndex 構築を省ける。
pub(crate) trait RawRefSink {
    const NEEDS_LINE_INDEX: bool;
    const DEAD_CODE: bool = false;
    /// 公開の出現検索では、同名の別の束縛や Bash の変数も返す。
    const PUBLIC_OCCURRENCES: bool;

    /// Rust の「フィールド名位置」の識別子 (`obj.redact` / `pub redact: bool` /
    /// `Cfg { redact: v }` / `let Cfg { redact: v }`) を参照集合から落とすか。
    ///
    /// 同名の関数への参照ではないことが構造的に確定するので、影響分析の
    /// ノイズ源になる (Issue: 2026-05-21-redact-impact-triage)。一方
    /// **`refs` の出力は「識別子の出現」を返す契約**なので落としてはならない。
    /// 旧実装はこの除外を共有 walker の identifier ガードに置いていたため、
    /// `refs --name <フィールド名>` が実出現に対して常に 0 件を返していた
    /// (CLAUDE.md がエージェントに「0 件の AST クエリも解析結果なので Grep で
    /// 追試するな」と指示している以上、最悪方向の契約違反になる)。
    const EXCLUDES_NON_CALLABLE_FIELDS: bool;

    fn on_hit(&mut self, hit: RawRefHit<'_, '_>, env: &RefEnvironment<'_>);
}

/// hit を index 別の `Vec<SymbolReference>` に積む sink。単一名検索は長さ 1、
/// batch 検索は長さ num のバッファを渡すことで両者を兼ねる。
pub(crate) struct NamespaceReferenceSink<'a, const OCCURRENCES: bool> {
    pub(crate) buckets: &'a mut [Vec<SymbolReference>],
    pub(crate) path: &'a str,
}

pub(crate) type SymbolReferenceSink<'a> = NamespaceReferenceSink<'a, false>;
pub(crate) type OccurrenceReferenceSink<'a> = NamespaceReferenceSink<'a, true>;

impl<const OCCURRENCES: bool> RawRefSink for NamespaceReferenceSink<'_, OCCURRENCES> {
    const NEEDS_LINE_INDEX: bool = true;
    const PUBLIC_OCCURRENCES: bool = OCCURRENCES;
    // `refs` の出力面。識別子の出現をそのまま返す (ApiRefIndex も同経路だが、
    // 参照を過大に数える方向は api.rm を blocking のまま残す保守側に倒れる)。
    const EXCLUDES_NON_CALLABLE_FIELDS: bool = false;

    fn on_hit(&mut self, hit: RawRefHit<'_, '_>, env: &RefEnvironment<'_>) {
        let kind = Some(if hit.is_def {
            RefKind::Definition
        } else if matches!(hit.origin, HitOrigin::Identifier(node)
            if env.bash_declarations.binary_search_by_key(&node.start_byte(), |d| d.byte).is_ok())
        {
            RefKind::Unknown
        } else {
            RefKind::Reference
        });
        // context は 1 hit につき 1 回だけ抽出し、複数 index には clone で配る。
        let context = env.line(hit.line).context();
        match hit.matches {
            MatchSet::One(ix) => {
                self.buckets[ix].push(SymbolReference {
                    path: self.path.to_string(),
                    line: hit.line,
                    column: hit.column,
                    context: Some(context),
                    kind,
                    confidence: None,
                });
            }
            MatchSet::Many(ixs) => {
                for &ix in ixs {
                    self.buckets[ix].push(SymbolReference {
                        path: self.path.to_string(),
                        line: hit.line,
                        column: hit.column,
                        context: Some(context.clone()),
                        kind,
                        confidence: None,
                    });
                }
            }
        }
    }
}

/// hit を既存 `RefVisitEvent` に変換して `RefVisitor` へ流す sink。context_column /
/// confidence / macro callee / usage role の計算はこの adapter 内だけで行う。
pub(crate) struct VisitorAdapter<'v, V: RefVisitor> {
    pub(crate) visitor: &'v mut V,
}

impl<V: RefVisitor> RawRefSink for VisitorAdapter<'_, V> {
    const NEEDS_LINE_INDEX: bool = true;
    const PUBLIC_OCCURRENCES: bool = false;
    // impact の caller 列挙。フィールドアクセスは「更新すべき呼び出し側」ではない。
    const EXCLUDES_NON_CALLABLE_FIELDS: bool = true;

    fn on_hit(&mut self, hit: RawRefHit<'_, '_>, env: &RefEnvironment<'_>) {
        let line = env.line(hit.line);
        let context = line.context();
        let context_column = line.column(hit.column);
        let js_signature_site = match hit.origin {
            HitOrigin::Identifier(node)
                if !hit.is_def
                    && matches!(
                        env.lang_id,
                        LangId::Javascript | LangId::Typescript | LangId::Tsx
                    ) =>
            {
                let index = env.js_occurrence_index.get_or_init(|| {
                    let root = hit.ancestors.first().copied().unwrap_or(node);
                    crate::engine::js_occurrence::JsOccurrenceIndex::new(root, env.source)
                });
                node.utf8_text(env.source)
                    .ok()
                    .map(|name| index.classify_under(node, hit.ancestors, env.source, name))
                    .unwrap_or(crate::engine::js_occurrence::JsSignatureSite::Unknown)
            }
            _ => crate::engine::js_occurrence::JsSignatureSite::Unknown,
        };
        let lexical_binding = match hit.origin {
            HitOrigin::Identifier(node) if env.lang_id == LangId::Python && !hit.is_def => env
                .python_scope_index
                .get_or_init(|| {
                    crate::engine::python_scope::PythonScopeIndex::build(node, env.source)
                })
                .as_ref()
                .map(|index| index.resolve(node, hit.ancestors, env.source))
                .unwrap_or_default(),
            HitOrigin::Identifier(node) if env.lang_id == LangId::Rust && !hit.is_def => env
                .rust_scope_index
                .get_or_init(|| crate::engine::rust_scope::RustScopeIndex::build(node, env.source))
                .as_ref()
                .map(|index| index.impact_binding(node, env.source))
                .unwrap_or_default(),
            _ => crate::engine::lexical_binding::LexicalBinding::Unknown,
        };
        // identifier 由来のときだけ receiver-aware 分類 / macro callee / usage role を計算。
        // synthetic (文字列セグメント) は参照源が決めた確信度 / false / Other。
        let (confidence, rust_macro_callee, usage) = match hit.origin {
            HitOrigin::Identifier(node) => (
                classify_method_ref_confidence(
                    node,
                    env.source,
                    env.lang_id,
                    hit.is_def,
                    &env.php_receivers,
                ),
                is_rust_macro_invocation_callee(node, env.lang_id),
                classify_ref_usage_role(node, env.lang_id),
            ),
            HitOrigin::Synthetic(confidence) => (confidence, false, RefUsageRole::Other),
            HitOrigin::RustFormatCapture(_) => {
                (RefConfidence::ExactOwner, false, RefUsageRole::Other)
            }
        };
        hit.matches.for_each_index(|ix| {
            self.visitor.on_ref(RefVisitEvent {
                sym_ix: ix as u32,
                line: hit.line,
                column: hit.column,
                context_column,
                context: &context,
                is_def: hit.is_def,
                confidence,
                rust_macro_callee,
                usage,
                lexical_binding,
                rust_scope: env
                    .rust_scope_index
                    .get()
                    .and_then(Option::as_ref)
                    .map(|scope| (scope, hit.ancestors)),
                js_signature_site,
                node: match hit.origin {
                    HitOrigin::Identifier(node) => Some(node),
                    HitOrigin::Synthetic(_) | HitOrigin::RustFormatCapture(_) => None,
                },
                rust_format_capture: match hit.origin {
                    HitOrigin::RustFormatCapture(tree) => Some(tree),
                    HitOrigin::Identifier(_) | HitOrigin::Synthetic(_) => None,
                },
                source: env.source,
            });
        });
    }
}

/// 利用箇所の位置とテスト内かどうかを渡す。行文字列と caller 用の補助索引は作らない。
pub(crate) struct PositionSink<'a, F> {
    pub(crate) callback: &'a mut F,
}

impl<F: FnMut(usize, usize, usize, bool)> RawRefSink for PositionSink<'_, F> {
    const NEEDS_LINE_INDEX: bool = false;
    const PUBLIC_OCCURRENCES: bool = false;
    const EXCLUDES_NON_CALLABLE_FIELDS: bool = true;

    const DEAD_CODE: bool = true;

    fn on_hit(&mut self, hit: RawRefHit<'_, '_>, env: &RefEnvironment<'_>) {
        if hit.is_def {
            return;
        }
        hit.matches.for_each_index(|ix| {
            (self.callback)(ix, hit.line, hit.column, env.inline_test);
        });
    }
}

const _: () = assert!(
    !<PositionSink<'static, fn(usize, usize, usize, bool)> as RawRefSink>::NEEDS_LINE_INDEX
);

/// 非 Definition 参照の件数のみ index 別に加算する sink。context を作らないため
/// NEEDS_LINE_INDEX=false で、呼び出し側の LineIndex 構築を省ける。
pub(crate) struct CountSink<'a> {
    pub(crate) counts: &'a mut [usize],
    pub(crate) inline_counts: Option<&'a [std::sync::atomic::AtomicUsize]>,
}

impl RawRefSink for CountSink<'_> {
    const NEEDS_LINE_INDEX: bool = false;
    const PUBLIC_OCCURRENCES: bool = false;
    // dead-code の参照カウント。フィールド名位置は同名関数への参照ではないと
    // 構造的に確定するので数えない (shorthand は述語から外したのでここでも残る)。
    const EXCLUDES_NON_CALLABLE_FIELDS: bool = true;

    const DEAD_CODE: bool = true;

    fn on_hit(&mut self, hit: RawRefHit<'_, '_>, env: &RefEnvironment<'_>) {
        if hit.is_def {
            return;
        }
        if env.inline_test
            && let Some(tests) = self.inline_counts
        {
            hit.matches.for_each_index(|ix| {
                tests[ix].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            });
        } else {
            hit.matches.for_each_index(|ix| self.counts[ix] += 1);
        }
    }
}

// count 経路 (CountSink) は context を作らないため LineIndex 不要 = false を
// コンパイル時に固定する。`run_ref_walk` は NEEDS_LINE_INDEX=false のとき
// `LineIndex::new` を呼ばない (`bool::then` の意味論) ので、この不変条件により
// count 経路で LineIndex / context String が一切生成されないことが保証される。
// 対照的に context を返す SymbolReferenceSink は LineIndex を必要とする。
const _: () = assert!(!<CountSink<'static> as RawRefSink>::NEEDS_LINE_INDEX);
const _: () = assert!(<SymbolReferenceSink<'static> as RawRefSink>::NEEDS_LINE_INDEX);

/// synthetic 参照源 (文字列セグメント由来) 共通の hit 送出。segment が対象シンボルに
/// 一致すれば `HitOrigin::Synthetic` の hit を sink に流す。各 source のループは
/// walk_refs 内にそのまま残し、この 1 関数で送出処理だけを共有する。
/// 確信度は参照源が決める (受け手の分からない参照源以外は ExactOwner)。
#[inline]
fn emit_synthetic_hit<M: RefMatcher, S: RawRefSink>(
    segment: &str,
    row: usize,
    column: usize,
    confidence: RefConfidence,
    matcher: &M,
    sink: &mut S,
    env: &RefEnvironment<'_>,
) {
    emit_segment_hit(
        segment,
        row,
        column,
        HitOrigin::Synthetic(confidence),
        matcher,
        sink,
        env,
    );
}

/// 文字列セグメント由来の hit を、発生源を指定して sink に流す。
#[inline]
fn emit_segment_hit<M: RefMatcher, S: RawRefSink>(
    segment: &str,
    row: usize,
    column: usize,
    origin: HitOrigin<'_>,
    matcher: &M,
    sink: &mut S,
    env: &RefEnvironment<'_>,
) {
    if let Some(matches) = matcher.segment_matches(segment) {
        sink.on_hit(
            RawRefHit {
                matches,
                origin,
                ancestors: &[],
                line: row,
                column,
                is_def: false,
            },
            env,
        );
    }
}

/// 1 ノード分の参照判定。「identifier → synthetic 源 (2)〜(8)」の順に照合し、
/// 一致するたび `sink.on_hit` を呼ぶ。
fn visit_ref_node<M: RefMatcher, S: RawRefSink>(
    node: Node<'_>,
    ancestors: &[Node<'_>],
    matcher: &M,
    sink: &mut S,
    env: &RefEnvironment<'_>,
    definition_kinds: &[&str],
) {
    let source = env.source;
    let lang_id = env.lang_id;

    // (1) identifier ノード。ガード順 (matches → struct field 除外 → ignored 除外) は
    //     旧 collect 経路と同一。is_def は sink 側で用途が分かれるため常に算出する
    //     (count は Definition を弾き、collect/visitor は kind に反映)。
    // extglob 回復ではノードが `name()` 全体を含むこともある。共通判定が返した
    // 名前だけを照合し、括弧を含む文字列で検索して取りこぼさない。
    let recovered_name = (node.kind() == "extglob_pattern")
        .then(|| {
            env.bash_declarations
                .binary_search_by_key(&node.start_byte(), |d| d.byte)
                .ok()
        })
        .flatten()
        .map(|ix| env.bash_declarations[ix].name.as_str());
    if (is_identifier_kind(node.kind()) || recovered_name.is_some()
        || (S::PUBLIC_OCCURRENCES && occurrence::additional_identifier(lang_id, node, ancestors))
        || (lang_id == LangId::Bash && node.kind() == "variable_name"))
        && let Some(text) = recovered_name.or_else(|| node.utf8_text(source).ok())
        && let Some(matches) = matcher.identifier_matches(node, text)
        && !(S::EXCLUDES_NON_CALLABLE_FIELDS
            && lang_id == LangId::Rust
            && is_rust_struct_field_non_callable(node))
        && !(S::DEAD_CODE && matches!(lang_id, LangId::C | LangId::Cpp)
            && super::definition::cpp::is_function_prototype(node, ancestors))
        // closure パラメータが同名を束縛していれば、その配下の識別子は外側シンボルの
        // 参照ではない (シャドーイング)。参照として数えると dead-code が fail-open する。
        && !(!S::PUBLIC_OCCURRENCES && lang_id == LangId::Rust
            && is_rust_closure_bound_identifier(node, ancestors, text, source, &env.rust_binding_cache))
        && !(lang_id == LangId::Rust
            && is_rust_cfg_condition_identifier(node, ancestors, source))
        && ((S::PUBLIC_OCCURRENCES && node.kind() == "shorthand_property_identifier_pattern")
            || !is_ignored_identifier_context(node, ancestors, lang_id))
    {
        let bash_role = (lang_id == LangId::Bash)
            .then(|| classify_bash_occurrence(node, source, &env.bash_declaration_cache))
            .flatten();
        if !S::PUBLIC_OCCURRENCES && bash_role.is_some_and(|role| role.is_variable()) {
            return;
        }
        let is_def = bash_role.map_or_else(
            || {
                is_definition_context(node, ancestors, definition_kinds, lang_id)
                    || (S::PUBLIC_OCCURRENCES
                        && occurrence::additional_definition(lang_id, node, ancestors))
            },
            |role| role.is_definition(S::PUBLIC_OCCURRENCES),
        );
        let pos = node.start_position();
        sink.on_hit(
            RawRefHit {
                matches,
                origin: HitOrigin::Identifier(node),
                ancestors,
                line: pos.row,
                column: pos.column,
                is_def,
            },
            env,
        );
    }

    let exact = RefConfidence::ExactOwner;

    if (S::PUBLIC_OCCURRENCES || (S::DEAD_CODE && lang_id == LangId::Ruby))
        && let Some((name, offset)) = occurrence::alias(lang_id, node, ancestors, source)
    {
        let pos = node.start_position();
        emit_synthetic_hit(
            &name,
            pos.row,
            pos.column + offset,
            exact,
            matcher,
            sink,
            env,
        );
    }

    // (2) Rust serde 属性文字列値
    for (seg, row, col) in rust_attr_string_ref_segments(node, source, lang_id) {
        emit_synthetic_hit(seg, row, col, exact, matcher, sink, env);
    }

    if lang_id == LangId::Rust && node.kind() == "token_tree" {
        for (name, byte) in super::definition::rust_format::captures(node, ancestors, source) {
            if !S::PUBLIC_OCCURRENCES
                && ancestors.iter().rev().any(|ancestor| {
                    ancestor.kind() == "closure_expression"
                        && ancestor
                            .child_by_field_name("parameters")
                            .is_some_and(|params| {
                                super::definition::rust::rust_pattern_binds_name(
                                    params,
                                    &name,
                                    source,
                                    &env.rust_binding_cache,
                                )
                            })
                })
            {
                continue;
            }
            // 件数だけの sink は座標を使わない。各キャプチャで全ソースを走査し直さない。
            let (row, col) = env
                .line_index
                .map_or((0, 0), |index| index.row_col(source.len(), byte));
            emit_segment_hit(
                &name,
                row,
                col,
                HitOrigin::RustFormatCapture(node),
                matcher,
                sink,
                env,
            );
        }
    }

    // (3) bash `trap '<handler>' SIG` の handler 文字列
    for (seg, row, col) in bash_trap_handler_ref_segments(node, source, lang_id) {
        emit_synthetic_hit(&seg, row, col, exact, matcher, sink, env);
    }

    // (4) PHPUnit DocBlock / attribute metadata
    for (seg, row, col) in phpunit_metadata_ref_segments(node, source, lang_id) {
        emit_synthetic_hit(&seg, row, col, exact, matcher, sink, env);
    }

    // (5) PHP callable array `[Foo::class, 'method']` / `[$this, 'method']` など。
    //     確信度は第1要素 (受け手) に応じて直接呼び出しと同じにする。
    if let Some((method, row, col, confidence)) =
        php_callable_array_method_segment(node, source, lang_id, &env.php_receivers)
    {
        emit_synthetic_hit(method, row, col, confidence, matcher, sink, env);
    }

    // (6) PHP 文字列 callable `'Class@method'` / `'Class::method'`
    if let Some((method, row, col)) = php_string_callable_method_segment(node, source, lang_id) {
        emit_synthetic_hit(method, row, col, exact, matcher, sink, env);
    }

    // (7) Ruby のシンボルリテラル `:name` / `%i[name]` / `:"name"`
    //     (`before_action :set_user` のようなメソッドの名指し) と値省略キー `{ name: }`
    // 公開検索のハッシュキーは値の有無にかかわらず (1) で返している。
    if !(S::PUBLIC_OCCURRENCES && node.kind() == "hash_key_symbol")
        && let Some((name, row, col)) = ruby_symbol_ref_segment(node, source, lang_id)
    {
        emit_synthetic_hit(name, row, col, exact, matcher, sink, env);
    }

    // (8) C/C++ のマクロ定義本体 (`#define CLAMP(v) clamp_impl(v)` の不透明テキスト)
    for (seg, row, col) in cpp_macro_body_ref_segments(node, source, lang_id) {
        emit_synthetic_hit(seg, row, col, exact, matcher, sink, env);
    }
}

/// Rust の外側属性は次の項目と兄弟になる。属性の子を通過しても同じ深さまで印を保つ。
#[derive(Default)]
struct InlineTests {
    marked_depth: Option<usize>,
    end: usize,
}

impl InlineTests {
    fn enter(&mut self, lang: LangId, node: Node<'_>, depth: usize, source: &[u8]) -> bool {
        if node.start_byte() < self.end {
            return true;
        }
        if lang == LangId::Zig {
            if node.kind() == "test_declaration" {
                self.end = node.end_byte();
                return true;
            }
            return false;
        }
        if lang != LangId::Rust || self.marked_depth.is_some_and(|d| d < depth) {
            return false;
        }
        if self.marked_depth.is_some_and(|d| d > depth) {
            self.marked_depth = None;
        }
        match node.kind() {
            "line_comment" | "block_comment" => {}
            "attribute_item" => {
                if let Some(attr) = node
                    .named_child(0)
                    .filter(|n| n.kind() == "attribute" && !n.has_error())
                    && let Some(name) = attr.named_child(0).and_then(|n| n.utf8_text(source).ok())
                    && ((name == "test" && attr.named_child_count() == 1)
                        || (name == "cfg" && crate::engine::rust_cfg::is_cfg_test(attr, source)))
                {
                    self.marked_depth = Some(depth);
                }
            }
            _ => {
                if self.marked_depth.take().is_some() && node.is_named() && !node.is_error() {
                    self.end = node.end_byte();
                    return true;
                }
            }
        }
        false
    }
}

/// 共通の前順走査で全ノードを判定し、根からの祖先列を持ち回す。
/// `Node::parent` の反復による深さの 2 乗の再探索を避け、保持量は深さに比例する。
/// 部分木の外の祖先も最初に補い、部分木を起点とする場合の判定を維持する。
fn walk_refs<M: RefMatcher, S: RawRefSink>(
    root: Node<'_>,
    matcher: &M,
    sink: &mut S,
    env: &mut RefEnvironment<'_>,
    definition_kinds: &[&str],
) {
    let mut tests = InlineTests::default();
    let mut ancestors = tree_walk::ancestors(root);
    let outer_depth = ancestors.len();
    let _: std::ops::ControlFlow<()> = walk_preorder(root, Children::All, |node, depth| {
        ancestors.truncate(outer_depth + depth);
        if S::DEAD_CODE && matches!(env.lang_id, LangId::Rust | LangId::Zig) {
            env.inline_test = tests.enter(env.lang_id, node, depth, env.source);
        }
        visit_ref_node(node, &ancestors, matcher, sink, env, definition_kinds);
        ancestors.push(node);
        std::ops::ControlFlow::Continue(Walk::Descend)
    });
}

/// walk_refs の呼び出しラッパー。sink が context を必要とする場合のみ LineIndex を
/// 構築する (count 経路では構築を完全に省く)。
pub(crate) fn run_ref_walk<M: RefMatcher, S: RawRefSink>(
    root: Node<'_>,
    source: &[u8],
    lang_id: LangId,
    definition_kinds: &[&str],
    matcher: &M,
    sink: &mut S,
) {
    let line_index = S::NEEDS_LINE_INDEX.then(|| LineIndex::new(source));
    let mut env = RefEnvironment {
        inline_test: false,
        source,
        line_index: line_index.as_ref(),
        last_line: std::cell::Cell::new(None),
        lang_id,
        rust_binding_cache: RustPatternBindingCache::default(),
        python_scope_index: std::cell::OnceCell::new(),
        rust_scope_index: std::cell::OnceCell::new(),
        js_occurrence_index: std::cell::OnceCell::new(),
        bash_declaration_cache: BashDeclarationCache::default(),
        // ERROR 回復が extglob とした宣言も全経路で保持する。count / visitor は
        // 未検証の出現を保守的に数え、refs の出力だけを unknown に分類する。
        bash_declarations: if lang_id == LangId::Bash {
            crate::engine::bash_parse_recovery::unparsed_declarations(root, source)
        } else {
            Vec::new()
        },
        php_receivers: PhpReceiverCache::default(),
    };
    walk_refs(root, matcher, sink, &mut env, definition_kinds);
}
