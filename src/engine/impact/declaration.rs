//! 宣言ヘッダ (関数 / メソッドの呼び出し契約) を AST から取り出し、変更前後で比べる。
//!
//! `signature.rs` の行ベースの検出は「関数名を含む `-` 行と `+` 行」同士しか比べない。
//! そのため次の 3 つを取りこぼし、呼び出し側を壊す変更が cross-file 検索から外れていた。
//!
//! 1. 複数行にまたがる引数リストの継続行だけの変更 (`+    b: u32,`)。関数名の行が
//!    変わらないので「本体だけの変更」と判定され、フィルタ 3 で落ちる。
//! 2. 名前より前の行だけの変更。C や C# で戻り値の型を前の行に置いた `int\ntotal(int a)` の
//!    型を変えても、1 と同じ理由で落ちる。
//! 3. 同じファイル内での移動 + シグネチャ変更。移動先の hunk は純追加なので
//!    `change_type` が `"added"` になり、フィルタ 6 で落ちる。
//!
//! どれも「変更前の同じ宣言」と比べれば判定できる。変更前のソースは diff を new 側へ
//! 逆適用して復元し (`diff::reconstruct_old_source`)、同じ識別 (名前 / 種別 / container)
//! の宣言のヘッダをトークン列で比較する。Rust の 1 行関数では本体が行比較に混ざるため、
//! 宣言が一意でヘッダが同じと証明できた場合だけ行比較の誤検出を取り消す。
//! TS/TSX も明示戻り型を持つ一意な root 関数の本体だけの変更を補正する。
//! その他の 1 行ヘッダでは行比較を優先し、ここは補完に徹する。

use std::collections::{HashMap, HashSet};

use tree_sitter::Node;

use crate::engine::callable_contract::{
    Side, UnchangedContracts, bound_function, declaration_body, declared_name, is_annotation,
};
use crate::engine::rust_signature::RustFileItems;
use crate::engine::type_contract::{self, HeaderChange, TypeHeader};
use crate::engine::{diff, parser, symbols};
use crate::language::LangId;
use crate::models::impact::{AffectedSymbol, SignatureChange};
use crate::models::symbol::{Symbol, SymbolKind};

use super::signature::SignatureLines;

mod adjacent_rust;
mod foreign;
mod imported_parameters;
pub(super) use adjacent_rust::compare_neighbors;
pub(super) use foreign::{ForeignChanges, unchanged_foreign_pointers};
mod ts_function_exports;
pub(super) use ts_function_exports::equivalent_function_exports;

/// 関数 / メソッド宣言の「呼び出し側から見える宣言ヘッダ」。
///
/// 範囲は名前ノードのある行の行頭から、本体の直前にある要素の終端まで。名前より前の行に
/// 書いた型や修飾子は `lead` に分ける (行ベースの検出は、名前を含む行を起点にするため)。
pub(super) struct DeclarationHeader {
    /// 名前ノードのある行 (0-indexed)。
    first_line: usize,
    /// 本体直前の要素の終端行 (0-indexed)。本体が無ければ宣言の終端行。
    last_line: usize,
    /// 比較用のトークン列。コメントと Rust の束縛側 `mut` を除き、閉じ括弧直前の末尾カンマを
    /// 落とす (書式の違いだけでシグネチャ変更にしない)。
    tokens: Vec<String>,
    /// 出力用のヘッダ文字列 (コメントを除き空白を畳んだもの)。
    display: String,
    lead: Option<Lead>,
    /// 本体の byte 範囲。Rust の行比較を取り消す際、ほかの変更が無い証拠に使う。
    body_bytes: Option<(usize, usize)>,
    /// 本体を含まないヘッダの範囲。整形だけの変更の外側が不変かを確かめる。
    header_bytes: (usize, usize),
    /// Rust の引数の束縛に付く `mut` の byte 範囲 (昇順)。本体だけの変更の証明で、
    /// 本体の外のバイト列を比べるときに除く。
    binding_mut_bytes: Vec<(usize, usize)>,
    /// 通常引数のパターンだけを消した Rust の契約。表示と従来の本体変更証明は変えない。
    rust_parameter_contract: Option<Vec<String>>,
    /// 関数自身の `const` を除いた Rust の宣言。`const` を足しただけかの証明に使う。
    rust_const_qualifier: Option<crate::engine::rust_signature::RustConstQualifier>,
}

/// 名前より前の行に書いた、戻り値の型・型引数・受け手・修飾子。注釈 (`@Override` /
/// `[[nodiscard]]` 等) は、付け外しをシグネチャ変更として扱わないので含めない。
struct Lead {
    /// 始まりの行 (0-indexed)。
    line: usize,
    tokens: Vec<String>,
    /// 本体の直前まで続けた、出力用のヘッダ文字列。
    display: String,
}

impl DeclarationHeader {
    fn is_multi_line(&self) -> bool {
        self.first_line != self.last_line
    }

    /// 名前より前の行に書いた部分に、追加行か削除位置があるか。
    fn lead_has_changes(&self, facts: &diff::ChangedLineFacts) -> bool {
        self.lead.as_ref().is_some_and(|lead| {
            (lead.line..self.first_line).any(|line| facts.added_lines.contains(&line))
                || facts
                    .deletion_gaps
                    .iter()
                    .any(|&gap| gap > lead.line && gap <= self.first_line)
        })
    }

    /// ヘッダの行範囲に追加行か削除位置があるか。
    ///
    /// 削除位置 (gap) は「削除の直後に来る new 側行」なので、`gap == first_line` は名前の行
    /// より前 (注釈行など) の削除を指し、ヘッダ内の変更ではない。
    fn has_changes(&self, facts: &diff::ChangedLineFacts) -> bool {
        (self.first_line..=self.last_line).any(|line| facts.added_lines.contains(&line))
            || facts
                .deletion_gaps
                .iter()
                .any(|&gap| gap > self.first_line && gap <= self.last_line)
    }

    fn same_contract(&self, other: &Self) -> bool {
        fn all(header: &DeclarationHeader) -> impl Iterator<Item = &String> {
            let lead = header.lead.iter().flat_map(|lead| &lead.tokens);
            lead.chain(&header.tokens)
        }
        all(self).eq(all(other))
    }

    /// 変更前後の表示。違いが名前より前の行にしか無いときだけ、その行から示す。
    fn displays(&self, new: &Self) -> (String, String) {
        let from_lead = self.tokens == new.tokens;
        let display = |header: &Self| match &header.lead {
            Some(lead) if from_lead => lead.display.clone(),
            _ => header.display.clone(),
        };
        (display(self), display(new))
    }

    /// 出力用のヘッダ文字列。
    pub(super) fn into_display(self) -> String {
        self.display
    }
}

/// シンボルの宣言ヘッダを取り出す。判定対象外の宣言や名前ノードが見つからない場合は `None`。
pub(super) fn declaration_header(
    root: Node<'_>,
    source: &[u8],
    symbol: &Symbol,
    lang_id: LangId,
) -> Option<DeclarationHeader> {
    let start = tree_sitter::Point {
        row: symbol.range.start.line,
        column: symbol.range.start.column,
    };
    let end = tree_sitter::Point {
        row: symbol.range.end.line,
        column: symbol.range.end.column,
    };
    let decl = root.descendant_for_point_range(start, end)?;
    header_of(decl, &symbol.name, source, lang_id)
}

/// 宣言 `decl` の、`name` の宣言ヘッダ。
pub(super) fn header_of(
    decl: Node<'_>,
    name: &str,
    source: &[u8],
    lang_id: LangId,
) -> Option<DeclarationHeader> {
    let body = declaration_body(decl, lang_id)?;
    let (header_end, last_line) = match body {
        Some(body) => {
            let before_body = body.prev_sibling()?;
            (before_body.end_byte(), before_body.end_position().row)
        }
        None => (decl.end_byte(), decl.end_position().row),
    };
    let body_id = body.map(|b| b.id());
    let body_bytes = body.map(|body| (body.start_byte(), body.end_byte()));

    if lang_id == LangId::Python {
        let display = crate::engine::python_signature::normalize_function_header(decl, source)?;
        return Some(DeclarationHeader {
            first_line: declared_name(lang_id, decl)?.start_position().row,
            last_line,
            tokens: vec![display.clone()],
            display,
            lead: None,
            body_bytes,
            header_bytes: (decl.start_byte(), header_end),
            binding_mut_bytes: Vec::new(),
            rust_parameter_contract: None,
            rust_const_qualifier: None,
        });
    }

    // 名前ノード: 本体の外にある、シンボル名と同じテキストを持つ最初の名前付き葉。
    let mut name_node = None;
    let mut leaves: Vec<Node<'_>> = Vec::new();
    // 注釈・属性の (開始, 終了)。重ならず、昇順。
    let mut annotations: Vec<(usize, usize)> = Vec::new();
    // (開始, 終了) のうち表示・比較から外す範囲 (コメント、Rust の束縛側 `mut`)。
    let mut omitted: Vec<(usize, usize)> = Vec::new();
    let mut binding_mut_bytes: Vec<(usize, usize)> = Vec::new();
    let mut cursor = decl.walk();
    let mut descend = true;
    loop {
        let node = cursor.node();
        let omitted_token = is_omitted_token(node, lang_id);
        let skip_subtree = Some(node.id()) == body_id || omitted_token;
        if omitted_token {
            omitted.push((node.start_byte(), node.end_byte()));
            if crate::engine::rust_signature::is_rust_binding_mut(node) {
                binding_mut_bytes.push((node.start_byte(), node.end_byte()));
            }
        }
        if !skip_subtree && node.child_count() == 0 {
            if name_node.is_none() && node.is_named() && node.utf8_text(source).ok() == Some(name) {
                name_node = Some(node);
            }
            leaves.push(node);
        }
        if descend
            && is_annotation(lang_id, node.kind())
            && annotations
                .last()
                .is_none_or(|&(_, end)| end <= node.start_byte())
        {
            annotations.push((node.start_byte(), node.end_byte()));
        }
        if descend && !skip_subtree && cursor.goto_first_child() {
            continue;
        }
        if cursor.goto_next_sibling() {
            descend = true;
            continue;
        }
        if !cursor.goto_parent() || cursor.node().id() == decl.id() {
            break;
        }
        descend = false;
    }
    // `export default (value) => value` のように名前の無い関数は、宣言の先頭から比べる。
    let name_node = name_node.or_else(|| {
        let first = leaves.first().copied();
        first.filter(|_| bound_function(decl, lang_id).is_some())
    })?;
    let first_line = name_node.start_position().row;
    let line_start = source[..name_node.start_byte()]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |pos| pos + 1);
    if header_end < line_start {
        return None;
    }

    let mut tokens: Vec<String> = leaves
        .iter()
        .filter(|leaf| leaf.start_byte() >= line_start && leaf.end_byte() <= header_end)
        .filter_map(|leaf| leaf.utf8_text(source).ok().map(str::to_string))
        .collect();
    if lang_id != LangId::Rust {
        drop_trailing_commas(&mut tokens);
    }
    let display = header_display(source, line_start, header_end, &omitted);
    leaves.truncate(leaves.partition_point(|leaf| leaf.start_byte() < line_start));
    annotations.retain(|&(start, _)| start < line_start);
    leaves.retain(|leaf| {
        let next = annotations.partition_point(|&(start, _)| start <= leaf.start_byte());
        next == 0 || annotations[next - 1].1 < leaf.end_byte()
    });
    omitted.append(&mut annotations);
    let lead = leaves.first().map(|first| {
        let mut lead_tokens: Vec<String> = leaves
            .iter()
            .filter_map(|leaf| leaf.utf8_text(source).ok().map(str::to_string))
            .collect();
        if lang_id != LangId::Rust {
            drop_trailing_commas(&mut lead_tokens);
            // 閉じ括弧が名前の行にある (Go の `func (\n\tr Rect,\n) Area()`)。
            if tokens.first().is_some_and(|token| token == ")")
                && lead_tokens.last().is_some_and(|token| token == ",")
            {
                lead_tokens.pop();
            }
        }
        Lead {
            line: first.start_position().row,
            tokens: lead_tokens,
            display: header_display(source, first.start_byte(), header_end, &omitted),
        }
    });

    Some(DeclarationHeader {
        first_line,
        last_line,
        tokens,
        display,
        lead,
        body_bytes,
        header_bytes: (decl.start_byte(), header_end),
        binding_mut_bytes,
        rust_parameter_contract: (lang_id == LangId::Rust)
            .then(|| crate::engine::rust_signature::rust_parameter_pattern_contract(decl, source))
            .flatten(),
        rust_const_qualifier: (lang_id == LangId::Rust)
            .then(|| crate::engine::rust_signature::rust_const_qualifier(decl, source))
            .flatten(),
    })
}

/// 比較・表示から外すトークンか。コメント類 (`is_extra`) と、Rust の引数の束縛側 `mut`
/// (`mut x: T`・`mut self`・`(mut a, b)` などの `mut` は本体側の束縛指定で呼び出し契約では
/// ない。行ベースの検出と API 差分も `rust_signature::is_rust_binding_mut` で同じものを除く)。
fn is_omitted_token(node: Node<'_>, lang_id: LangId) -> bool {
    // 読み取れない語 (マクロの後の型など) も extra になるが、見出しに書いた字句なので残す。
    (node.is_extra() && !node.is_error())
        || (lang_id == LangId::Rust
            && (crate::engine::rust_signature::is_rust_binding_mut(node)
                || crate::engine::rust_signature::is_rust_list_trailing_comma(node)))
}

/// `bytes` (ファイル先頭からの範囲) から、引数の束縛に付く `mut` とその直後の空白を除く。
/// `ranges` はファイル先頭からの byte 範囲で昇順。
fn without_binding_muts(bytes: &[u8], ranges: &[(usize, usize)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut cursor = 0;
    for &(start, end) in ranges {
        if start < cursor || end > bytes.len() {
            continue;
        }
        out.extend_from_slice(&bytes[cursor..start]);
        let mut next = end;
        while next < bytes.len() && bytes[next].is_ascii_whitespace() {
            next += 1;
        }
        cursor = next;
    }
    out.extend_from_slice(&bytes[cursor..]);
    out
}

/// 閉じ括弧の直前にある末尾カンマを落とす (`(a, b,)` と `(a, b)` を同じ契約として扱う)。
fn drop_trailing_commas(tokens: &mut Vec<String>) {
    let mut out: Vec<String> = Vec::with_capacity(tokens.len());
    for token in tokens.drain(..) {
        if matches!(token.as_str(), ")" | "]" | ">" | "}")
            && out.last().is_some_and(|prev| prev == ",")
        {
            out.pop();
        }
        out.push(token);
    }
    *tokens = out;
}

/// ヘッダの表示用文字列。除外範囲を空白に置き換え、空白を畳み、括弧の内側の空白と
/// 閉じ括弧直前の末尾カンマを落とす (`fn f(\n    a: u32,\n)` → `fn f(a: u32)`)。
fn header_display(source: &[u8], start: usize, end: usize, omitted: &[(usize, usize)]) -> String {
    let mut bytes: Vec<u8> = source[start..end].to_vec();
    for &(s, e) in omitted {
        if s >= start && e <= end {
            bytes[s - start..e - start].fill(b' ');
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let collapsed: Vec<char> = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .collect();
    let mut out = String::with_capacity(collapsed.len());
    for (i, &c) in collapsed.iter().enumerate() {
        if c == ' '
            && (out.ends_with(['(', '['])
                || collapsed
                    .get(i + 1)
                    .is_some_and(|next| matches!(next, ')' | ']' | ',')))
        {
            continue;
        }
        if matches!(c, ')' | ']') && out.ends_with(',') {
            out.pop();
        }
        out.push(c);
    }
    out
}

/// Pass 1 の 1 ファイル分の入力。
pub(super) struct DeclarationChangeInput<'a> {
    /// 対象ファイルの diff 区間。
    pub(super) file_diff: &'a str,
    pub(super) complete_single_file_diff: bool,
    pub(super) file_path: &'a str,
    pub(super) old_file_path: &'a str,
    pub(super) syms: &'a [Symbol],
    pub(super) hunks: super::HunkIndex<'a>,
    pub(super) root: Node<'a>,
    /// new 側のソース (`--staged` では index の内容)。
    pub(super) source: &'a [u8],
    pub(super) lang_id: LangId,
    pub(super) facts: &'a diff::ChangedLineFacts,
    pub(super) reexport_moves: &'a super::ReexportMoveIndex,
}

/// 復元した変更前ソースの解析結果。
struct OldSide {
    source: Vec<u8>,
    tree: tree_sitter::Tree,
    symbols: Vec<Symbol>,
    removed_lines: HashSet<usize>,
}

/// 型を宣言するシンボルか。Zig の型は、変数に入れる。
fn is_type(lang: LangId, symbol: &Symbol) -> bool {
    match symbol.kind {
        SymbolKind::Class
        | SymbolKind::Enum
        | SymbolKind::Interface
        | SymbolKind::Struct
        | SymbolKind::Trait
        | SymbolKind::Union => true,
        SymbolKind::Constant | SymbolKind::Variable => lang == LangId::Zig,
        SymbolKind::Type => lang == LangId::Go,
        _ => false,
    }
}

/// 名前と囲む型 → 型の宣言。同じ名前のものがいくつかあれば `None`。
type Types<'a> = HashMap<(&'a str, Option<&'a str>), Option<&'a Symbol>>;

fn unique_types(lang: LangId, symbols: &[Symbol]) -> Types<'_> {
    let mut index = HashMap::new();
    for symbol in symbols.iter().filter(|symbol| is_type(lang, symbol)) {
        index
            .entry((symbol.name.as_str(), symbol.container.as_deref()))
            .and_modify(|slot| *slot = None)
            .or_insert(Some(symbol));
    }
    index
}

fn type_header<'t>(
    lang: LangId,
    root: Node<'t>,
    source: &'t [u8],
    symbol: &Symbol,
) -> Option<TypeHeader<'t>> {
    let (start, end) = (&symbol.range.start, &symbol.range.end);
    let range = (
        tree_sitter::Point::new(start.line, start.column),
        tree_sitter::Point::new(end.line, end.column),
    );
    type_contract::header(lang, root, source, range)
}

/// 変更前ソースは必要になったときだけ 1 度復元する (多くのファイルでは使わない)。
#[derive(Default)]
pub(super) struct LazyOldSide(std::cell::OnceCell<Option<OldSide>>);

impl LazyOldSide {
    pub(super) fn changed_constructors(
        &self,
        input: &DeclarationChangeInput<'_>,
    ) -> Vec<(String, super::java_constructors::Arity)> {
        if input.lang_id == LangId::Java
            && let Some(old) = self.get(input)
        {
            let mut changes = super::java_constructors::changes(
                old.tree.root_node(),
                &old.source,
                input.root,
                input.source,
            );
            let names = changes.iter().map(|(name, _)| name.clone()).collect();
            let unchanged = self.unchanged_contracts(input, &names);
            changes.retain(|(name, _)| !unchanged.contains_name(name));
            return changes;
        }
        Vec::new()
    }

    /// `names` の宣言のうち、見出しを書き換えても、呼び出し方と戻り値の契約が同じもの。
    fn unchanged_contracts(
        &self,
        input: &DeclarationChangeInput<'_>,
        names: &HashSet<String>,
    ) -> UnchangedContracts {
        // パスが変わると、同じ字面の型や import が別のものを指しうる。
        if names.is_empty() || input.old_file_path != input.file_path {
            return UnchangedContracts::default();
        }
        let Some(old) = self.get(input) else {
            return UnchangedContracts::default();
        };
        UnchangedContracts::compare(
            input.lang_id,
            Side {
                root: old.tree.root_node(),
                source: &old.source,
                symbols: &old.symbols,
            },
            Side {
                root: input.root,
                source: input.source,
                symbols: input.syms,
            },
            &names.iter().map(String::as_str).collect(),
        )
    }

    /// 引数の並びを変えたコンストラクター (Java は [`Self::changed_constructors`])。
    pub(super) fn constructor_changes(
        &self,
        input: &DeclarationChangeInput<'_>,
    ) -> Vec<super::constructors::Change> {
        super::constructors::changes(input, || {
            let old = self.get(input)?;
            Some((old.tree.root_node(), old.source.as_slice()))
        })
    }

    /// 引数の並びを変えた関数。
    pub(super) fn callable_changes(
        &self,
        input: &DeclarationChangeInput<'_>,
        affected: &[AffectedSymbol],
        hidden: &HashSet<(usize, usize)>,
    ) -> Vec<super::stale_calls::Change> {
        super::stale_calls::changes(input, affected, hidden, || {
            let old = self.get(input)?;
            Some((old.tree.root_node(), old.source.as_slice()))
        })
    }

    /// `symbol` の参照を、生成の呼び出しと一緒に引数で確かめるか。変更前を復元できなければ、名前で探す。
    pub(super) fn checks_constructor_arguments(
        &self,
        input: &DeclarationChangeInput<'_>,
        symbol: &Symbol,
        symbols: &[Symbol],
    ) -> bool {
        super::constructors::is_checked_by_arguments(input.lang_id, symbol, symbols)
            && self.get(input).is_some()
    }

    /// 見出しを旧新で比べられた型の、宣言の始まり → 使う側に響く変更か。主コンストラクターの引数だけの変更は、
    /// `constructors` が作る所を確かめるので、響かないものに数える。
    pub(super) fn type_changes(
        &self,
        input: &DeclarationChangeInput<'_>,
    ) -> HashMap<tree_sitter::Point, bool> {
        let mut changes = HashMap::new();
        // Java は、公開範囲と合わせて `java_type_changes` が決める。
        if input.lang_id == LangId::Java || input.old_file_path != input.file_path {
            return changes;
        }
        if !input
            .syms
            .iter()
            .any(|symbol| is_type(input.lang_id, symbol))
        {
            return changes;
        }
        let Some(old) = self.get(input) else {
            return changes;
        };
        let old_root = old.tree.root_node();
        let previous = unique_types(input.lang_id, &old.symbols);
        for (key, new) in unique_types(input.lang_id, input.syms) {
            let (Some(new), Some(Some(before))) = (new, previous.get(&key)) else {
                continue;
            };
            let old = type_header(input.lang_id, old_root, &old.source, before);
            let current = type_header(input.lang_id, input.root, input.source, new);
            let Some((old, current)) = old.zip(current) else {
                continue;
            };
            let start = tree_sitter::Point::new(new.range.start.line, new.range.start.column);
            match old.compare(&current) {
                HeaderChange::Same | HeaderChange::Compatible | HeaderChange::Constructor => {
                    changes.insert(start, false);
                }
                HeaderChange::Breaking => {
                    changes.insert(start, true);
                }
                HeaderChange::Unknown => {}
            }
        }
        changes
    }

    /// 型名が変更行に現れない場合も、旧新の宣言が一意ならヘッダ全体で伝播を判定する。
    pub(super) fn java_type_changes(
        &self,
        input: &DeclarationChangeInput<'_>,
    ) -> HashMap<tree_sitter::Point, bool> {
        let mut changes = HashMap::new();
        if input.lang_id != LangId::Java || input.root.has_error() {
            return changes;
        }
        let Some(old) = self
            .get(input)
            .filter(|old| !old.tree.root_node().has_error())
        else {
            return changes;
        };
        let previous = unique_types(LangId::Java, &old.symbols);
        let old_root = old.tree.root_node();
        for (key, current) in unique_types(LangId::Java, input.syms) {
            let (Some(new), Some(Some(before))) = (current, previous.get(&key)) else {
                continue;
            };
            if let Some(a) = symbols::java_type_header(old_root, &old.source, before)
                && let Some(b) = symbols::java_type_header(input.root, input.source, new)
            {
                let pos = tree_sitter::Point::new(new.range.start.line, new.range.start.column);
                let exported = |root, source, s: &Symbol| {
                    symbols::is_symbol_exported(root, source, LangId::Java, s.identity_range())
                };
                let headers = type_header(LangId::Java, old_root, &old.source, before)
                    .zip(type_header(LangId::Java, input.root, input.source, new));
                let is_harmless = headers.is_some_and(|(old, new)| {
                    !matches!(
                        old.compare(&new),
                        HeaderChange::Breaking | HeaderChange::Unknown
                    )
                });
                changes.insert(
                    pos,
                    a != b
                        && !is_harmless
                        && (exported(old_root, &old.source, before)
                            || exported(input.root, input.source, new)),
                );
            }
        }
        changes
    }

    /// 同名メソッドの旧新の変更行が指す所有型を照合する。別の型の呼び出しを
    /// 除けるのは、両側でその型自身に無条件の &self メソッドがある場合だけ。
    pub(super) fn changed_receivers(
        &self,
        input: &DeclarationChangeInput<'_>,
        wanted: &HashSet<&str>,
    ) -> HashMap<String, PrivateMethodOwner> {
        fn side(
            root: Node<'_>,
            source: &[u8],
            symbols: &[Symbol],
            lines: &HashSet<usize>,
            wanted: &HashSet<&str>,
        ) -> HashMap<String, PrivateMethodOwner> {
            let mut changed_lines: Vec<_> = lines.iter().copied().collect();
            changed_lines.sort_unstable();
            let nominal: HashSet<_> = super::rust_owner_alias::items_with_attributes(
                root.named_children(&mut root.walk()),
            )
            .filter(|(item, attr)| {
                !attr && matches!(item.kind(), "struct_item" | "enum_item" | "union_item")
            })
            .filter_map(|(item, _)| item.child_by_field_name("name")?.utf8_text(source).ok())
            .collect();
            let mut groups = HashMap::<&str, Option<PrivateMethodOwner>>::new();
            for symbol in symbols {
                let name = symbol.name.trim_start_matches("r#");
                if !wanted.contains(name) {
                    continue;
                }
                let entry = groups.entry(name).or_insert_with(|| {
                    Some(PrivateMethodOwner {
                        names: Default::default(),
                        peers: Some(HashSet::new()),
                        unconditional: true,
                    })
                });
                let Some(group) = entry else { continue };
                let start = changed_lines.partition_point(|&line| line < symbol.range.start.line);
                let touched = changed_lines
                    .get(start)
                    .is_some_and(|&line| line <= symbol.range.end.line);
                let owner = rust_private_inherent_method(root, source, symbol);
                if touched {
                    let Some(owner) = owner else {
                        *entry = None;
                        continue;
                    };
                    group.unconditional &= owner.unconditional
                        && owner.names.iter().all(|ty| nominal.contains(ty.as_str()));
                    group.names.extend(owner.names);
                } else if owner.is_some_and(|o| o.unconditional)
                    && let Some((method, ty)) = rust_inherent_method(root, source, symbol)
                    && nominal.contains(ty)
                    && let Some(implementation) = method.parent().and_then(|body| body.parent())
                    && let Some(receiver) = method
                        .child_by_field_name("parameters")
                        .and_then(|p| p.named_child(0))
                    && receiver.kind() == "self_parameter"
                    && receiver.utf8_text(source) == Ok("&self")
                    && method.child_by_field_name("type_parameters").is_none()
                    && [method, implementation].iter().all(|n| {
                        !n.named_children(&mut n.walk())
                            .any(|child| child.kind() == "where_clause")
                    })
                    && let Some(peers) = &mut group.peers
                {
                    peers.insert(ty.to_owned());
                }
            }
            groups
                .into_iter()
                .filter_map(|(name, group)| {
                    let mut group = group?;
                    group.names.sort_unstable();
                    group.names.dedup();
                    (!group.names.is_empty()).then(|| (name.to_owned(), group))
                })
                .collect()
        }
        let Some(old) = self.get(input) else {
            return HashMap::new();
        };
        let mut new = side(
            input.root,
            input.source,
            input.syms,
            &input.facts.added_lines,
            wanted,
        );
        let before = side(
            old.tree.root_node(),
            &old.source,
            &old.symbols,
            &old.removed_lines,
            wanted,
        );
        new.retain(|name, group| {
            let Some(old) = before.get(name) else {
                return false;
            };
            group.unconditional &= old.unconditional;
            if let Some(peers) = &mut group.peers {
                peers.retain(|p| {
                    !group.names.contains(p)
                        && old.peers.as_ref().is_some_and(|old| old.contains(p))
                });
            }
            old.names == group.names
        });
        new
    }

    pub(super) fn unchanged_independent_calls<'p>(
        &self,
        input: &DeclarationChangeInput<'_>,
        owners: &HashMap<String, PrivateMethodOwner>,
        free: &HashSet<&str>,
        project: impl Fn() -> Option<&'p super::rust_receivers::Project<'p>>,
    ) -> HashSet<tree_sitter::Point> {
        let Some(old) = self.get(input) else {
            return HashSet::new();
        };
        // 呼び出しの照合は raw identifier を正規化する。同じ綴りの別宣言があれば
        // その呼び出しまで除かない (private owner の索引自体は宣言の綴りを保つ)。
        let mut owners = owners.clone();
        for symbol in input.syms.iter().chain(&old.symbols) {
            if let Some(normalized) = symbol.name.strip_prefix("r#") {
                owners.remove(normalized);
            }
        }
        let methods = owners.values().any(|owner| owner.unconditional);
        let independent = |root: tree_sitter::Node<'_>, source: &[u8], old| {
            let mut calls = if free.is_empty() {
                HashSet::new()
            } else {
                super::rust_receivers::independent_free_calls(
                    root,
                    source,
                    free,
                    input.file_path,
                    &project,
                )
            };
            if methods {
                calls.extend(super::rust_receivers::independent_calls(
                    root,
                    source,
                    &owners,
                    input.file_path,
                    old,
                    &project,
                ));
            }
            calls
        };
        let new_calls = independent(input.root, input.source, false);
        if new_calls.is_empty() {
            return new_calls;
        }
        let old_root = old.tree.root_node();
        let old_calls = independent(old_root, &old.source, true);
        let old_rows =
            (0..=old_root.end_position().row).filter(|line| !old.removed_lines.contains(line));
        let new_rows = (0..=input.root.end_position().row)
            .filter(|line| !input.facts.added_lines.contains(line));
        let mut rows = new_rows.zip(old_rows).peekable();
        let mut calls: Vec<_> = new_calls.into_iter().collect();
        calls.sort_unstable();
        calls
            .into_iter()
            .filter(|point| {
                while rows.peek().is_some_and(|(new, _)| *new < point.row) {
                    rows.next();
                }
                rows.peek().is_some_and(|&(new, old)| {
                    new == point.row
                        && old_calls.contains(&tree_sitter::Point::new(old, point.column))
                })
            })
            .collect()
    }

    /// 変更前の構文木の根・ソース・シンボル。復元できなければ `None`。
    pub(super) fn declarations(
        &self,
        input: &DeclarationChangeInput<'_>,
    ) -> Option<(Node<'_>, &[u8], &[Symbol])> {
        let old = self.get(input)?;
        Some((old.tree.root_node(), &old.source, &old.symbols))
    }

    fn get(&self, input: &DeclarationChangeInput<'_>) -> Option<&OldSide> {
        self.0.get_or_init(|| build_old_side(input)).as_ref()
    }
}

fn build_old_side(input: &DeclarationChangeInput<'_>) -> Option<OldSide> {
    let reconstructed =
        diff::reconstruct_old_source(input.file_diff, input.file_path, input.source)?;
    let tree = parser::parse_source(&reconstructed.source, input.lang_id).ok()?;
    let symbols =
        symbols::extract_symbols(tree.root_node(), &reconstructed.source, input.lang_id).ok()?;
    Some(OldSide {
        source: reconstructed.source,
        tree,
        symbols,
        removed_lines: reconstructed.removed_lines,
    })
}

/// 名前 / 種別 / container が同じ (= 同じ宣言の変更前後とみなせる) か。
fn same_identity(a: &Symbol, b: &Symbol) -> bool {
    a.name == b.name && a.kind == b.kind && a.container == b.container
}

/// ファイル直下の旧側 use が束縛する名前を一度だけ索引化する。
/// 非公開の glob は、そのモジュールの中で以前の束縛が使われ得る場合だけ追加判定を妨げる。
fn collect_old_rust_use_bindings(
    root: Node<'_>,
    source: &[u8],
    names: &mut HashSet<String>,
    uncertain: &mut bool,
) -> bool {
    let mut private_glob = false;
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        if child.kind() == "use_declaration" {
            if let Some(argument) = child.child_by_field_name("argument") {
                if collect_rust_use_tree_bindings(argument, source, names, uncertain) {
                    // 親や crate 内を起点とする glob は、ほかの変更ファイルからも束縛が届き得る。
                    if child
                        .named_children(&mut child.walk())
                        .any(|n| n.kind() == "visibility_modifier")
                        || crate::engine::tree_walk::any_node(
                            argument,
                            crate::engine::tree_walk::Children::Named,
                            |node| matches!(node.kind(), "super" | "self" | "crate"),
                        )
                    {
                        *uncertain = true;
                    } else {
                        private_glob = true;
                    }
                }
            } else {
                *uncertain = true;
            }
        }
    }
    private_glob
}

/// 入れ子の module / impl 内の宣言は旧側の束縛スコープを確定できないため保留する。
pub(super) fn is_rust_file_root_symbol(root: Node<'_>, symbol: &Symbol) -> bool {
    let start = tree_sitter::Point::new(symbol.range.start.line, symbol.range.start.column);
    let Some(mut node) = root.named_descendant_for_point_range(start, start) else {
        return false;
    };
    while let Some(parent) = node.parent() {
        if parent.id() == root.id() {
            return node.start_position() == start;
        }
        node = parent;
    }
    false
}

#[derive(Clone, Debug)]
pub(super) struct PrivateMethodOwner {
    pub(super) names: smallvec::SmallVec<[String; 1]>,
    /// 同名メソッドが複数ある場合に、別の受け手で優先する無条件の宣言。
    pub(super) peers: Option<HashSet<String>>,
    /// 呼び出し側の型パスで所有元を証明できる、属性と型引数のない impl のメソッド。
    pub(super) unconditional: bool,
}

/// ファイル直下の private inherent メソッドの所有型を取得する。
pub(super) fn rust_private_inherent_method(
    root: Node<'_>,
    source: &[u8],
    symbol: &Symbol,
) -> Option<PrivateMethodOwner> {
    if !matches!(symbol.kind, SymbolKind::Function | SymbolKind::Method) {
        return None;
    }
    let mut method = super::descendant_for_range(root, &symbol.range)?;
    while method.kind() != "function_item" {
        method = method.parent()?;
    }
    if method.child_by_field_name("name")?.utf8_text(source).ok()? != symbol.name {
        return None;
    }
    let mut cursor = method.walk();
    if method
        .named_children(&mut cursor)
        .any(|child| child.kind() == "visibility_modifier")
    {
        return None;
    }
    let body = method.parent()?;
    if body.kind() != "declaration_list" {
        return None;
    }
    let impl_item = body.parent()?;
    if impl_item.kind() != "impl_item"
        || impl_item.parent()?.id() != root.id()
        || impl_item.child_by_field_name("trait").is_some()
    {
        return None;
    }
    let owner = impl_item.child_by_field_name("type")?;
    let inner_attribute = |scope: Node<'_>| {
        let mut cursor = scope.walk();
        scope
            .named_children(&mut cursor)
            .find(|child| !matches!(child.kind(), "line_comment" | "block_comment"))
            .is_some_and(|child| child.kind() == "inner_attribute_item")
    };
    let unconditional = !root.has_error()
        && owner.kind() == "type_identifier"
        && impl_item.child_by_field_name("type_parameters").is_none()
        && !super::rust_path_owner::has_attribute_prefix(impl_item)
        && !super::rust_path_owner::has_attribute_prefix(method)
        && !inner_attribute(body)
        && !inner_attribute(method.child_by_field_name("body")?);
    let owner = if owner.kind() == "generic_type" {
        owner.named_child(0)?
    } else {
        owner
    };
    (owner.kind() == "type_identifier").then_some(())?;
    Some(PrivateMethodOwner {
        names: smallvec::smallvec![owner.utf8_text(source).ok()?.to_owned()],
        peers: None,
        unconditional,
    })
}

/// inherent impl (trait の無い `impl`) の直下のメソッドなら、所有型の名前
/// を返す。修飾した型や別名は所有元を確定できない。
pub(super) fn rust_inherent_method_owner<'a>(
    root: Node<'_>,
    source: &'a [u8],
    symbol: &Symbol,
) -> Option<&'a str> {
    rust_inherent_method(root, source, symbol).map(|(_, owner)| owner)
}

fn rust_inherent_method<'tree, 'src>(
    root: Node<'tree>,
    source: &'src [u8],
    symbol: &Symbol,
) -> Option<(Node<'tree>, &'src str)> {
    let (method, implementation, owner) = inherent_method_site(root, source, symbol)?;
    ordinary_inherent_method(root, method, implementation).then_some((method, owner))
}

fn ordinary_inherent_method(root: Node<'_>, method: Node<'_>, implementation: Node<'_>) -> bool {
    implementation.parent() == Some(root)
        && !super::rust_path_owner::has_attribute_prefix(implementation)
        && !super::rust_path_owner::has_attribute_prefix(method)
}

fn inherent_method_site<'tree, 'src>(
    root: Node<'tree>,
    source: &'src [u8],
    symbol: &Symbol,
) -> Option<(Node<'tree>, Node<'tree>, &'src str)> {
    if !matches!(symbol.kind, SymbolKind::Function | SymbolKind::Method) {
        return None;
    }
    let method = super::descendant_for_range(root, &symbol.range)?;
    if method.kind() != "function_item"
        || method
            .child_by_field_name("name")
            .and_then(|name| name.utf8_text(source).ok())
            != Some(symbol.name.as_str())
    {
        return None;
    }
    let body = method
        .parent()
        .filter(|node| node.kind() == "declaration_list")?;
    let implementation = body.parent().filter(|node| node.kind() == "impl_item")?;
    if implementation.child_by_field_name("trait").is_some() {
        return None;
    }
    let owner = implementation.child_by_field_name("type")?;
    let owner = if owner.kind() == "generic_type" {
        owner.child_by_field_name("type")?
    } else {
        owner
    };
    (owner.kind() == "type_identifier").then_some((
        method,
        implementation,
        owner.utf8_text(source).ok()?,
    ))
}

/// マクロや属性を介さず、通常の引数だけを持つ inherent 関連関数。
fn rust_receiverless_parameters<'tree>(
    root: Node<'tree>,
    source: &[u8],
    symbol: &Symbol,
    attributes: &std::cell::OnceCell<super::rust_macro_site::OpaqueAttributeScopes>,
) -> Option<Node<'tree>> {
    let (method, _) = rust_inherent_method(root, source, symbol)?;
    let params = method.child_by_field_name("parameters")?;
    let mut cursor = params.walk();
    let ordinary = params.named_children(&mut cursor).all(|param| {
        matches!(param.kind(), "line_comment" | "block_comment")
            || (param.kind() == "parameter"
                && param
                    .child_by_field_name("pattern")
                    .is_some_and(|pattern| matches!(pattern.kind(), "identifier" | "_")))
    });
    (ordinary
        && !attributes
            .get_or_init(|| super::rust_macro_site::OpaqueAttributeScopes::build(root, source))
            .contains(method))
    .then_some(params)
}

/// ファイル直下の inherent impl に直接属する、実体のあるメソッドだけを追加候補にする。
/// owner の綴りから型の同一性は証明しない。旧側の同名項目は別途すべて保留する。
fn rust_is_root_inherent_method(root: Node<'_>, source: &[u8], symbol: &Symbol) -> bool {
    if !matches!(symbol.kind, SymbolKind::Function | SymbolKind::Method) {
        return false;
    }
    let Some(method) = super::descendant_for_range(root, &symbol.range) else {
        return false;
    };
    if method.kind() != "function_item"
        || method
            .child_by_field_name("name")
            .and_then(|name| name.utf8_text(source).ok())
            != Some(symbol.name.as_str())
    {
        return false;
    }
    let Some(body) = method
        .parent()
        .filter(|node| node.kind() == "declaration_list")
    else {
        return false;
    };
    let Some(implementation) = body.parent().filter(|node| node.kind() == "impl_item") else {
        return false;
    };
    implementation
        .parent()
        .is_some_and(|parent| parent.id() == root.id())
        && implementation.child_by_field_name("trait").is_none()
        && implementation
            .child_by_field_name("type")
            .is_some_and(|owner| {
                let owner = if owner.kind() == "generic_type" {
                    owner.child_by_field_name("type")
                } else {
                    Some(owner)
                };
                owner.is_some_and(|owner| owner.kind() == "type_identifier")
            })
}

/// ファイルに、名前を明示せずに項目を生み得る構文があるか (Issue #298)。項目の位置のマクロの呼び出し
/// (`include!` を含む) と、名前を生まないと分かっている組み込みの属性 (`safe_attribute`) でない
/// 属性 (手続きマクロかもしれない)。関数の本体の中のマクロの呼び出しは、ファイル直下の項目を生まない。
fn may_generate_items(root: Node<'_>, source: &[u8]) -> bool {
    use crate::engine::tree_walk::{Children, Walk, walk_preorder};
    use std::ops::ControlFlow;
    walk_preorder(root, Children::Named, |node, _| {
        // 項目の位置の `name!(..);` は `expression_statement` に包まれることもある。
        let item_scope = |node: Node<'_>| {
            node.parent()
                .is_some_and(|parent| matches!(parent.kind(), "source_file" | "declaration_list"))
        };
        let item_macro = node.kind() == "macro_invocation"
            && (item_scope(node)
                || node.parent().is_some_and(|parent| {
                    parent.kind() == "expression_statement" && item_scope(parent)
                }));
        let unknown_attribute = matches!(node.kind(), "attribute_item" | "inner_attribute_item")
            && super::rust_std_origin::safe_attribute(node, source).is_none();
        if item_macro || unknown_attribute {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(Walk::Descend)
    })
    .is_break()
}

/// 生成・条件付き項目と名前の正規化を解決せず、明示された関数/関連項目名だけを集める。
fn rust_explicit_method_bindings(root: Node<'_>, source: &[u8]) -> Option<HashSet<String>> {
    use crate::engine::tree_walk::{Children, Walk, walk_preorder};
    use std::ops::ControlFlow;
    let mut names = HashSet::new();
    let result = walk_preorder(root, Children::Named, |node, _| {
        if matches!(
            node.kind(),
            "macro_invocation"
                | "macro_definition"
                | "attribute_item"
                | "inner_attribute_item"
                | "extern_crate_declaration"
        ) {
            return ControlFlow::Break(());
        }
        if matches!(
            node.kind(),
            "function_item"
                | "function_signature_item"
                | "const_item"
                | "static_item"
                | "type_item"
        ) {
            let Some(name) = node
                .child_by_field_name("name")
                .and_then(|name| name.utf8_text(source).ok())
            else {
                return ControlFlow::Break(());
            };
            // NFC が異なる綴りの同名を除外したという証拠にはしない。
            if !name.is_ascii() {
                return ControlFlow::Break(());
            }
            names.insert(crate::language::normalize_identifier(LangId::Rust, name).into_owned());
        }
        ControlFlow::Continue(Walk::Descend)
    });
    result.is_continue().then_some(names)
}

fn collect_rust_use_tree_bindings(
    node: Node<'_>,
    source: &[u8],
    names: &mut HashSet<String>,
    uncertain: &mut bool,
) -> bool {
    // `{a::{b::{…}}}` の入れ子の深さだけ再帰しないよう、明示スタックで辿る
    // (名前の集合と不確実の印を集めるだけなので、辿る順序は結果に影響しない)。
    let mut glob = false;
    let mut pending = vec![node];
    while let Some(node) = pending.pop() {
        match node.kind() {
            "identifier" => match node.utf8_text(source) {
                Ok(name) => {
                    names.insert(name.to_string());
                }
                Err(_) => *uncertain = true,
            },
            "scoped_identifier" => {
                if let Some(leaf) = node.child_by_field_name("name") {
                    pending.push(leaf);
                } else {
                    *uncertain = true;
                }
            }
            "use_as_clause" => {
                let mut cursor = node.walk();
                if let Some(alias) = node.named_children(&mut cursor).last() {
                    pending.push(alias);
                } else {
                    *uncertain = true;
                }
            }
            "scoped_use_list" => {
                if let Some(list) = node.child_by_field_name("list") {
                    pending.push(list);
                } else {
                    *uncertain = true;
                }
            }
            "use_list" => {
                let mut cursor = node.walk();
                pending.extend(node.named_children(&mut cursor));
            }
            "use_wildcard" => glob = true,
            // `self` は親モジュール名を束縛するが、ここでは名前を解決しない。
            _ => *uncertain = true,
        }
    }
    glob
}

impl OldSide {
    /// 非公開 glob の束縛を使える範囲がこのファイル内に閉じているとき、その範囲の名前を集める。
    fn private_glob_scope_words(&self) -> Option<HashSet<&str>> {
        use crate::engine::tree_walk::{Children, any_node};
        let source = std::str::from_utf8(&self.source).ok()?;
        let root = self.tree.root_node();
        if !unicode_normalization::is_nfc(source)
            || super::rust_path_owner::tree_has_external_child_module(root, &self.source)
        {
            return None;
        }
        // glob が同名の derive などを持ち込むと、展開で新しい項目が生まれ得る。
        if source.contains('#')
            && any_node(root, Children::Named, |node| match node.kind() {
                "shebang" => true,
                "attribute_item" | "inner_attribute_item" => {
                    !super::rust_std_origin::safe_attribute(node, &self.source)
                        .is_some_and(|names| names.is_empty())
                }
                _ => false,
            })
        {
            return None;
        }
        // コメントや文字列にしかない名前も保留する。
        Some(
            source
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .filter(|word| !word.is_empty())
                .collect(),
        )
    }

    /// `symbol` と同じ識別を持つ変更前の宣言ヘッダ。
    fn counterpart_headers(&self, symbol: &Symbol, lang_id: LangId) -> Vec<DeclarationHeader> {
        self.symbols
            .iter()
            .filter(|old| same_identity(old, symbol))
            .filter_map(|old| declaration_header(self.tree.root_node(), &self.source, old, lang_id))
            .collect()
    }

    /// `symbol` の移動元になりうる変更前の宣言ヘッダ。
    ///
    /// 同じ識別を持ち、行が**すべて**削除された (= 元の位置から消えた) 宣言に限る。一部の行
    /// だけが削除された宣言はその場で書き換えられた既存の宣言で、`symbol` は新しく足された
    /// 別の宣言 (オーバーロード等) である。さらに、`symbol` 以外の変更後の宣言
    /// (`new_twins`) と呼び出し契約が一致する宣言は、そちらに引き継がれたものとして除く
    /// (その場で全行を書き換えた既存の宣言 + 新しいオーバーロードの追加を移動と誤認しない)。
    fn moved_away_headers(
        &self,
        symbol: &Symbol,
        lang_id: LangId,
        new_twins: &[DeclarationHeader],
    ) -> Vec<DeclarationHeader> {
        self.symbols
            .iter()
            .filter(|old| same_identity(old, symbol))
            .filter(|old| {
                (old.range.start.line..=old.range.end.line)
                    .all(|line| self.removed_lines.contains(&line))
            })
            .filter_map(|old| declaration_header(self.tree.root_node(), &self.source, old, lang_id))
            .filter(|old| !new_twins.iter().any(|twin| twin.same_contract(old)))
            .collect()
    }
}

/// 旧解析を再利用して確定した宣言の種別情報。
#[derive(Default)]
pub(super) struct DeclarationProof {
    /// 旧側の非公開 glob だけが残る新規 struct の添字。ソースの取り込みを検査して確定する。
    pub(super) rust_private_glob_additions: Vec<usize>,
    pub(super) js_modified_direct_function_names: HashSet<String>,
    pub(super) python_modified_direct_function_names: HashSet<String>,
    pub(super) rust_function_names: HashSet<String>,
    /// 旧新とも同名宣言が自由関数だけの名前。メソッド位置の参照は指し得ない。
    pub(super) rust_free_function_names: HashSet<String>,
    /// 旧新ともこのファイル直下にただ一つの pub(super) 自由関数がある名前。
    pub(super) rust_super_functions: HashSet<String>,
    pub(super) rust_new_super_functions: HashSet<String>,
    pub(super) rust_visible_inherent_methods: HashSet<(usize, usize)>,
    pub(super) rust_method_visibility: Option<super::rust_visibility_scope::InherentVisibilityEdit>,
    pub(super) rust_receiverless_associated_names: HashSet<String>,
    pub(super) rust_kind_changes: HashSet<String>,
    pub(super) rust_alias_changes: HashSet<String>,
    /// 宣言ヘッダの違いが関数に `const` を足したことだけの名前。シグネチャ変更は残し、
    /// 呼び出し元は型別名の証明と同じく情報提供に回す。
    pub(super) rust_const_additions: HashSet<String>,
    /// 無修飾 `pub` でない Rust の const / 非 mut static で、初期値だけを変えた名前と、その型の
    /// 名前を束縛しうる名前 (`rust_signature::RustConstValueContract::type_names`)。
    pub(super) rust_value_only_constants: HashMap<String, RustValueOnlyConstant>,
    /// 宣言の行を書き換えても、呼び出し方と戻り値の契約が同じだと確かめた関数と、関数を束縛する変数。
    pub(super) unchanged_callables: HashSet<String>,
}

/// 初期値だけを変えた Rust の非公開の const / static (`DeclarationProof::rust_value_only_constants`)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RustValueOnlyConstant {
    /// `static` なら true。`&NAME` は static では値によらず `'static` の参照になるが、const では
    /// 値が昇格できるかで変わる (`None` → `Some(AtomicU8::new(0))` で E0515)。
    pub(super) is_static: bool,
    pub(super) type_names: std::collections::BTreeSet<String>,
}

/// 旧新の inherent メソッドを所有型と名前で照合し、可視性だけの変更を識別する。
fn inherent_visibility_edits(
    input: &DeclarationChangeInput<'_>,
    old: &OldSide,
    changes: &[SignatureChange],
    proof: &mut DeclarationProof,
) {
    if changes.is_empty() || input.old_file_path != input.file_path {
        return;
    }
    let changed: HashSet<_> = changes.iter().map(|c| c.name.as_str()).collect();
    let mut old_methods = HashMap::new();
    for symbol in &old.symbols {
        if changed.contains(symbol.name.as_str())
            && let Some((item, implementation, owner)) =
                inherent_method_site(old.tree.root_node(), &old.source, symbol)
        {
            let visible =
                super::rust_visibility_scope::previously_visible_method(item, &old.source);
            old_methods
                .entry((owner, symbol.name.as_str()))
                .and_modify(|(any_visible, unique)| {
                    *any_visible |= visible;
                    *unique = None;
                })
                .or_insert((visible, Some((item, implementation))));
        }
    }
    if old_methods.is_empty() {
        return;
    }
    let mut candidates = Vec::new();
    for symbol in input.syms {
        if changed.contains(symbol.name.as_str())
            && let Some((new, implementation, owner)) =
                inherent_method_site(input.root, input.source, symbol)
            && let Some((was_visible, unique)) = old_methods.get(&(owner, symbol.name.as_str()))
        {
            let private = super::rust_visibility_scope::visibility_modifier(new).is_none();
            if private && *was_visible {
                proof
                    .rust_visible_inherent_methods
                    .insert((symbol.range.start.line, symbol.range.start.column));
            }
            if let Some((before, old_impl)) = unique
                && private != super::rust_visibility_scope::visibility_modifier(*before).is_none()
                && ordinary_inherent_method(old.tree.root_node(), *before, *old_impl)
                && ordinary_inherent_method(input.root, new, implementation)
            {
                candidates.push((*before, new, owner, symbol.name.as_str()));
            }
        }
    }
    if let [(before, after, owner, name)] = candidates.as_slice() {
        proof.rust_method_visibility = super::rust_visibility_scope::InherentVisibilityEdit::prove(
            (owner, name),
            *before,
            &old.source,
            *after,
            input.source,
        );
    }
}

/// モジュール直下の type alias だけを対象にする。trait / impl の関連型は同じ
/// `type_item` でも名前の所属先が異なり、名前だけの cross-file 探索に流さない。
pub(super) fn rust_module_alias<'a>(root: Node<'a>, symbol: &Symbol) -> Option<Node<'a>> {
    if symbol.kind != SymbolKind::Type {
        return None;
    }
    let start = tree_sitter::Point::new(symbol.range.start.line, symbol.range.start.column);
    let end = tree_sitter::Point::new(symbol.range.end.line, symbol.range.end.column);
    let node = root.descendant_for_point_range(start, end)?;
    if node.kind() != "type_item" || node.has_error() {
        return None;
    }
    let parent = node.parent()?;
    if parent.kind() == "source_file"
        || (parent.kind() == "declaration_list"
            && parent
                .parent()
                .is_some_and(|grandparent| grandparent.kind() == "mod_item"))
    {
        Some(node)
    } else {
        None
    }
}

/// impl / trait の関数は symbols 上で `Function` のことがあるため、宣言の親まで見る。
fn rust_is_free_function(root: Node<'_>, symbol: &Symbol) -> bool {
    if symbol.kind != SymbolKind::Function || symbol.container.is_some() {
        return false;
    }
    let start = tree_sitter::Point::new(symbol.range.start.line, symbol.range.start.column);
    let end = tree_sitter::Point::new(symbol.range.end.line, symbol.range.end.column);
    let Some(node) = root.descendant_for_point_range(start, end) else {
        return false;
    };
    if node.kind() != "function_item" || node.has_error() {
        return false;
    }
    let Some(parent) = node.parent() else {
        return false;
    };
    parent.kind() == "source_file"
        || (parent.kind() == "declaration_list"
            && parent
                .parent()
                .is_some_and(|ancestor| ancestor.kind() == "mod_item"))
}

fn rust_alias_tokens(node: Node<'_>, source: &[u8]) -> Option<Vec<Vec<u8>>> {
    if node.has_error() {
        return None;
    }
    let mut tokens = Vec::new();
    let mut cursor = node.walk();
    let mut descend = true;
    loop {
        let current = cursor.node();
        if !current.is_extra() && current.child_count() == 0 {
            tokens.push(source.get(current.byte_range())?.to_vec());
        }
        if descend && !current.is_extra() && cursor.goto_first_child() {
            continue;
        }
        if cursor.goto_next_sibling() {
            descend = true;
            continue;
        }
        if !cursor.goto_parent() || cursor.node().id() == node.id() {
            break;
        }
        descend = false;
    }
    Some(tokens)
}

fn rust_modified_alias_names(
    input: &DeclarationChangeInput<'_>,
    affected: &[AffectedSymbol],
    old_side: &mut LazyOldSide,
) -> HashSet<String> {
    let candidates: Vec<_> = input
        .syms
        .iter()
        .filter(|symbol| {
            affected.iter().any(|change| {
                change.name == symbol.name
                    && change.kind == "type"
                    && change.change_type == "modified"
            }) && rust_module_alias(input.root, symbol).is_some()
        })
        .collect();
    if candidates.is_empty() {
        return HashSet::new();
    }
    let old = old_side.get(input);
    let mut changed = HashSet::new();
    for symbol in candidates {
        let name = &symbol.name;
        let same = old.is_some_and(|old| {
            if old.tree.root_node().has_error() {
                return false;
            }
            let new_aliases: Vec<_> = input
                .syms
                .iter()
                .filter(|candidate| {
                    candidate.name == *name && rust_module_alias(input.root, candidate).is_some()
                })
                .collect();
            let old_aliases: Vec<_> = old
                .symbols
                .iter()
                .filter(|candidate| {
                    candidate.name == *name
                        && rust_module_alias(old.tree.root_node(), candidate).is_some()
                })
                .collect();
            if new_aliases.len() != 1 || old_aliases.len() != 1 {
                return false;
            }
            let new_node = rust_module_alias(input.root, new_aliases[0]);
            let old_node = rust_module_alias(old.tree.root_node(), old_aliases[0]);
            new_node
                .and_then(|node| rust_alias_tokens(node, input.source))
                .zip(old_node.and_then(|node| rust_alias_tokens(node, &old.source)))
                .is_some_and(|(new_tokens, old_tokens)| new_tokens == old_tokens)
        });
        if !same {
            changed.insert(name.clone());
        }
    }
    changed
}

/// 行ベースのシグネチャ検出を AST の宣言ヘッダ比較で補う。
///
/// - `"added"` と判定された関数のうち、同じファイルの変更前に同じ識別の宣言があり、その
///   行がすべて削除されている (= 移動した、`OldSide::moved_away_headers`) ものは、ヘッダが
///   変わっていれば `"modified"` に戻し、シグネチャ変更を記録する。ヘッダが同じ (純粋な
///   移動や本体だけの変更) なら従来どおり `"added"` のまま (呼び出し契約は変わっていない)。
///   既存の宣言をその場で書き換えつつ同名のオーバーロードを足した変更は移動ではない。
/// - `"modified"` の関数でヘッダの行範囲に変更があるのに行ベースの検出が結論を出せなかった
///   もの (複数行のヘッダ、関数名の行が無変更) は、変更前の同じ宣言とヘッダを比べる。
///
/// Rust と、明示戻り型を持つ TS/TSX の root 関数は、一意な旧新ヘッダと本体以外の
/// ソースが一致するときに行比較へ混ざった本体の差を取り消す。
pub(super) fn reconcile_declaration_changes(
    old_side: &mut LazyOldSide,
    input: &DeclarationChangeInput<'_>,
    affected: &mut [AffectedSymbol],
    sig_changes: &mut Vec<SignatureChange>,
) -> DeclarationProof {
    let file_has_removed_lines = !input.facts.deletion_gaps.is_empty();
    let mut rust_private_glob_additions = Vec::new();
    // 混在 hunk 内の新規宣言は行だけでは modified になる。旧側の同名宣言と
    // diff 全体の削除名が無いと証明できる場合に限り added へ戻す。
    // 同名複数・復元失敗では AffectedSymbol を位置へ一意に対応付けられない。
    // 候補は宣言の先頭行 (名前の行) を書き換えた宣言。ほかの宣言の行を置き換えると、閉じ括弧の
    // ように旧い版と同じ字面の行が文脈に残るので、全ての行が追加行とは限らない (Issue #298)。
    if input.lang_id == LangId::Rust && file_has_removed_lines && !input.root.has_error() {
        let mut new_by_key: HashMap<(&str, &str), Option<&Symbol>> = HashMap::new();
        let mut callable_counts = HashMap::<String, usize>::new();
        for symbol in input.syms {
            new_by_key
                .entry((&symbol.name, super::symbol_kind_str(symbol.kind)))
                .and_modify(|slot| *slot = None)
                .or_insert(Some(symbol));
            if matches!(symbol.kind, SymbolKind::Function | SymbolKind::Method) {
                *callable_counts
                    .entry(
                        crate::language::normalize_identifier(LangId::Rust, &symbol.name)
                            .into_owned(),
                    )
                    .or_default() += 1;
            }
        }
        let new_method_bindings = rust_explicit_method_bindings(input.root, input.source);
        // (添字, 宣言, メソッドか, 全ての行が追加行か)。
        let candidates: Vec<(usize, &Symbol, bool, bool)> = affected
            .iter()
            .enumerate()
            .filter(|(_, change)| change.change_type == "modified")
            .filter_map(|(index, change)| {
                new_by_key
                    .get(&(change.name.as_str(), change.kind.as_str()))
                    .and_then(|symbol| *symbol)
                    .filter(|symbol| input.facts.added_lines.contains(&symbol.range.start.line))
                    .and_then(|symbol| {
                        let is_root = is_rust_file_root_symbol(input.root, symbol);
                        let is_method = !is_root
                            && new_method_bindings.is_some()
                            && callable_counts.get(
                                crate::language::normalize_identifier(LangId::Rust, &symbol.name)
                                    .as_ref(),
                            ) == Some(&1)
                            && rust_is_root_inherent_method(input.root, input.source, symbol);
                        let fully_added = super::symbol_lines_all_added(
                            symbol.range.start.line,
                            symbol.range.end.line,
                            &input.facts.added_lines,
                        );
                        (is_root || is_method).then_some((index, symbol, is_method, fully_added))
                    })
            })
            .collect();
        if !candidates.is_empty()
            && let Some(old) = old_side.get(input)
            && !old.tree.root_node().has_error()
        {
            // 名前は `r#` を外して比べる (`Holder` を `r#Holder` に書き換えても同じ宣言)。
            let old_names: HashSet<String> = old
                .symbols
                .iter()
                .map(|symbol| {
                    crate::language::normalize_identifier(LangId::Rust, &symbol.name).into_owned()
                })
                .collect();
            // 一部の行が文脈に残る候補 (ほかの宣言の行を置き換えたもの) は、旧い版に名前を明示せずに
            // 項目を生み得る構文があれば、同じ名前の宣言が無いことを確かめられない (Issue #298)。
            let mut generated: Option<bool> = None;
            let mut old_use_names = HashSet::new();
            let mut old_use_uncertain = false;
            let private_glob = collect_old_rust_use_bindings(
                old.tree.root_node(),
                &old.source,
                &mut old_use_names,
                &mut old_use_uncertain,
            );
            let private_glob_words = std::cell::LazyCell::new(|| old.private_glob_scope_words());
            let old_method_bindings = candidates
                .iter()
                .any(|(_, _, method, _)| *method)
                .then(|| rust_explicit_method_bindings(old.tree.root_node(), &old.source))
                .flatten();
            for (index, symbol, is_method, fully_added) in candidates {
                let normalized = crate::language::normalize_identifier(LangId::Rust, &symbol.name);
                let removed_identity_is_unproven = if is_method {
                    input
                        .reexport_moves
                        .might_have_removed_identity_outside(&symbol.name, input.file_path)
                } else {
                    input
                        .reexport_moves
                        .might_have_removed_identity(&symbol.name)
                        || input
                            .reexport_moves
                            .might_have_removed_identity(normalized.as_ref())
                };
                if !fully_added
                    && *generated.get_or_insert_with(|| {
                        may_generate_items(old.tree.root_node(), &old.source)
                    })
                {
                    continue;
                }
                if !old_names.contains(normalized.as_ref())
                    && !removed_identity_is_unproven
                    && !old_use_uncertain
                    && old_use_names.iter().all(|name| {
                        crate::language::normalize_identifier(LangId::Rust, name) != normalized
                    })
                    && (!is_method
                        || old_method_bindings.as_ref().is_some_and(|names| {
                            !names.contains(normalized.as_ref())
                                && old_use_names.iter().all(|name| {
                                    name.is_ascii()
                                        && crate::language::normalize_identifier(LangId::Rust, name)
                                            != normalized
                                })
                        }))
                {
                    if !private_glob {
                        affected[index].change_type = "added".to_string();
                    } else if symbol.kind == SymbolKind::Struct
                        && normalized.is_ascii()
                        && private_glob_words
                            .as_ref()
                            .is_some_and(|words| !words.contains(normalized.as_ref()))
                    {
                        rust_private_glob_additions.push(index);
                    }
                }
            }
        }
    }
    // 行ベースの検出が変更前後のシグネチャ行を揃えられたかを判定するための変更行。
    let mut changed_line_texts: Option<(SignatureLines, SignatureLines)> = None;
    let mut rust_import_environment_unchanged: Option<bool> = None;
    let mut rust_const_additions = HashSet::new();
    // `const` を足しただけの候補があるときだけ、旧新のファイルの宣言を 1 度ずつ索引にする。
    let mut rust_file_items: Option<Option<(RustFileItems, RustFileItems)>> = None;
    let swift_changes = std::cell::OnceCell::new();
    let contracts = std::cell::OnceCell::new();
    let mut unchanged_callables = HashSet::new();
    let callables: HashSet<String> = affected
        .iter()
        .filter(|change| matches!(change.kind.as_str(), "function" | "method" | "variable"))
        .map(|change| change.name.clone())
        .collect();

    for symbol_change in affected.iter_mut() {
        // variable は JS/TS の `const f = (a) => ...` のように関数を束縛するものだけが
        // 判定対象になる (`declaration_body` が他の変数を弾く)。
        if !matches!(
            symbol_change.kind.as_str(),
            "function" | "method" | "variable"
        ) {
            continue;
        }
        let is_added = symbol_change.change_type == "added";
        if is_added && !file_has_removed_lines {
            continue;
        }
        let has_text_sig_change = sig_changes.iter().any(|sc| sc.name == symbol_change.name);
        if !is_added
            && input.lang_id == LangId::Swift
            && input.old_file_path == input.file_path
            && swift_changes
                .get_or_init(|| {
                    let old = old_side.get(input)?;
                    crate::engine::swift_signature::compatible_changes(
                        (old.tree.root_node(), &old.source),
                        (input.root, input.source),
                    )
                })
                .as_ref()
                .is_some_and(|changes| changes.contains_key(&symbol_change.name))
        {
            sig_changes.retain(|sc| sc.name != symbol_change.name);
            continue;
        }
        // 見出しの書き方だけの変更は、行の違いがあっても呼び出し側へ伝えない。
        if !is_added
            && (has_text_sig_change || rewrites_bound_function(input, symbol_change))
            && contracts
                .get_or_init(|| old_side.unchanged_contracts(input, &callables))
                .contains_name(&symbol_change.name)
        {
            sig_changes.retain(|sc| sc.name != symbol_change.name);
            unchanged_callables.insert(symbol_change.name.clone());
            continue;
        }
        // 新旧の宣言を 1 つずつ確認できる場合の宣言比較。Python は同じ組を正本の判定にも
        // 使う。他の言語では表示の補正だけに使うため、行ベースの検出が何も出していない
        // ときは従来どおり組を作らない (旧側の走査を増やさない)。
        let header_pair = if !is_added && (has_text_sig_change || input.lang_id == LangId::Python) {
            unique_header_pair(input, &symbol_change.name, old_side)
        } else {
            None
        };
        // 行ベースの検出は宣言の名前がある行しか見ないため、複数行に折り返した宣言では
        // 署名が `def f(` / `pub fn f(` のように途中で切れる。新旧の宣言を 1 つずつ
        // 確認できて契約も違うときは、表示だけ正規化したヘッダへ差し替える。
        // 片側だけ差し替えると比べられなくなるので両方そろえる。判定は変えない。
        if has_text_sig_change
            && let Some((old_header, new_header)) = header_pair.as_ref()
            && (old_header.is_multi_line()
                || new_header.is_multi_line()
                || old_header.tokens == new_header.tokens)
            && !old_header.same_contract(new_header)
        {
            let (old_display, new_display) = old_header.displays(new_header);
            for change in sig_changes
                .iter_mut()
                .filter(|change| change.name == symbol_change.name)
            {
                change.old_signature = old_display.clone();
                change.new_signature = new_display.clone();
            }
        }
        if input.lang_id == LangId::Rust
            && !is_added
            && has_text_sig_change
            && header_pair.is_none()
            && *rust_import_environment_unchanged
                .get_or_insert_with(|| same_rust_import_environment(input, old_side))
            && rust_same_name_parameter_patterns_changed(input, &symbol_change.name, old_side)
        {
            sig_changes.retain(|sc| sc.name != symbol_change.name);
            continue;
        }
        // Python は単一の宣言を新旧とも確認できる場合、共通のトークン比較を正本にする。
        // 行比較の空白誤検出を打ち消す一方、文字列内部の空白変更の見逃しも補う。
        // 同名の別メソッド・overload や構文エラーがあれば従来の検出を維持する。
        if input.lang_id == LangId::Python
            && let Some((old_header, new_header)) = header_pair
        {
            if old_header.same_contract(&new_header) {
                sig_changes.retain(|sc| sc.name != symbol_change.name);
            } else if !has_text_sig_change {
                sig_changes.push(SignatureChange {
                    name: symbol_change.name.clone(),
                    old_signature: old_header.display,
                    new_signature: new_header.display,
                });
            }
            continue;
        }
        if !is_added
            && has_text_sig_change
            && symbol_change.kind == "function"
            && matches!(input.lang_id, LangId::Typescript | LangId::Tsx)
            && let Some((old, new)) = unique_header_pair(input, &symbol_change.name, old_side)
            && old.same_contract(&new)
            && ts_only_typed_function_body_changed(input, old_side, &symbol_change.name, &old, &new)
        {
            sig_changes.retain(|sc| sc.name != symbol_change.name);
            continue;
        }
        if !is_added
            && input.lang_id == LangId::Rust
            && let Some((old, new)) = unique_header_pair(input, &symbol_change.name, old_side)
        {
            // 名前変更と同時に本体を実装した場合も、通常引数のパターンは呼び出し契約に
            // 含めない。型・receiver・属性・外側の宣言・import が不変の場合だけ証明する。
            if old.tokens != new.tokens
                && old
                    .rust_parameter_contract
                    .as_ref()
                    .zip(new.rust_parameter_contract.as_ref())
                    .is_some_and(|(old, new)| old == new)
                && *rust_import_environment_unchanged
                    .get_or_insert_with(|| same_rust_import_environment(input, old_side))
            {
                sig_changes.retain(|sc| sc.name != symbol_change.name);
                continue;
            }
            // 関数に `const` を足しただけのヘッダ変更は、シグネチャ変更として残したまま
            // 呼び出し元を情報提供に回す。属性・外側の宣言・import と、ヘッダに現れる名前の
            // 同じファイルの宣言が不変の場合だけ証明する。
            if let (Some(new_qualifier), Some(old_qualifier)) = (
                new.rust_const_qualifier.as_ref(),
                old.rust_const_qualifier.as_ref(),
            ) && new_qualifier.header_only_adds_const_to(old_qualifier)
                && *rust_import_environment_unchanged
                    .get_or_insert_with(|| same_rust_import_environment(input, old_side))
                && rust_file_items
                    .get_or_insert_with(|| rust_file_items_pair(input, old_side))
                    .as_ref()
                    .is_some_and(|(old_items, new_items)| {
                        new_qualifier.only_adds_const_to(new_items, old_qualifier, old_items)
                    })
            {
                rust_const_additions.insert(symbol_change.name.clone());
            }
            // 従来の本体変更の証明は byte 比較も求め、適用範囲を広げない。
            if has_text_sig_change
                && old.same_contract(&new)
                && (rust_only_body_changed(input, old_side, &old, &new)
                    || rust_only_header_formatting_changed(input, old_side, &old, &new))
            {
                sig_changes.retain(|sc| sc.name != symbol_change.name);
                continue;
            }
        }
        if !is_added && has_text_sig_change {
            continue;
        }
        // affected は名前しか持たないため、同名のシンボル (別 container の同名メソッド・
        // オーバーロード等) を取り違えないよう、`find_affected_symbols` と同じ判定で同じ
        // 変更種別になるシンボルだけを候補にする (その場で書き換えた既存の宣言の "modified" に、
        // 新しく足したオーバーロードを当てない)。
        let change_type = symbol_change.change_type.as_str();
        let candidates = input.syms.iter().filter(|s| {
            s.name == symbol_change.name
                && super::classify_symbol_change(s, &input.hunks) == Some(change_type)
        });
        let mut found: Option<SignatureChange> = None;
        for symbol in candidates {
            let Some(new_header) =
                declaration_header(input.root, input.source, symbol, input.lang_id)
            else {
                continue;
            };
            if !is_added {
                let lead_changed = new_header.lead_has_changes(input.facts);
                if !lead_changed && !new_header.has_changes(input.facts) {
                    continue;
                }
                // 1 行のヘッダで行ベースの検出が変更前後の行を揃えられたなら、その結論
                // (変更なし) を採る。複数行のヘッダは関数名の行しか比べていないので補う。
                if !lead_changed
                    && !new_header.is_multi_line()
                    && matches!(symbol_change.kind.as_str(), "function" | "method")
                    && text_path_compared(
                        &mut changed_line_texts,
                        input,
                        &symbol_change.name,
                        &new_header,
                    )
                {
                    continue;
                }
            }
            let Some(old) = old_side.get(input) else {
                break;
            };
            // "added" は移動元 (元の位置から消えた同じ宣言) とだけ比べる。
            let old_headers = if is_added {
                let new_twins: Vec<DeclarationHeader> = input
                    .syms
                    .iter()
                    .filter(|other| !std::ptr::eq(*other, symbol) && same_identity(other, symbol))
                    .filter_map(|other| {
                        declaration_header(input.root, input.source, other, input.lang_id)
                    })
                    .collect();
                old.moved_away_headers(symbol, input.lang_id, &new_twins)
            } else {
                old.counterpart_headers(symbol, input.lang_id)
            };
            if old_headers.is_empty()
                || old_headers.iter().any(|h| h.same_contract(&new_header))
                || contracts
                    .get_or_init(|| old_side.unchanged_contracts(input, &callables))
                    .contains_name(&symbol_change.name)
            {
                continue;
            }
            let (old_signature, new_signature) = old_headers[0].displays(&new_header);
            found = Some(SignatureChange {
                name: symbol_change.name.clone(),
                old_signature,
                new_signature,
            });
            break;
        }
        let Some(change) = found else {
            continue;
        };
        if is_added {
            symbol_change.change_type = "modified".to_string();
        }
        if !has_text_sig_change {
            sig_changes.push(change);
        }
    }
    let mut proof = DeclarationProof {
        rust_private_glob_additions,
        python_modified_direct_function_names: python_modified_direct_function_names(
            input, affected, old_side,
        ),
        js_modified_direct_function_names: js_modified_direct_function_names(
            input,
            affected,
            sig_changes,
            old_side,
        ),
        rust_const_additions,
        unchanged_callables,
        ..Default::default()
    };
    if input.lang_id == LangId::Rust {
        proof.rust_alias_changes = rust_modified_alias_names(input, affected, old_side);
        proof.rust_value_only_constants = rust_value_only_constants(input, affected, old_side);
    }
    if input.lang_id != LangId::Rust || affected.is_empty() || input.root.has_error() {
        return proof;
    }
    let Some(old) = old_side.get(input) else {
        return proof;
    };
    if old.tree.root_node().has_error() {
        return proof;
    }
    inherent_visibility_edits(input, old, sig_changes, &mut proof);
    let mut old_kinds = std::collections::HashMap::<&str, Vec<SymbolKind>>::new();
    let mut new_kinds = std::collections::HashMap::<&str, Vec<SymbolKind>>::new();
    for (symbols, root, kinds) in [
        (&old.symbols[..], old.tree.root_node(), &mut old_kinds),
        (input.syms, input.root, &mut new_kinds),
    ] {
        for symbol in symbols {
            // impl owner は container 解決用の合成 Type で、宣言の種類ではない。
            // 旧新の両側で除外し、型エイリアス等の実際の種類変更を隠さない。
            if super::rust_impl_owner::is_impl_owner(root, symbol) {
                continue;
            }
            let entry = kinds.entry(symbol.name.as_str()).or_default();
            let category = match symbol.kind {
                SymbolKind::Function | SymbolKind::Method => SymbolKind::Function,
                other => other,
            };
            if !entry.contains(&category) {
                entry.push(category);
            }
        }
    }
    proof.rust_function_names = super::rust_function_names(input.lang_id, affected);
    proof.rust_function_names.retain(|name| {
        old_kinds.get(name.as_str()).is_some_and(|kinds| {
            kinds
                .iter()
                .all(|kind| matches!(kind, SymbolKind::Function | SymbolKind::Method))
        })
    });
    let mut restricted_old = HashSet::new();
    let mut restricted_new = HashSet::new();
    let mut old_free = HashMap::<&str, bool>::new();
    let mut new_free = HashMap::<&str, bool>::new();
    let mut associated: HashSet<_> = proof
        .rust_function_names
        .iter()
        .map(|name| super::ci_key(LangId::Rust, name))
        .collect();
    let mut other_declarations = HashSet::new();
    let first_edit = if input.complete_single_file_diff && !associated.is_empty() {
        old.source
            .iter()
            .zip(input.source)
            .position(|(a, b)| a != b)
    } else {
        None
    };
    let (mut old_parameters, mut new_parameters) = (None, None);
    for (symbols, root, source, free, restricted, edited_parameters) in [
        (
            &old.symbols[..],
            old.tree.root_node(),
            old.source.as_slice(),
            &mut old_free,
            &mut restricted_old,
            &mut old_parameters,
        ),
        (
            input.syms,
            input.root,
            input.source,
            &mut new_free,
            &mut restricted_new,
            &mut new_parameters,
        ),
    ] {
        let mut names_seen = HashSet::new();
        let mut repeated = HashSet::new();
        let mut found = HashSet::new();
        let attributes = std::cell::OnceCell::new();
        for symbol in symbols {
            // r#name と name は同じメソッド名。
            let key = crate::language::normalize_identifier(LangId::Rust, &symbol.name);
            if associated.contains(key.as_ref()) {
                if let Some(params) =
                    rust_receiverless_parameters(root, source, symbol, &attributes)
                {
                    if first_edit.is_some_and(|offset| params.byte_range().contains(&offset))
                        && !crate::engine::tree_walk::any_node(
                            params,
                            crate::engine::tree_walk::Children::Named,
                            |node| {
                                matches!(
                                    node.kind(),
                                    "block" | "macro_invocation" | "attribute_item"
                                )
                            },
                        )
                    {
                        *edited_parameters = Some((key.to_string(), params.byte_range()));
                    }
                    found.insert(key.clone());
                } else {
                    other_declarations.insert(key.to_string());
                }
            }
            if !names_seen.insert(key.clone()) {
                repeated.insert(key.to_string());
            }
            if !proof.rust_function_names.contains(&symbol.name) {
                continue;
            }
            let is_free = rust_is_free_function(root, symbol);
            if is_free
                && let Some(node) = super::descendant_for_range(root, &symbol.range)
                && node.parent() == Some(root)
                && !super::rust_path_owner::has_attribute_prefix(node)
                && node.named_child(0).is_some_and(|n| {
                    n.kind() == "visibility_modifier" && n.utf8_text(source) == Ok("pub(super)")
                })
            {
                restricted.insert(symbol.name.clone());
            }
            free.entry(symbol.name.as_str())
                .and_modify(|all_free| *all_free &= is_free)
                .or_insert(is_free);
        }
        associated.retain(|name| found.contains(name.as_str()));
        restricted.retain(|name| {
            !repeated.contains(crate::language::normalize_identifier(LangId::Rust, name).as_ref())
        });
    }
    associated.retain(|name| !other_declarations.contains(name));
    // 同名の trait メソッドがあっても、一つの引数リストの外側が同じなら
    // そのメソッドや impl の所有型・型別名を同時に変えた可能性はない。
    if let (Some((name, before)), Some((after_name, after))) = (old_parameters, new_parameters)
        && name == after_name
        && before.start == after.start
    {
        let old_suffix = &old.source[before.end..];
        let new_suffix = &input.source[after.end..];
        // 逆適用は削除行を LF で復元し、最終行にも LF を付ける。
        let old_suffix = if new_suffix.ends_with(b"\n") {
            old_suffix
        } else {
            old_suffix.strip_suffix(b"\n").unwrap_or(old_suffix)
        };
        if super::rust_line_endings::same_text(old_suffix, new_suffix) {
            associated.insert(name);
        }
    }
    proof.rust_super_functions = restricted_old
        .intersection(&restricted_new)
        .cloned()
        .collect();
    proof.rust_new_super_functions = restricted_new;
    proof.rust_receiverless_associated_names = associated;
    proof.rust_free_function_names = proof
        .rust_function_names
        .iter()
        .filter(|name| {
            old_free.get(name.as_str()) == Some(&true) && new_free.get(name.as_str()) == Some(&true)
        })
        .cloned()
        .collect();
    for symbol in affected {
        if let (Some(old), Some(new)) = (
            old_kinds.get(symbol.name.as_str()),
            new_kinds.get(symbol.name.as_str()),
        ) && old.iter().any(|kind| !new.contains(kind))
        {
            proof.rust_kind_changes.insert(symbol.name.clone());
        }
    }
    proof
}

/// 関数を束縛する変数 (`const f = (a) => a`) の、名前のある行を書き換えたか。変数には行ごとの署名の
/// 比較が無く、名前のある行の変更だけで呼び出し側を探す (`filters::CrossFileFilterContext`)。
fn rewrites_bound_function(input: &DeclarationChangeInput<'_>, change: &AffectedSymbol) -> bool {
    change.kind == "variable"
        && input.syms.iter().any(|symbol| {
            symbol.kind == SymbolKind::Variable
                && symbol.name == change.name
                && super::descendant_for_range(input.root, &symbol.range)
                    .is_some_and(|node| declaration_body(node, input.lang_id).is_some())
        })
        && super::signature::is_symbol_in_changed_lines(
            input.file_diff,
            input.file_path,
            &change.name,
            input.lang_id,
        )
}

/// 無修飾 `pub` でない Rust の const / 非 mut static のうち、初期値だけを変えた宣言 (Issue #257)。
///
/// 同じパスの旧新のファイルで同じ名前の宣言がそれぞれ 1 つだけあり、初期値を除いた比較用の
/// トークン (`rust_signature::rust_const_value_contract`) が一致するものに限る。同じファイルの
/// ほかの差分 (テストの追加など) には依らない。無修飾 `pub` は API 差分が const_value に分け、
/// `--strict-public-const-values` の方針で扱うので対象外。
fn rust_value_only_constants(
    input: &DeclarationChangeInput<'_>,
    affected: &[AffectedSymbol],
    old_side: &mut LazyOldSide,
) -> HashMap<String, RustValueOnlyConstant> {
    let mut proven = HashMap::new();
    let mut candidates = affected
        .iter()
        .filter(|change| change.kind == "constant" && change.change_type == "modified")
        .map(|change| change.name.as_str())
        .peekable();
    if candidates.peek().is_none()
        || input.old_file_path != input.file_path
        || input.root.has_error()
    {
        return proven;
    }
    let Some(old) = old_side.get(input) else {
        return proven;
    };
    let old_root = old.tree.root_node();
    if old_root.has_error() {
        return proven;
    }
    let only_named = |symbols: &'_ [Symbol], name: &str| {
        let mut named = symbols.iter().filter(|symbol| symbol.name == name);
        named.next().filter(|_| named.next().is_none()).cloned()
    };
    for name in candidates {
        let (Some(new_symbol), Some(old_symbol)) =
            (only_named(input.syms, name), only_named(&old.symbols, name))
        else {
            continue;
        };
        if symbols::is_rust_declaration_unrestricted_pub(
            input.root,
            input.source,
            &new_symbol.range,
        ) != Some(false)
        {
            continue;
        }
        let (Some(new_item), Some(old_item)) = (
            super::descendant_for_range(input.root, &new_symbol.range),
            super::descendant_for_range(old_root, &old_symbol.range),
        ) else {
            continue;
        };
        if new_item.kind() != old_item.kind() {
            continue;
        }
        let (Some(new_contract), Some(old_contract)) = (
            crate::engine::rust_signature::rust_const_value_contract(new_item, input.source),
            crate::engine::rust_signature::rust_const_value_contract(old_item, &old.source),
        ) else {
            continue;
        };
        if new_contract != old_contract {
            continue;
        }
        proven.insert(
            name.to_owned(),
            RustValueOnlyConstant {
                is_static: new_item.kind() == "static_item",
                type_names: new_contract.type_names,
            },
        );
    }
    proven
}

/// 同じパスの旧新で、型の名前を束縛する import とモジュールの構成が同じか。
/// 違えば同じ字面の型が別の型を指しうるので、ヘッダの比較を証明に使わない。
fn same_rust_import_environment(
    input: &DeclarationChangeInput<'_>,
    old_side: &mut LazyOldSide,
) -> bool {
    if input.old_file_path != input.file_path {
        return false;
    }
    let Some(old) = old_side.get(input) else {
        return false;
    };
    crate::engine::rust_signature::rust_parameter_import_environment(
        old.tree.root_node(),
        &old.source,
    )
    .zip(crate::engine::rust_signature::rust_parameter_import_environment(input.root, input.source))
    .is_some_and(|(old, new)| old == new)
}

/// 旧新のファイルの名前付きの宣言 (`const` を足しただけかの証明で、ヘッダに現れる名前を引く)。
fn rust_file_items_pair(
    input: &DeclarationChangeInput<'_>,
    old_side: &mut LazyOldSide,
) -> Option<(RustFileItems, RustFileItems)> {
    let old = old_side.get(input)?;
    Some((
        RustFileItems::new(old.tree.root_node(), &old.source)?,
        RustFileItems::new(input.root, input.source)?,
    ))
}

fn python_modified_direct_function_names(
    input: &DeclarationChangeInput<'_>,
    affected: &[AffectedSymbol],
    old_side: &mut LazyOldSide,
) -> HashSet<String> {
    if input.lang_id != LangId::Python {
        return HashSet::new();
    }
    let Some(new_names) =
        super::python_imports::direct_function_names_in_source(input.root, input.source)
    else {
        return HashSet::new();
    };
    let Some(old) = old_side.get(input) else {
        return HashSet::new();
    };
    let Some(old_names) =
        super::python_imports::direct_function_names_in_source(old.tree.root_node(), &old.source)
    else {
        return HashSet::new();
    };
    new_names
        .intersection(&old_names)
        .filter(|name| {
            let mut changes = affected
                .iter()
                .filter(|change| change.name == **name)
                .peekable();
            changes.peek().is_some()
                && changes
                    .all(|change| change.kind == "function" && change.change_type == "modified")
        })
        .cloned()
        .collect()
}

fn js_modified_direct_function_names(
    input: &DeclarationChangeInput<'_>,
    affected: &[AffectedSymbol],
    sig_changes: &[SignatureChange],
    old_side: &mut LazyOldSide,
) -> HashSet<String> {
    use crate::engine::js_occurrence::unique_direct_functions;
    if !matches!(
        input.lang_id,
        LangId::Javascript | LangId::Typescript | LangId::Tsx
    ) || [".d.ts", ".d.mts", ".d.cts"]
        .iter()
        .any(|suffix| input.file_path.ends_with(suffix))
    {
        return HashSet::new();
    }
    let candidates: HashSet<&str> = sig_changes
        .iter()
        .map(|change| change.name.as_str())
        .collect();
    // 候補ごとに木全体を調べ直さないよう、旧新の一意な関数は 1 度だけ集める。
    let unique = |root, source| -> HashSet<String> {
        unique_direct_functions(root, source, |name| candidates.contains(name))
            .map(str::to_owned)
            .collect()
    };
    let unique_new = std::cell::OnceCell::new();
    let unique_old = std::cell::OnceCell::new();
    let mut proven = HashSet::new();
    for &name in &candidates {
        let changes: Vec<_> = affected
            .iter()
            .filter(|change| change.name == name)
            .collect();
        if changes.is_empty()
            || changes
                .iter()
                .any(|change| change.change_type != "modified" || change.kind != "function")
        {
            continue;
        }
        // 同名の無変更 root 関数を、変更されたメソッド等の証拠に使わない。
        let originals: Vec<_> = input
            .syms
            .iter()
            .filter(|symbol| {
                symbol.name == name
                    && super::classify_symbol_change(symbol, &input.hunks) == Some("modified")
            })
            .collect();
        if originals.is_empty()
            || originals.iter().any(|symbol| {
                symbol.kind != SymbolKind::Function
                    || symbol.container.is_some()
                    || !super::descendant_for_range(input.root, &symbol.range).is_some_and(|node| {
                        node.parent().is_some_and(|parent| {
                            parent.id() == input.root.id()
                                || (parent.kind() == "export_statement"
                                    && parent
                                        .child_by_field_name("declaration")
                                        .is_some_and(|decl| decl.id() == node.id())
                                    && parent
                                        .parent()
                                        .is_some_and(|root| root.id() == input.root.id()))
                        })
                    })
            })
            || !unique_new
                .get_or_init(|| unique(input.root, input.source))
                .contains(name)
        {
            continue;
        }
        if let Some(old) = old_side.get(input)
            && unique_old
                .get_or_init(|| unique(old.tree.root_node(), &old.source))
                .contains(name)
        {
            proven.insert(super::ci_key(input.lang_id, name));
        }
    }
    proven
}

/// 旧新ソースから対象の本体だけを抜いた残りが完全一致するときに限る。対象の宣言の
/// 引数の束縛に付く `mut` だけは除いて比べる (呼び出し契約ではないため)。
/// 同じファイルの別の変更も保守側に残す。
fn rust_only_body_changed(
    input: &DeclarationChangeInput<'_>,
    old_side: &mut LazyOldSide,
    old_header: &DeclarationHeader,
    new_header: &DeclarationHeader,
) -> bool {
    let (Some((old_start, old_end)), Some((new_start, new_end))) =
        (old_header.body_bytes, new_header.body_bytes)
    else {
        return false;
    };
    let Some(old) = old_side.get(input) else {
        return false;
    };
    let (Some(old_prefix), Some(new_prefix), Some(old_suffix), Some(new_suffix)) = (
        old.source.get(..old_start),
        input.source.get(..new_start),
        old.source.get(old_end..),
        input.source.get(new_end..),
    ) else {
        return false;
    };
    old_suffix == new_suffix
        && without_binding_muts(old_prefix, &old_header.binding_mut_bytes)
            == without_binding_muts(new_prefix, &new_header.binding_mut_bytes)
}

/// 推論戻り型・overload・再束縛を除き、同じパスの root 関数の本体だけの差を証明する。
fn ts_only_typed_function_body_changed(
    input: &DeclarationChangeInput<'_>,
    old_side: &mut LazyOldSide,
    name: &str,
    old_header: &DeclarationHeader,
    new_header: &DeclarationHeader,
) -> bool {
    if input.old_file_path != input.file_path {
        return false;
    }
    let (Some((old_start, old_end)), Some((new_start, new_end))) =
        (old_header.body_bytes, new_header.body_bytes)
    else {
        return false;
    };
    let Some(old) = old_side.get(input) else {
        return false;
    };
    for (root, source) in [
        (old.tree.root_node(), old.source.as_slice()),
        (input.root, input.source),
    ] {
        if !crate::engine::js_occurrence::unique_direct_function(root, source, name) {
            return false;
        }
        let mut cursor = root.walk();
        if !root.named_children(&mut cursor).any(|statement| {
            let declaration = if statement.kind() == "export_statement" {
                statement.child_by_field_name("declaration")
            } else {
                Some(statement)
            };
            declaration.is_some_and(|decl| {
                decl.kind() == "function_declaration"
                    && decl
                        .child_by_field_name("name")
                        .and_then(|node| node.utf8_text(source).ok())
                        == Some(name)
                    && decl.child_by_field_name("return_type").is_some()
                    && decl.child_by_field_name("body").is_some()
            })
        }) {
            return false;
        }
    }
    let (Some(old_prefix), Some(new_prefix), Some(old_suffix), Some(new_suffix)) = (
        old.source.get(..old_start),
        input.source.get(..new_start),
        old.source.get(old_end..),
        input.source.get(new_end..),
    ) else {
        return false;
    };
    old_prefix == new_prefix && old_suffix == new_suffix
}

/// AST のヘッダが同じトークン列で、ヘッダ以外は改行コードを除いて一致するときだけ整形差を取り消す。
fn rust_only_header_formatting_changed(
    input: &DeclarationChangeInput<'_>,
    old_side: &mut LazyOldSide,
    old_header: &DeclarationHeader,
    new_header: &DeclarationHeader,
) -> bool {
    if input.old_file_path != input.file_path
        || old_header.rust_parameter_contract.is_none()
        || new_header.rust_parameter_contract.is_none()
    {
        return false;
    }
    let Some(old) = old_side.get(input) else {
        return false;
    };
    let (old_start, old_end) = old_header.header_bytes;
    let (new_start, new_end) = new_header.header_bytes;
    let (
        Some(old_prefix),
        Some(new_prefix),
        Some(old_suffix),
        Some(new_suffix),
        Some(old_header),
        Some(new_header),
    ) = (
        old.source.get(..old_start),
        input.source.get(..new_start),
        old.source.get(old_end..),
        input.source.get(new_end..),
        old.source
            .get(old_start..old_end)
            .and_then(|bytes| std::str::from_utf8(bytes).ok()),
        input
            .source
            .get(new_start..new_end)
            .and_then(|bytes| std::str::from_utf8(bytes).ok()),
    )
    else {
        return false;
    };
    super::rust_line_endings::same_text(old_prefix, new_prefix)
        && super::rust_line_endings::same_text(old_suffix, new_suffix)
        && crate::engine::rust_signature::rust_signature_formatting_equivalent(
            old_header, new_header,
        )
}

/// 同名宣言が新旧とも一意で、両側を解析できるときだけヘッダを対応付ける。
fn unique_header_pair(
    input: &DeclarationChangeInput<'_>,
    name: &str,
    old_side: &mut LazyOldSide,
) -> Option<(DeclarationHeader, DeclarationHeader)> {
    if input.root.has_error() {
        return None;
    }
    let mut new_matches = input.syms.iter().filter(|symbol| symbol.name == name);
    let symbol = new_matches.next()?;
    if new_matches.next().is_some() {
        return None;
    }
    let old = old_side.get(input)?;
    if old.tree.root_node().has_error()
        || old
            .symbols
            .iter()
            .filter(|symbol| symbol.name == name)
            .count()
            != 1
    {
        return None;
    }
    let [old_header]: [DeclarationHeader; 1] = old
        .counterpart_headers(symbol, input.lang_id)
        .try_into()
        .ok()?;
    let new_header = declaration_header(input.root, input.source, symbol, input.lang_id)?;
    Some((old_header, new_header))
}

/// 同名の宣言が複数あると、行比較の結果を特定の宣言に帰属させられない。囲む impl や trait を含む
/// 呼び出し契約で全宣言が一意に対応し、通常引数のパターンに差がある場合だけ取り消す (Issue #435)。
fn rust_same_name_parameter_patterns_changed(
    input: &DeclarationChangeInput<'_>,
    name: &str,
    old_side: &mut LazyOldSide,
) -> bool {
    let Some(old) = old_side.get(input) else {
        return false;
    };
    let headers_by_contract = |root: Node<'_>, source: &[u8], symbols: &[Symbol]| {
        let mut headers = HashMap::new();
        for symbol in symbols.iter().filter(|symbol| symbol.name == name) {
            let header = declaration_header(root, source, symbol, LangId::Rust)?;
            if headers
                .insert(header.rust_parameter_contract?, header.tokens)
                .is_some()
            {
                return None;
            }
        }
        Some(headers)
    };
    let (Some(old_headers), Some(new_headers)) = (
        headers_by_contract(old.tree.root_node(), &old.source, &old.symbols),
        headers_by_contract(input.root, input.source, input.syms),
    ) else {
        return false;
    };
    old_headers.len() > 1
        && old_headers.len() == new_headers.len()
        && old_headers.keys().all(|key| new_headers.contains_key(key))
        && old_headers != new_headers
}

/// 行ベースの検出 (`detect_signature_changes`) が `name` の変更前後のシグネチャ行を
/// 両方見つけ、かつ `+` 側で選んだ行がこの宣言 (`header`) の名前の行そのものか。
/// そのときだけ、1 行のヘッダについては行ベースの結論を採る。
///
/// 行ベースの検出は名前を含みシグネチャらしく見える最初の行を拾うので、移動しただけの
/// 同一行 (`export const run = async () => foo(1);` など) が両側で先に見つかると、その囮行
/// 同士を比べて「変更なし」になる。選んだ行が宣言自身の行でなければ AST の比較へ進める。
fn text_path_compared(
    changed_line_texts: &mut Option<(SignatureLines, SignatureLines)>,
    input: &DeclarationChangeInput<'_>,
    name: &str,
    header: &DeclarationHeader,
) -> bool {
    let (removed, added) = changed_line_texts.get_or_insert_with(|| {
        let (removed, added) =
            super::signature::collect_changed_line_texts(input.file_diff, input.file_path);
        (
            SignatureLines::new(&removed, input.lang_id),
            SignatureLines::new(&added, input.lang_id),
        )
    });
    if removed.find(name).is_none() {
        return false;
    }
    let Some(added_hit) = added.find(name) else {
        return false;
    };
    // `SignatureLines::find` は trim 済みの行を返す。宣言の名前の行も trim して比べる
    // (行末の `\r` もここで落ちる)。読めない行は一致とみなさない。
    input
        .source
        .split(|&b| b == b'\n')
        .nth(header.first_line)
        .and_then(|line| std::str::from_utf8(line).ok())
        .is_some_and(|line| line.trim() == added_hit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ts_inline_body_change_preserves_affected_symbol_without_signature_change() {
        for lang in [LangId::Typescript, LangId::Tsx] {
            for old in [
                "export function execute(): number { return 0; }\n",
                "export function execute(): { value: number } { return { value: 0 }; }\n",
                // ほかの宣言の変更・オーバーロード・同名のメソッドがあっても、見出しが同じなら同じ扱いにする。
                "export function execute(): number { return 0; }\nconst extra = 0;\n",
                "export function execute(): number;\nexport function execute(): number { return 0; }\n",
                "export class First { public execute(): number { return 0; } }\nexport class Second { public execute(): number { return 0; } }\n",
            ] {
                let new = old.replace('0', "1");
                let (_, raw) = run_pass1(lang, "api.ts", old, &new, false);
                assert!(!raw.is_empty(), "前提: {lang}: {old}");
                let (affected, changes) = run_pass1(lang, "api.ts", old, &new, true);
                assert_eq!(change_type_of(&affected, "execute"), Some("modified"));
                assert!(changes.is_empty(), "{lang}: {old}: {changes:?}");
            }
        }
    }

    #[test]
    fn ts_inline_body_change_keeps_uncertain_and_real_contract_changes() {
        let old = "export function execute(): number { return 0; }\n";
        for new in [
            "export function execute(value: number): number { return 1; }\n",
            "export function execute(): string { return 'one'; }\n",
            "function execute(): number { return 1; }\n",
            "export function execute(): number { return 1; }\nconst broken = ;\n",
        ] {
            let (_, changes) = run_pass1(LangId::Typescript, "api.ts", old, new, true);
            assert_eq!(changes.len(), 1, "{new}: {changes:?}");
        }
        for (old, new) in [
            // 戻り値の型を書かない関数は、本体が型を決める。
            (
                "export function execute() { return 0; }\n",
                "export function execute() { return 1; }\n",
            ),
            // オーバーロードの宣言か、同名のメソッドの片方だけ、戻り値が変わった。
            (
                "export function execute(): number;\nexport function execute(): any { return 0; }\n",
                "export function execute(): string;\nexport function execute(): any { return 1; }\n",
            ),
            (
                "export class First { public execute(): number { return 0; } }\nexport class Second { public execute(): number { return 0; } }\n",
                "export class First { public execute(): number { return 1; } }\nexport class Second { public execute(): string { return '1'; } }\n",
            ),
        ] {
            let (_, changes) = run_pass1(LangId::Typescript, "api.ts", old, new, true);
            assert!(!changes.is_empty(), "{new}: {changes:?}");
        }
    }

    #[test]
    fn rust_parameter_pattern_proof_handles_new_side_only_diff_sections() {
        let path = "api.rs";
        let old = "pub fn f(_n: u8) -> u8 { 0 }\n";
        for (new, old_path, blocking) in [
            ("pub fn f(n: u8) -> u8 { n }\n", path, false),
            ("pub fn f(n: u16) -> u8 { 0 }\n", path, true),
            ("pub fn f(n: u8) -> u8 { n }\n", "before.rs", true),
        ] {
            let text = unified_diff(path, old, new);
            let hunks = diff::parse_unified_diff(&text)[0].hunks.clone();
            let sections = diff::FileSections::split(&text);
            let section = sections.get(path);
            let tree = parser::parse_source(new.as_bytes(), LangId::Rust).unwrap();
            let root = tree.root_node();
            let syms = symbols::extract_symbols(root, new.as_bytes(), LangId::Rust).unwrap();
            let facts = diff::extract_changed_line_facts(&section, path);
            let moves = super::super::ReexportMoveIndex::build(&text);
            let mut affected = super::super::find_affected_symbols(&syms, &hunks, Some(&facts));
            let mut signatures = super::super::signature::detect_signature_changes(
                &section,
                path,
                &affected,
                LangId::Rust,
            );
            reconcile_declaration_changes(
                &mut LazyOldSide::default(),
                &DeclarationChangeInput {
                    file_diff: &section,
                    complete_single_file_diff: path == old_path,
                    file_path: path,
                    old_file_path: old_path,
                    syms: &syms,
                    hunks: super::super::HunkIndex::new(&hunks, Some(&facts)),
                    root,
                    source: new.as_bytes(),
                    lang_id: LangId::Rust,
                    facts: &facts,
                    reexport_moves: &moves,
                },
                &mut affected,
                &mut signatures,
            );
            assert_eq!(
                signatures.iter().any(|change| change.name == "f"),
                blocking,
                "{old_path}: {new}"
            );
        }
    }

    #[test]
    fn js_signature_source_proof_requires_the_modified_direct_function_on_both_sides() {
        let proof = |lang, old: &str, new: &str, extra: Option<&str>| {
            let path = "api.ts";
            let text = unified_diff(path, old, new);
            let hunks = diff::parse_unified_diff(&text)[0].hunks.clone();
            let tree = parser::parse_source(new.as_bytes(), lang).unwrap();
            let root = tree.root_node();
            let syms = symbols::extract_symbols(root, new.as_bytes(), lang).unwrap();
            let facts = diff::extract_changed_line_facts(&text, path);
            let moves = super::super::ReexportMoveIndex::build(&text);
            let mut affected = super::super::find_affected_symbols(&syms, &hunks, Some(&facts));
            if let Some(kind) = extra {
                affected.push(AffectedSymbol {
                    qualified_name: None,
                    change_evidence: None,
                    name: "isOpen".into(),
                    kind: kind.into(),
                    change_type: "removed".into(),
                });
            }
            let mut signatures =
                super::super::signature::detect_signature_changes(&text, path, &affected, lang);
            reconcile_declaration_changes(
                &mut LazyOldSide::default(),
                &DeclarationChangeInput {
                    file_diff: &text,
                    complete_single_file_diff: true,
                    file_path: path,
                    old_file_path: path,
                    syms: &syms,
                    hunks: super::super::HunkIndex::new(&hunks, Some(&facts)),
                    root,
                    source: new.as_bytes(),
                    lang_id: lang,
                    facts: &facts,
                    reexport_moves: &moves,
                },
                &mut affected,
                &mut signatures,
            )
            .js_modified_direct_function_names
        };
        let old = "export function isOpen(day) { return true; }\n";
        let new = "export function isOpen(day, days) { return true; }\n";
        for lang in [LangId::Javascript, LangId::Typescript, LangId::Tsx] {
            assert_eq!(
                proof(lang, old, new, None),
                HashSet::from(["isOpen".to_owned()])
            );
            for (old, new) in [
                ("export const isOpen = false;\n", new),
                (old, "export const isOpen = false;\n"),
                ("export const other = true;\n", new),
                (
                    "export class Gate { isOpen(day) { return true; } }\n",
                    "export class Gate { isOpen(day, days) { return true; } }\n",
                ),
                (
                    "export function isOpen(day) { return true; }\nexport class Gate { isOpen(day) { return true; } }\n",
                    "export function isOpen(day) { return true; }\nexport class Gate { isOpen(day, days) { return true; } }\n",
                ),
                (
                    "export function isOpen(day) { return true; }\nexport class Gate { isOpen(day) { return true; } }\n",
                    "export function isOpen(day, days) { return true; }\nexport class Gate { isOpen(day, days) { return true; } }\n",
                ),
                (
                    "export function isOpen(day) { return true; }\nconst isOpen = false;\n",
                    new,
                ),
            ] {
                assert!(
                    proof(lang, old, new, None).is_empty(),
                    "{lang:?}: {old} -> {new}"
                );
            }
            for kind in ["method", "constant", "function"] {
                assert!(proof(lang, old, new, Some(kind)).is_empty(), "{kind}");
            }
        }
    }

    #[test]
    fn rust_module_alias_excludes_impl_associated_type() {
        let source = b"pub trait T { type Item; }\npub struct X;\nimpl T for X { type Item = u32; }\npub type Alias = u8;\n";
        let tree = parser::parse_source(source, LangId::Rust).unwrap();
        let root = tree.root_node();
        let syms = symbols::extract_symbols(root, source, LangId::Rust).unwrap();
        let associated = syms.iter().find(|symbol| symbol.name == "Item").unwrap();
        let alias = syms.iter().find(|symbol| symbol.name == "Alias").unwrap();
        assert!(rust_module_alias(root, associated).is_none());
        assert!(rust_module_alias(root, alias).is_some());
    }

    #[test]
    fn rust_free_function_shape_excludes_impl_methods() {
        let source = b"pub fn collect() {}\npub struct X;\nimpl X { pub fn collect(&self) {} }\nmod inner { pub fn collect() {} }\n";
        let tree = parser::parse_source(source, LangId::Rust).unwrap();
        let root = tree.root_node();
        let syms = symbols::extract_symbols(root, source, LangId::Rust).unwrap();
        let collect: Vec<_> = syms
            .iter()
            .filter(|symbol| symbol.name == "collect")
            .collect();
        assert_eq!(collect.len(), 3);
        assert!(rust_is_free_function(root, collect[0]));
        assert!(!rust_is_free_function(root, collect[1]));
        assert!(rust_is_free_function(root, collect[2]));
    }

    #[test]
    fn mixed_hunk_new_declarations_are_added_when_old_tree_has_no_identity() {
        let old = "pub fn stable() -> u8 { 1 }\npub fn changed() -> u8 { 1 }\n";
        let new = "pub fn stable() -> u8 { 1 }\npub struct NewState;\npub const NEW_VALUE: u8 = 3;\npub fn fresh() -> u8 { 3 }\npub fn changed() -> u8 { 2 }\n";
        let (before, _) = run_pass1(LangId::Rust, "api.rs", old, new, false);
        assert_eq!(change_type_of(&before, "fresh"), Some("modified"));

        let (after, _) = run_pass1(LangId::Rust, "api.rs", old, new, true);
        for name in ["NewState", "NEW_VALUE", "fresh"] {
            assert_eq!(change_type_of(&after, name), Some("added"), "{name}");
        }
        assert_eq!(change_type_of(&after, "changed"), Some("modified"));
        assert_eq!(change_type_of(&after, "stable"), None);

        let old_with_test_glob = "pub fn changed() -> u8 { 1 }\nmod tests { use super::*; }\n";
        let new_with_test_glob =
            "pub struct NewState;\npub fn changed() -> u8 { 2 }\nmod tests { use super::*; }\n";
        let (with_test_glob, _) = run_pass1(
            LangId::Rust,
            "api.rs",
            old_with_test_glob,
            new_with_test_glob,
            true,
        );
        assert_eq!(change_type_of(&with_test_glob, "NewState"), Some("added"));

        // ほかの宣言の行を置き換えた新しい宣言は、閉じ括弧の行が旧い版と同じ字面で文脈に残っても
        // added (Issue #298)。
        let old_replaced = "pub fn helper() {}\n\nstruct Alias {\n    tokens: Vec<String>,\n}\n\nenum Resolved {\n    Module(Vec<String>),\n}\n";
        let new_replaced = "pub fn helper() {}\n\nstruct Definition {\n    range: (usize, usize),\n}\n\nenum ModulePath {\n    Inline(Vec<String>),\n}\n";
        let (replaced, _) = run_pass1(
            LangId::Rust,
            "internal.rs",
            old_replaced,
            new_replaced,
            true,
        );
        for name in ["Definition", "ModulePath"] {
            assert_eq!(change_type_of(&replaced, name), Some("added"), "{name}");
        }
        // 同じ名前の宣言の中身だけを書き換えたものは modified のまま。
        let new_body = "pub fn helper() {}\n\nstruct Alias {\n    tokens: Vec<u8>,\n}\n\nenum Resolved {\n    Module(Vec<String>),\n}\n";
        let (body, _) = run_pass1(LangId::Rust, "internal.rs", old_replaced, new_body, true);
        assert_ne!(change_type_of(&body, "Alias"), Some("added"));
        // `r#` を付けただけの同じ名前は、旧い版の宣言と同じ (modified のまま)。
        let old_holder = "pub(crate) struct Holder {\n    value: u8,\n}\n";
        let new_raw = "pub(crate) struct r#Holder<T> {\n    value: T,\n}\n";
        let (raw, _) = run_pass1(LangId::Rust, "api.rs", old_holder, new_raw, true);
        for name in ["Holder", "r#Holder"] {
            assert_ne!(change_type_of(&raw, name), Some("added"), "{name}");
        }
        // 旧い版が項目を生み得るマクロ (`include!`) を持てば、閉じ括弧の残る置き換えを added に
        // しない (取り込み先に同じ名前があったかもしれない)。
        let old_include = "include!(\"types.inc\");\n\npub struct Alias {\n    pub value: u8,\n}\n";
        let new_include = "pub struct Holder {\n    pub value: u16,\n}\n";
        let (include, _) = run_pass1(LangId::Rust, "api.rs", old_include, new_include, true);
        assert_ne!(change_type_of(&include, "Holder"), Some("added"));

        // 同名の宣言が移動しただけなら、追加行だけでは新規 API と証明できない。
        let moved = "pub fn changed() -> u8 { 2 }\npub fn stable() -> u8 { 1 }\n";
        let (after_move, _) = run_pass1(LangId::Rust, "api.rs", old, moved, true);
        assert_ne!(change_type_of(&after_move, "changed"), Some("added"));

        // 行番号は 0 始まり。空行の後に増えた root 宣言も、旧側に同名が無ければ added。
        let old_after_blank = "pub fn stable() -> u8 { 1 }\n\npub fn changed() -> u8 { 1 }\n";
        let new_after_blank =
            "pub fn stable() -> u8 { 1 }\n\npub struct Fresh;\npub fn changed() -> u8 { 2 }\n";
        let (after_blank, _) = run_pass1(
            LangId::Rust,
            "api.rs",
            old_after_blank,
            new_after_blank,
            true,
        );
        assert_eq!(change_type_of(&after_blank, "Fresh"), Some("added"));
    }

    #[test]
    fn rust_mixed_hunk_method_signatures_belong_to_the_declared_name() {
        let old = include_str!("../../../tests/fixtures/rust_method_signature/old.rs");
        let new = include_str!("../../../tests/fixtures/rust_method_signature/new.rs");
        for (old, new, method) in [
            (old.to_owned(), new.to_owned(), "text"),
            (
                old.replace("text", "r#text"),
                new.replace("text", "r#text"),
                "r#text",
            ),
            (
                old.to_owned(),
                new.replace(
                    "fn text(&self) -> &str",
                    "fn text(\n        &self,\n    ) -> &str",
                ),
                "text",
            ),
        ] {
            let (affected, signatures) = run_pass1(LangId::Rust, "api.rs", &old, &new, true);
            assert_eq!(change_type_of(&affected, method), Some("added"), "{new}");
            assert_eq!(change_type_of(&affected, "apply"), Some("modified"));
            assert_eq!(signatures.len(), 1, "{new}");
            assert_eq!(signatures[0].name, "apply");
            assert!(signatures[0].old_signature.contains("Cow<'a, str>"));
            assert!(signatures[0].new_signature.contains("Readable<'a>"));
        }
    }

    #[test]
    fn rust_existing_method_body_change_does_not_borrow_parameter_signatures() {
        let old = "struct State;\nimpl State {\n    fn apply(&self, text: &str) -> u8 { 1 }\n    fn text(&self) -> u8 {\n        1\n    }\n}\n";
        let new = old
            .replace(
                "apply(&self, text: &str) -> u8",
                "apply(&self, text: &str) -> u16",
            )
            .replace("        1", "        2");
        let (affected, signatures) = run_pass1(LangId::Rust, "api.rs", old, &new, true);
        assert_eq!(change_type_of(&affected, "text"), Some("modified"));
        assert_eq!(signatures.len(), 1);
        assert_eq!(signatures[0].name, "apply");
    }

    #[test]
    fn rust_new_method_proof_keeps_existing_and_uncertain_identities_modified() {
        let stable_old = "fn changed() -> u8 { 1 }\n";
        let stable_new = "fn changed() -> u16 { 1 }\n";
        for (old, new) in [
            (
                "struct S;\nimpl S {\n    pub fn text(&self) -> u8 { 0 }\n}\n",
                "struct S;\nimpl S {\n    fn text(&self, value: u8) -> u8 { value }\n}\n",
            ),
            (
                "struct S;\ntype Alias = S;\nimpl Alias {\n    fn text(&self) -> u8 { 0 }\n}\n",
                "struct S;\ntype Alias = S;\nimpl S {\n    fn text(&self, value: u8) -> u8 { value }\n}\n",
            ),
            (
                "struct A;\nstruct B;\nimpl A {\n    fn text(&self, value: u8) {}\n}\n",
                "struct A;\nstruct B;\nimpl B {\n    fn text(&self) {}\n}\n",
            ),
            (
                "struct S;\nimpl S {\n    const text: u8 = 0;\n}\n",
                "struct S;\nimpl S {\n    fn text(&self) -> u8 { 0 }\n}\n",
            ),
            (
                "struct S;\nimpl S { methods!(); }\n",
                "struct S;\nimpl S {\n    fn text(&self) -> u8 { 0 }\n}\n",
            ),
            (
                "#[generate]\nstruct S;\n",
                "struct S;\nimpl S {\n    fn text(&self) -> u8 { 0 }\n}\n",
            ),
            (
                "struct S;\ntrait T {}\n",
                "struct S;\ntrait T {}\nimpl T for S {\n    fn text(&self) -> u8 { 0 }\n}\n",
            ),
            (
                "struct S;\n",
                "struct S;\nmod inner {\n    impl S {\n        fn text(&self) -> u8 { 0 }\n    }\n}\n",
            ),
            (
                "struct S;\nstruct Other;\n",
                "struct S;\nstruct Other;\nimpl S {\n    fn text(&self) -> u8 { 0 }\n}\nimpl Other {\n    fn text(&self) -> u8 { 0 }\n}\n",
            ),
            (
                "struct S;\nfn invalid(\n",
                "struct S;\nimpl S {\n    fn text(&self) -> u8 { 0 }\n}\n",
            ),
            (
                "struct S;\nimpl S {\n    fn r#text(&self) -> u8 { 0 }\n}\n",
                "struct S;\nimpl S {\n    fn text(&self, value: u8) -> u8 { value }\n}\n",
            ),
            (
                "use path::r#text;\nstruct S;\n",
                "struct S;\nimpl S {\n    fn text(&self) -> u8 { 0 }\n}\n",
            ),
        ] {
            let old = format!("{stable_old}{old}");
            let new = format!("{stable_new}{new}");
            let (affected, _) = run_pass1(LangId::Rust, "api.rs", &old, &new, true);
            assert!(
                !affected
                    .iter()
                    .any(|s| s.name == "text" && s.change_type == "added"),
                "{old} -> {new}"
            );
        }
    }

    #[test]
    fn rust_new_method_proof_preserves_other_file_and_root_deletion_guards() {
        let old = "fn changed(text: u8) -> u8 { text }\nstruct S;\n";
        let new = "fn changed(text: u8) -> u16 { text as u16 }\nstruct S;\nimpl S {\n    fn text(&self) -> u8 { 0 }\n}\n";
        let neutral = unified_diff(
            "other.rs",
            "fn unrelated() -> u8 { 1 }\n",
            "fn unrelated() -> u16 { 2 }\n",
        );
        let (neutral_affected, _) =
            run_pass1_with_extra_diff(LangId::Rust, "api.rs", old, new, true, &neutral);
        assert_eq!(change_type_of(&neutral_affected, "text"), Some("added"));
        for (old_other, new_other) in [
            ("fn text() {}\n", ""),
            ("fn r#text() {}\n", ""),
            ("fn r#text() -> u8 { 0 }\n", "fn r#text() -> u16 { 0 }\n"),
            (
                "fn other(text: u8) -> u8 { text }\n",
                "fn other(text: u8) -> u16 { text as u16 }\n",
            ),
            ("fn K() {}\n", ""),
        ] {
            let other = unified_diff("other.rs", old_other, new_other);
            let (affected, _) =
                run_pass1_with_extra_diff(LangId::Rust, "api.rs", old, new, true, &other);
            assert_eq!(
                change_type_of(&affected, "text"),
                Some("modified"),
                "{other}"
            );
        }
        let root = "fn changed(text: u8) -> u16 { text as u16 }\nstruct S;\nfn text() {}\n";
        let (affected, _) = run_pass1(LangId::Rust, "api.rs", old, root, true);
        assert_eq!(change_type_of(&affected, "text"), Some("modified"));

        let unicode_old = "fn changed() -> u8 { 0 }\nstruct S;\nimpl S {\n    fn K(&self) {}\n}\n";
        let unicode_new = "fn changed() -> u16 { 0 }\nstruct S;\nimpl S {\n    fn K(&self) {}\n}\n";
        let (affected, _) = run_pass1(LangId::Rust, "api.rs", unicode_old, unicode_new, true);
        assert_eq!(change_type_of(&affected, "K"), Some("modified"));
    }

    #[test]
    fn rust_new_method_proof_requires_matching_old_source_reconstruction() {
        let old = "fn changed() -> u8 { 1 }\nstruct S;\n";
        let new =
            "fn changed() -> u16 { 2 }\nstruct S;\nimpl S {\n    fn text(&self) -> u8 { 0 }\n}\n";
        let mismatched = new.replace("{ 2 }", "{ 3 }");
        let path = "api.rs";
        let text = unified_diff(path, old, new);
        let hunks = diff::parse_unified_diff(&text)[0].hunks.clone();
        let source = mismatched.as_bytes();
        let tree = parser::parse_source(source, LangId::Rust).unwrap();
        let root = tree.root_node();
        let syms = symbols::extract_symbols(root, source, LangId::Rust).unwrap();
        let facts = diff::extract_changed_line_facts(&text, path);
        let moves = super::super::ReexportMoveIndex::build(&text);
        let mut affected = super::super::find_affected_symbols(&syms, &hunks, Some(&facts));
        let mut signatures =
            super::super::signature::detect_signature_changes(&text, path, &affected, LangId::Rust);
        assert!(diff::reconstruct_old_source(&text, path, source).is_none());
        reconcile_declaration_changes(
            &mut LazyOldSide::default(),
            &DeclarationChangeInput {
                file_diff: &text,
                complete_single_file_diff: true,
                file_path: path,
                old_file_path: path,
                syms: &syms,
                hunks: super::super::HunkIndex::new(&hunks, Some(&facts)),
                root,
                source,
                lang_id: LangId::Rust,
                facts: &facts,
                reexport_moves: &moves,
            },
            &mut affected,
            &mut signatures,
        );
        assert_eq!(change_type_of(&affected, "text"), Some("modified"));
    }

    #[test]
    fn rust_method_multiline_contract_change_stays_detected() {
        let old = "struct S;\nimpl S {\n    fn text(\n        &self,\n        value: u8,\n    ) -> u8 { value }\n}\n";
        let new = old
            .replace("value: u8", "value: u16")
            .replace(") -> u8", ") -> u16");
        let (affected, signatures) = run_pass1(LangId::Rust, "api.rs", old, &new, true);
        assert_eq!(change_type_of(&affected, "text"), Some("modified"));
        assert_eq!(signatures.len(), 1);
        assert_eq!(signatures[0].name, "text");
        assert!(signatures[0].old_signature.contains("u8"));
        assert!(signatures[0].new_signature.contains("u16"));
    }

    #[test]
    fn rust_unicode_method_signature_change_survives_alias_owner_rewrite() {
        for name in ["e\u{301}", "r#e\u{301}", "é"] {
            let old = format!(
                "pub struct S;\npub type Alias = S;\nimpl Alias {{\n    pub fn {name}(&self) {{}}\n}}\npub fn caller() {{ S.{name}(); }}\n"
            );
            let new = old.replace("impl Alias", "impl S").replace(
                &format!("{name}(&self)"),
                &format!("{name}(&self, value: u8)"),
            );
            let (affected, signatures) = run_pass1(LangId::Rust, "api.rs", &old, &new, true);
            assert_eq!(change_type_of(&affected, name), Some("modified"));
            assert_eq!(signatures.len(), 1, "{name}: {signatures:?}");
            assert_eq!(signatures[0].name, name);
            assert!(!signatures[0].old_signature.contains("value: u8"));
            assert!(signatures[0].new_signature.contains("value: u8"));
        }
    }

    #[test]
    fn removed_use_or_definition_keeps_new_declaration_modified() {
        let new = "pub struct Shape(pub String);\npub fn changed() -> u8 { 2 }\n";
        for old in [
            "pub use crate::inner::Shape;\npub fn changed() -> u8 { 1 }\n",
            "pub use crate::inner::*;\npub fn changed() -> u8 { 1 }\n",
            "pub use crate::inner::Other as Shape;\npub fn changed() -> u8 { 1 }\n",
            "pub use crate::inner::{\n    Other,\n    Shape,\n};\npub fn changed() -> u8 { 1 }\n",
        ] {
            let (affected, _) = run_pass1(LangId::Rust, "api.rs", old, new, true);
            assert_eq!(
                change_type_of(&affected, "Shape"),
                Some("modified"),
                "{old}"
            );
        }

        let old = "pub use crate::inner::*;\npub fn changed() -> u8 { 1 }\n";
        let new_with_glob = format!("pub use crate::inner::*;\n{new}");
        let (affected, _) = run_pass1(LangId::Rust, "api.rs", old, &new_with_glob, true);
        assert_eq!(change_type_of(&affected, "Shape"), Some("modified"));

        let old = "pub fn changed() -> u8 { 1 }\n";
        let other = unified_diff("other.rs", "pub struct Shape;\n", "");
        let (affected, _) =
            run_pass1_with_extra_diff(LangId::Rust, "api.rs", old, new, true, &other);
        assert_eq!(change_type_of(&affected, "Shape"), Some("modified"));

        for old_other in [
            "pub struct A; pub struct Shape;\n",
            "pub struct\n    Shape;\n",
            "pub mod m { pub struct Shape(pub u8); }\n",
        ] {
            let other = unified_diff("other.rs", old_other, "");
            let (affected, _) =
                run_pass1_with_extra_diff(LangId::Rust, "api.rs", old, new, true, &other);
            assert_eq!(
                change_type_of(&affected, "Shape"),
                Some("modified"),
                "{old_other}"
            );
        }

        let other = unified_diff(
            "other.rs",
            "pub use crate::inner::{\n    Other,\n    Shape,\n};\n",
            "pub use crate::inner::{\n    Other,\n};\n",
        );
        let (affected, _) =
            run_pass1_with_extra_diff(LangId::Rust, "api.rs", old, new, true, &other);
        assert_eq!(change_type_of(&affected, "Shape"), Some("modified"));

        let other = unified_diff(
            "other.rs",
            "pub use crate::{\n    inner::Other,\n    inner::Shape,\n};\n",
            "pub use crate::{\n    inner::Other,\n};\n",
        );
        let (affected, _) =
            run_pass1_with_extra_diff(LangId::Rust, "api.rs", old, new, true, &other);
        assert_eq!(change_type_of(&affected, "Shape"), Some("modified"));
    }

    #[test]
    fn rust_scope_old_kind_proof_requires_both_sides_and_valid_reconstruction() {
        let proof = |old: &str, new: &str, mismatched_diff: bool| {
            let diff_text = unified_diff(
                "api.rs",
                old,
                if mismatched_diff {
                    "pub fn comments() -> usize { 2 }\n"
                } else {
                    new
                },
            );
            let hunks = diff::parse_unified_diff(&diff_text)[0].hunks.clone();
            let tree = parser::parse_source(new.as_bytes(), LangId::Rust).unwrap();
            let root = tree.root_node();
            let mut syms = symbols::extract_symbols(root, new.as_bytes(), LangId::Rust).unwrap();
            // 現文法の impl 関数は Function。モデル上の Method も同カテゴリで固定する。
            for symbol in &mut syms {
                if symbol.container.as_deref() == Some("B") && symbol.kind == SymbolKind::Function {
                    symbol.kind = SymbolKind::Method;
                }
            }
            let facts = diff::extract_changed_line_facts(&diff_text, "api.rs");
            let reexport_moves = super::super::ReexportMoveIndex::build(&diff_text);
            let mut affected = super::super::find_affected_symbols(&syms, &hunks, Some(&facts));
            let mut sig_changes = Vec::new();
            reconcile_declaration_changes(
                &mut LazyOldSide::default(),
                &DeclarationChangeInput {
                    file_diff: &diff_text,
                    complete_single_file_diff: true,
                    file_path: "api.rs",
                    old_file_path: "api.rs",
                    syms: &syms,
                    hunks: super::super::HunkIndex::new(&hunks, Some(&facts)),
                    root,
                    source: new.as_bytes(),
                    lang_id: LangId::Rust,
                    facts: &facts,
                    reexport_moves: &reexport_moves,
                },
                &mut affected,
                &mut sig_changes,
            )
        };
        let new = "pub fn comments() -> u32 { 1 }\n";
        let old = "pub fn comments() -> usize {\n 1\n}\npub struct B;\n";
        for added in [
            "impl B { pub fn comments(&self) -> usize { 3 } }\n",
            "pub mod legacy { pub const comments: usize = 1; }\n",
        ] {
            let with_added = format!("{}{added}", old.replace(" 1", " 2"));
            assert!(
                proof(old, &with_added, false).rust_kind_changes.is_empty(),
                "{added}"
            );
        }
        assert_eq!(
            proof("pub fn comments() -> usize { 1 }\npub mod legacy { pub const comments: usize = 1; }\n", new, false).rust_kind_changes,
            HashSet::from(["comments".to_owned()])
        );
        assert_eq!(
            proof("pub fn comments() -> usize { 1 }\n", new, false).rust_function_names,
            HashSet::from(["comments".to_owned()])
        );
        assert_eq!(
            proof("pub fn comments() -> usize { 1 }\n", new, false).rust_free_function_names,
            HashSet::from(["comments".to_owned()])
        );
        let old_method = "pub struct B;\nimpl B { pub fn comments(&self) -> usize { 1 } }\n";
        let new_method = "pub struct B;\nimpl B { pub fn comments(&self, value: u32) -> usize { value as usize } }\n";
        assert!(
            proof(old_method, new_method, false)
                .rust_free_function_names
                .is_empty()
        );
        let associated = "struct B;\nimpl B {\n    fn comments(n: u8) {}\n}\n";
        let widened = associated.replace("u8", "u16");
        assert!(
            proof(associated, &widened, false)
                .rust_receiverless_associated_names
                .contains("comments")
        );
        for uncertain in [
            associated.replace("n: u8", "&self, n: u8"),
            associated.replace("n: u8", "mut self: Box<Self>, n: u8"),
            associated.replace("n: u8", "#[cfg(feature = \"x\")] n: u8"),
            associated.replace("    fn", "    #[rewrite]\n    fn"),
            format!("{associated}trait Other {{ fn r#comments(&self); }}\n"),
        ] {
            for (old, new) in [(&uncertain, &widened), (&widened, &uncertain)] {
                assert!(
                    proof(old, new, false)
                        .rust_receiverless_associated_names
                        .is_empty(),
                    "{old} -> {new}"
                );
            }
        }
        let mixed = format!("{associated}trait Other {{ fn r#comments(&self); }}\n");
        let changed = mixed.replace("n: u8", "n: u16");
        assert!(
            proof(&mixed, &changed, false)
                .rust_receiverless_associated_names
                .contains("comments")
        );
        // 引数の型に置ける const block やマクロは、別の型の impl も生みうる。
        for old_type in [
            "[u8; { struct Extra; impl Other for Extra { fn comments(&self) {} } 0 }]",
            "make_type!()",
        ] {
            let unknown = mixed.replace("n: u8", &format!("n: {old_type}"));
            for (old, new) in [(&unknown, &changed), (&changed, &unknown)] {
                assert!(
                    proof(old, new, false)
                        .rust_receiverless_associated_names
                        .is_empty(),
                    "{old} -> {new}"
                );
            }
        }
        for (old, new) in [
            ("pub const comments: usize = 1;\n", new),
            (
                "pub fn comments() -> usize { 1 }\n",
                "pub const comments: usize = 1;\n",
            ),
        ] {
            let result = proof(old, new, false);
            assert!(result.rust_function_names.is_empty());
            assert_eq!(
                result.rust_kind_changes,
                HashSet::from(["comments".to_owned()])
            );
        }
        assert!(
            proof("pub fn comments() -> usize { 1 }\n", new, false)
                .rust_kind_changes
                .is_empty()
        );
        assert!(
            proof("pub const comments: usize = 1;\n", new, true)
                .rust_kind_changes
                .is_empty()
        );
        for old in [
            "pub const comments: usize = 1;\n",
            "pub fn comments() -> usize { 1 }\npub mod values { pub const comments: usize = 1; }\n",
            "pub fn comments() -> usize { let broken = ; }\n",
            "make_functions!();\n",
        ] {
            assert!(
                proof(old, new, false).rust_function_names.is_empty(),
                "{old}"
            );
        }
        assert!(
            proof("pub fn comments() -> usize { 1 }\n", new, true)
                .rust_function_names
                .is_empty()
        );
        assert!(
            proof(
                "pub fn comments() -> usize { 1 }\n",
                "pub fn comments() -> u32 { let broken = ; }\n",
                false
            )
            .rust_function_names
            .is_empty()
        );
    }

    /// テスト用: `source` を解析し、名前が `name` のシンボルの宣言ヘッダを返す。
    fn header_of(lang_id: LangId, source: &str, name: &str) -> DeclarationHeader {
        let tree = parser::parse_source(source.as_bytes(), lang_id).expect("parse");
        let syms =
            symbols::extract_symbols(tree.root_node(), source.as_bytes(), lang_id).expect("syms");
        let symbol = syms
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("{lang_id}: symbol {name} not found in {syms:?}"));
        declaration_header(tree.root_node(), source.as_bytes(), symbol, lang_id)
            .unwrap_or_else(|| panic!("{lang_id}: header of {name} not extracted"))
    }

    /// テスト用: `old` → `new` の unified diff (context 3 行) を LCS で作る。
    /// 同じファイル内の移動が「削除 hunk + 追加 hunk」に分かれる、git と同じ形の diff にする。
    fn unified_diff(path: &str, old: &str, new: &str) -> String {
        let a: Vec<&str> = old.lines().collect();
        let b: Vec<&str> = new.lines().collect();
        let (n, m) = (a.len(), b.len());
        let mut lcs = vec![vec![0usize; m + 1]; n + 1];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                lcs[i][j] = if a[i] == b[j] {
                    lcs[i + 1][j + 1] + 1
                } else {
                    lcs[i + 1][j].max(lcs[i][j + 1])
                };
            }
        }
        // (種別, 次の old 行, 次の new 行)。' ' = 共通、'-' = 削除、'+' = 追加。
        let mut ops: Vec<(char, usize, usize)> = Vec::new();
        let (mut i, mut j) = (0, 0);
        while i < n || j < m {
            if i < n && j < m && a[i] == b[j] {
                ops.push((' ', i, j));
                i += 1;
                j += 1;
            } else if i < n && (j == m || lcs[i + 1][j] >= lcs[i][j + 1]) {
                ops.push(('-', i, j));
                i += 1;
            } else {
                ops.push(('+', i, j));
                j += 1;
            }
        }
        // 間の共通行が 6 行以下の変更は同じ hunk にまとめ、前後 3 行を context にする。
        let mut groups: Vec<(usize, usize)> = Vec::new();
        for (k, op) in ops.iter().enumerate() {
            if op.0 == ' ' {
                continue;
            }
            match groups.last_mut() {
                Some((_, last)) if k - *last <= 7 => *last = k,
                _ => groups.push((k, k)),
            }
        }
        let mut out = format!("--- a/{path}\n+++ b/{path}\n");
        for (first, last) in groups {
            let hunk = &ops[first.saturating_sub(3)..=(last + 3).min(ops.len() - 1)];
            let old_count = hunk.iter().filter(|op| op.0 != '+').count();
            let new_count = hunk.iter().filter(|op| op.0 != '-').count();
            let old_start = hunk[0].1 + usize::from(old_count > 0);
            let new_start = hunk[0].2 + usize::from(new_count > 0);
            out.push_str(&format!(
                "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
            ));
            for &(kind, i, j) in hunk {
                let text = if kind == '+' { b[j] } else { a[i] };
                out.push(kind);
                out.push_str(text);
                out.push('\n');
            }
        }
        out
    }

    /// テスト用: Pass 1 と同じ順 (affected 判定 → 行ベースのシグネチャ検出 → 本補完) で実行する。
    /// `reconcile` が false なら本補完を呼ばない (修正前の挙動)。
    fn run_pass1(
        lang_id: LangId,
        path: &str,
        old: &str,
        new: &str,
        reconcile: bool,
    ) -> (Vec<AffectedSymbol>, Vec<SignatureChange>) {
        run_pass1_with_extra_diff(lang_id, path, old, new, reconcile, "")
    }

    fn run_pass1_with_extra_diff(
        lang_id: LangId,
        path: &str,
        old: &str,
        new: &str,
        reconcile: bool,
        extra_diff: &str,
    ) -> (Vec<AffectedSymbol>, Vec<SignatureChange>) {
        let diff_text = unified_diff(path, old, new);
        let hunks = diff::parse_unified_diff(&diff_text)
            .into_iter()
            .find(|f| f.new_path == path)
            .expect("diff file")
            .hunks;
        let tree = parser::parse_source(new.as_bytes(), lang_id).expect("parse");
        let root = tree.root_node();
        let syms = symbols::extract_symbols(root, new.as_bytes(), lang_id).expect("syms");
        let facts = diff::extract_changed_line_facts(&diff_text, path);
        let reexport_moves =
            super::super::ReexportMoveIndex::build(&format!("{diff_text}{extra_diff}"));
        let mut affected = super::super::find_affected_symbols(&syms, &hunks, Some(&facts));
        let mut sig_changes =
            super::super::signature::detect_signature_changes(&diff_text, path, &affected, lang_id);
        if reconcile {
            reconcile_declaration_changes(
                &mut LazyOldSide::default(),
                &DeclarationChangeInput {
                    file_diff: &diff_text,
                    complete_single_file_diff: extra_diff.is_empty(),
                    file_path: path,
                    old_file_path: path,
                    syms: &syms,
                    hunks: super::super::HunkIndex::new(&hunks, Some(&facts)),
                    root,
                    source: new.as_bytes(),
                    lang_id,
                    facts: &facts,
                    reexport_moves: &reexport_moves,
                },
                &mut affected,
                &mut sig_changes,
            );
        }
        (affected, sig_changes)
    }

    fn change_type_of<'a>(affected: &'a [AffectedSymbol], name: &str) -> Option<&'a str> {
        affected
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.change_type.as_str())
    }

    /// 全言語で「継続行への引数追加はヘッダの変更」「本体だけの変更はヘッダの変更ではない」を
    /// 区別できること。`(言語, シンボル名, 変更前, 引数を追加, 本体だけ変更)`。
    #[test]
    fn multi_line_parameter_change_is_a_header_change_in_every_language() {
        let cases: &[(LangId, &str, &str, Option<&str>, &str)] = &[
            (
                LangId::Rust,
                "helper",
                "pub fn helper(\n    a: u32,\n) -> u32 {\n    a\n}\n",
                Some("pub fn helper(\n    a: u32,\n    b: u32,\n) -> u32 {\n    a\n}\n"),
                "pub fn helper(\n    a: u32,\n) -> u32 {\n    a + 1\n}\n",
            ),
            (
                LangId::Rust,
                "req",
                "pub trait T {\n    fn req(\n        &self,\n    ) -> u32;\n}\n",
                Some(
                    "pub trait T {\n    fn req(\n        &self,\n        a: u32,\n    ) -> u32;\n}\n",
                ),
                "pub trait T {\n    fn req(\n        &self,\n    ) -> u32;\n}\n",
            ),
            (
                LangId::Python,
                "helper",
                "def helper(\n    a,\n):\n    return a\n",
                Some("def helper(\n    a,\n    b,\n):\n    return a\n"),
                "def helper(\n    a,\n):\n    return a + 1\n",
            ),
            (
                LangId::Javascript,
                "helper",
                "export function helper(\n  a,\n) {\n  return a;\n}\n",
                Some("export function helper(\n  a,\n  b,\n) {\n  return a;\n}\n"),
                "export function helper(\n  a,\n) {\n  return a + 1;\n}\n",
            ),
            (
                LangId::Javascript,
                "arrow",
                "export const arrow = (\n  a,\n) => a;\n",
                Some("export const arrow = (\n  a,\n  b,\n) => a;\n"),
                "export const arrow = (\n  a,\n) => a + 1;\n",
            ),
            (
                LangId::Typescript,
                "meth",
                "class K {\n  meth(\n    a: number,\n  ): number {\n    return a;\n  }\n}\n",
                Some(
                    "class K {\n  meth(\n    a: number,\n    b: number,\n  ): number {\n    return a;\n  }\n}\n",
                ),
                "class K {\n  meth(\n    a: number,\n  ): number {\n    return a + 1;\n  }\n}\n",
            ),
            (
                LangId::Tsx,
                "helper",
                "export function helper(\n  a: number,\n): number {\n  return a;\n}\n",
                Some(
                    "export function helper(\n  a: number,\n  b: number,\n): number {\n  return a;\n}\n",
                ),
                "export function helper(\n  a: number,\n): number {\n  return a + 1;\n}\n",
            ),
            (
                LangId::Go,
                "Helper",
                "package main\n\nfunc Helper(\n\ta int,\n) int {\n\treturn a\n}\n",
                Some("package main\n\nfunc Helper(\n\ta int,\n\tb int,\n) int {\n\treturn a\n}\n"),
                "package main\n\nfunc Helper(\n\ta int,\n) int {\n\treturn a + 1\n}\n",
            ),
            (
                LangId::Java,
                "helper",
                "class A {\n    public int helper(\n        int a\n    ) {\n        return a;\n    }\n}\n",
                Some(
                    "class A {\n    public int helper(\n        int a,\n        int b\n    ) {\n        return a;\n    }\n}\n",
                ),
                "class A {\n    public int helper(\n        int a\n    ) {\n        return a + 1;\n    }\n}\n",
            ),
            (
                LangId::Kotlin,
                "helper",
                "fun helper(\n    a: Int,\n): Int {\n    return a\n}\n",
                Some("fun helper(\n    a: Int,\n    b: Int,\n): Int {\n    return a\n}\n"),
                "fun helper(\n    a: Int,\n): Int {\n    return a + 1\n}\n",
            ),
            (
                LangId::Swift,
                "helper",
                "func helper(\n    a: Int\n) -> Int {\n    return a\n}\n",
                Some("func helper(\n    a: Int,\n    b: Int\n) -> Int {\n    return a\n}\n"),
                "func helper(\n    a: Int\n) -> Int {\n    return a + 1\n}\n",
            ),
            (
                LangId::CSharp,
                "Helper",
                "class A {\n    public int Helper(\n        int a\n    )\n    {\n        return a;\n    }\n}\n",
                Some(
                    "class A {\n    public int Helper(\n        int a,\n        int b\n    )\n    {\n        return a;\n    }\n}\n",
                ),
                "class A {\n    public int Helper(\n        int a\n    )\n    {\n        return a + 1;\n    }\n}\n",
            ),
            (
                LangId::Php,
                "helper",
                "<?php\nfunction helper(\n    int $a\n): int {\n    return $a;\n}\n",
                Some(
                    "<?php\nfunction helper(\n    int $a,\n    int $b\n): int {\n    return $a;\n}\n",
                ),
                "<?php\nfunction helper(\n    int $a\n): int {\n    return $a + 1;\n}\n",
            ),
            (
                LangId::Ruby,
                "helper",
                "def helper(\n  a\n)\n  a\nend\n",
                Some("def helper(\n  a,\n  b\n)\n  a\nend\n"),
                "def helper(\n  a\n)\n  a + 1\nend\n",
            ),
            (
                LangId::C,
                "helper",
                "int helper(\n    int a\n) {\n    return a;\n}\n",
                Some("int helper(\n    int a,\n    int b\n) {\n    return a;\n}\n"),
                "int helper(\n    int a\n) {\n    return a + 1;\n}\n",
            ),
            (
                LangId::Cpp,
                "helper",
                "int helper(\n    int a\n) {\n    return a;\n}\n",
                Some("int helper(\n    int a,\n    int b\n) {\n    return a;\n}\n"),
                "int helper(\n    int a\n) {\n    return a + 1;\n}\n",
            ),
            (
                LangId::Zig,
                "helper",
                "pub fn helper(\n    a: u32,\n) u32 {\n    return a;\n}\n",
                Some("pub fn helper(\n    a: u32,\n    b: u32,\n) u32 {\n    return a;\n}\n"),
                "pub fn helper(\n    a: u32,\n) u32 {\n    return a + 1;\n}\n",
            ),
            // bash の関数は引数リストを持たない。本体だけの変更を区別できることだけ確かめる。
            (
                LangId::Bash,
                "helper",
                "helper() {\n  echo a\n}\n",
                None,
                "helper() {\n  echo b\n}\n",
            ),
        ];
        let mut covered: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for &(lang_id, name, old, param_added, body_changed) in cases {
            covered.insert(lang_id.to_string());
            let old_header = header_of(lang_id, old, name);
            let body_header = header_of(lang_id, body_changed, name);
            assert!(
                old_header.same_contract(&body_header),
                "{lang_id} {name}: 本体だけの変更をヘッダの変更と扱ってはいけない: {:?} vs {:?}",
                old_header.tokens,
                body_header.tokens
            );
            if let Some(param_added) = param_added {
                let param_header = header_of(lang_id, param_added, name);
                assert!(
                    old_header.is_multi_line(),
                    "{lang_id} {name}: 複数行のヘッダとして取り出すこと"
                );
                assert!(
                    !old_header.same_contract(&param_header),
                    "{lang_id} {name}: 継続行への引数追加はヘッダの変更: {:?}",
                    param_header.tokens
                );
            }
        }
        for &lang_id in LangId::ALL_TREE_SITTER {
            assert!(
                covered.contains(&lang_id.to_string()),
                "{lang_id} の検証ケースが無い"
            );
        }
    }

    /// 呼び出し契約が変わらない書き換えはヘッダの変更として扱わない (誤検出の抑制)。
    /// 対照として、同じ位置の型の変更は検出し続ける。
    #[test]
    fn contract_preserving_rewrites_are_not_header_changes() {
        let base = header_of(
            LangId::Rust,
            "pub fn helper(a: u32, b: &mut u32) -> u32 {\n    a\n}\n",
            "helper",
        );
        for (label, source) in [
            (
                "1 行 → 複数行 + 末尾カンマ",
                "pub fn helper(\n    a: u32,\n    b: &mut u32,\n) -> u32 {\n    a\n}\n",
            ),
            (
                "引数リスト内のコメント",
                "pub fn helper(\n    a: u32, // first\n    b: &mut u32,\n) -> u32 {\n    a\n}\n",
            ),
            (
                "束縛側の mut (呼び出し契約ではない)",
                "pub fn helper(\n    mut a: u32,\n    b: &mut u32,\n) -> u32 {\n    a\n}\n",
            ),
        ] {
            assert!(
                base.same_contract(&header_of(LangId::Rust, source, "helper")),
                "{label} はヘッダの変更ではない"
            );
        }
        // 対照: 型側の `&mut` → `&` は呼び出し契約の変更。
        assert!(!base.same_contract(&header_of(
            LangId::Rust,
            "pub fn helper(\n    a: u32,\n    b: &u32,\n) -> u32 {\n    a\n}\n",
            "helper",
        )));
        // 名前より前の行だけに置いた注釈はヘッダに含めない (行ベースの検出と同じ起点)。
        let java = "class A {\n    public int helper(int a) {\n        return a;\n    }\n}\n";
        let annotated = "class A {\n    @Deprecated\n    public int helper(int a) {\n        return a;\n    }\n}\n";
        assert!(
            header_of(LangId::Java, java, "helper").same_contract(&header_of(
                LangId::Java,
                annotated,
                "helper"
            ))
        );
    }

    /// 名前より前の行に書いた戻り値の型・型引数・受け手・修飾子の変更も、シグネチャの変更として拾う。
    #[test]
    fn changes_before_the_name_line_are_signature_changes() {
        for (lang_id, old, from, to, old_signature, new_signature) in [
            (
                LangId::C,
                "int\ntotal(int a)\n{\n    return a;\n}\n",
                "int\ntotal",
                "long\ntotal",
                "int total(int a)",
                "long total(int a)",
            ),
            (
                LangId::C,
                "static inline\nchar *\ntotal(\n    int a\n)\n{\n    return 0;\n}\n",
                "char *",
                "const char *",
                "static inline char * total(int a)",
                "static inline const char * total(int a)",
            ),
            // マクロのために読み取れない宣言でも、変わった字句は拾う。
            (
                LangId::C,
                "EXPORTED int\ntotal(int a)\n{\n    return a;\n}\n",
                "int\n",
                "long\n",
                "EXPORTED int total(int a)",
                "EXPORTED long total(int a)",
            ),
            (
                LangId::Cpp,
                "int\nRates::total(int a) const\n{\n    return a;\n}\n",
                "int\nRates",
                "[[nodiscard]] long\nRates",
                "int Rates::total(int a) const",
                "long Rates::total(int a) const",
            ),
            (
                LangId::CSharp,
                "class Rates\n{\n    public static async Task<int>\n        total(int a)\n    {\n        return a;\n    }\n}\n",
                "Task<int>",
                "Task<long>",
                "public static async Task<int> total(int a)",
                "public static async Task<long> total(int a)",
            ),
            (
                LangId::Java,
                "class Rates {\n    public static <T>\n    int total(T a) {\n        return 1;\n    }\n}\n",
                "<T>",
                "<T extends Number>",
                "public static <T> int total(T a)",
                "public static <T extends Number> int total(T a)",
            ),
            (
                LangId::Kotlin,
                "fun String\n    .total(a: Int): Int {\n    return a\n}\n",
                "String",
                "Int",
                "fun String .total(a: Int): Int",
                "fun Int .total(a: Int): Int",
            ),
            (
                LangId::Go,
                "package rates\n\nfunc (\n\tr *Rates,\n) total(a int) int {\n\treturn a\n}\n",
                "*Rates",
                "Rates",
                "func (r *Rates) total(a int) int",
                "func (r Rates) total(a int) int",
            ),
            (
                LangId::Php,
                "<?php\nclass Rates\n{\n    public static\n    function total(int $a): int\n    {\n        return $a;\n    }\n}\n",
                "public static",
                "public",
                "public static function total(int $a): int",
                "public function total(int $a): int",
            ),
            (
                LangId::Swift,
                "class Rates {\n    public static\n    func total(_ a: Int) -> Int {\n        return a\n    }\n}\n",
                "public static",
                "public",
                "public static func total(_ a: Int) -> Int",
                "public func total(_ a: Int) -> Int",
            ),
            (
                LangId::Typescript,
                "export async function\ntotal(a: number): Promise<number> {\n  return a;\n}\n",
                "async function",
                "function",
                "async function total(a: number): Promise<number>",
                "function total(a: number): Promise<number>",
            ),
            (
                LangId::Rust,
                "pub unsafe\nfn total(a: u32) -> u32 {\n    a\n}\n",
                "pub unsafe",
                "pub",
                "pub unsafe fn total(a: u32) -> u32",
                "pub fn total(a: u32) -> u32",
            ),
            (
                LangId::Zig,
                "pub inline\nfn total(a: u32) u32 {\n    return a;\n}\n",
                "pub inline",
                "pub",
                "pub inline fn total(a: u32) u32",
                "pub fn total(a: u32) u32",
            ),
        ] {
            assert!(old.contains(from), "{lang_id}: {from}");
            let new = old.replacen(from, to, 1);
            let (affected, changes) = run_pass1(lang_id, "rates", old, &new, true);
            assert_eq!(change_type_of(&affected, "total"), Some("modified"));
            let changes: Vec<(&str, &str, &str)> = changes
                .iter()
                .map(|change| {
                    let signatures = (&change.old_signature, &change.new_signature);
                    (
                        change.name.as_str(),
                        signatures.0.as_str(),
                        signatures.1.as_str(),
                    )
                })
                .collect();
            assert_eq!(
                changes,
                [("total", old_signature, new_signature)],
                "{lang_id}"
            );
        }
    }

    /// 名前より前の行を触っても、注釈・コメント・改行の位置・修飾子の順だけなら、シグネチャの変更にしない。
    #[test]
    fn rewrites_before_the_name_line_are_not_signature_changes() {
        let c = "extern inline char *\ntotal(int a)\n{\n    return 0;\n}\n";
        let java = "class Rates {\n    public static int\n    total(int a) {\n        return a;\n    }\n}\n";
        let csharp = "class Rates\n{\n    public static int\n    total(int a)\n    {\n        return a;\n    }\n}\n";
        let go = "package rates\n\nfunc (\n\tr *Rates,\n) total(a int) int {\n\treturn a\n}\n";
        for (lang_id, old, from, to) in [
            (LangId::C, c, "char *\n", "char * /* 名前 */\n"),
            (LangId::C, c, "extern", "/* 名前 */\nextern"),
            (LangId::C, c, "return 0", "return \"\""),
            (LangId::C, c, "char *\n", "char *"),
            (LangId::C, c, "extern inline", "extern\ninline"),
            (LangId::C, c, "extern inline", "inline extern"),
            (LangId::C, c, "extern", "__attribute__((cold)) extern"),
            (LangId::Cpp, c, "extern", "[[nodiscard]]\nextern"),
            (LangId::Java, java, "public static", "static public"),
            (
                LangId::Java,
                java,
                "public static",
                "@Cached({1, 2})\n    public static",
            ),
            (LangId::Java, java, "public static", "public @Cached static"),
            (
                LangId::CSharp,
                csharp,
                "public static",
                "[Cached]\n    public static",
            ),
            (LangId::CSharp, csharp, "public static", "static public"),
            (LangId::Go, go, "\tr *", "\trates *"),
            (LangId::Go, go, "(\n\tr *Rates,\n)", "(r *Rates)"),
        ] {
            assert!(old.contains(from), "{lang_id}: {from}");
            let new = old.replacen(from, to, 1);
            let (_, changes) = run_pass1(lang_id, "rates", old, &new, true);
            assert!(changes.is_empty(), "{lang_id}: {new}\n{changes:?}");
        }
    }

    #[test]
    fn rust_one_line_body_change_cancels_only_proven_signature_noise() {
        let old = "pub fn helper() -> u8 { 1 }\n";
        let body_only = "pub fn helper() -> u8 { 2 }\n";
        let (_, raw) = run_pass1(LangId::Rust, "src/lib.rs", old, body_only, false);
        assert!(raw.iter().any(|change| change.name == "helper"), "{raw:?}");
        let (affected, reconciled) = run_pass1(LangId::Rust, "src/lib.rs", old, body_only, true);
        assert_eq!(change_type_of(&affected, "helper"), Some("modified"));
        assert!(reconciled.is_empty(), "{reconciled:?}");

        let attributed_old = "#[cfg(feature = \"same\")]\npub fn helper() -> u8 { 1 }\n";
        let attributed_new = "#[cfg(feature = \"same\")]\npub fn helper() -> u8 { 2 }\n";
        let (_, signatures) = run_pass1(
            LangId::Rust,
            "src/lib.rs",
            attributed_old,
            attributed_new,
            true,
        );
        assert!(signatures.is_empty(), "{signatures:?}");

        for changed in [
            "pub fn helper() -> u16 { 2 }\n",
            "pub fn helper(value: u8) -> u8 { value }\n",
            "#[cfg(feature = \"new\")] pub fn helper() -> u8 { 2 }\n",
            "#[cfg(feature = \"new\")]\npub fn helper() -> u8 { 2 }\n",
            "#![cfg(feature = \"new\")]\npub fn helper() -> u8 { 2 }\n",
        ] {
            let (_, signatures) = run_pass1(LangId::Rust, "src/lib.rs", old, changed, true);
            assert!(
                signatures.iter().any(|change| change.name == "helper"),
                "{changed}: {signatures:?}"
            );
        }

        for (old, changed) in [
            (
                "#[cfg(feature = \"old\")] impl Owner { pub fn helper() -> u8 { 1 } }\n",
                "#[cfg(feature = \"new\")] impl Owner { pub fn helper() -> u8 { 2 } }\n",
            ),
            (
                "#[cfg(feature = \"old\")] mod inner { pub fn helper() -> u8 { 1 } }\n",
                "#[cfg(feature = \"new\")] mod inner { pub fn helper() -> u8 { 2 } }\n",
            ),
        ] {
            let (_, signatures) = run_pass1(LangId::Rust, "src/lib.rs", old, changed, true);
            assert!(
                signatures.iter().any(|change| change.name == "helper"),
                "{changed}: {signatures:?}"
            );
        }

        // 同名の宣言がほかにもあるときは、どの宣言の見出しも同じときだけ取り消す。
        let duplicate = "pub struct A;\nimpl A { pub fn helper(&self) -> u8 { 1 } }\npub fn helper() -> u8 { 1 }\n";
        for (from, to, is_reported) in [
            ("helper() -> u8 { 1 }", "helper() -> u8 { 2 }", false),
            ("helper() -> u8 { 1 }", "helper() -> u16 { 2 }", true),
            (
                "helper(&self) -> u8 { 1 }",
                "helper(&self, n: u8) -> u8 { n }",
                true,
            ),
        ] {
            assert!(duplicate.contains(from));
            let changed = duplicate.replacen(from, to, 1);
            let (_, signatures) = run_pass1(LangId::Rust, "src/lib.rs", duplicate, &changed, true);
            assert_eq!(
                signatures.iter().any(|change| change.name == "helper"),
                is_reported,
                "{changed}: {signatures:?}"
            );
        }

        let malformed = "pub fn helper() -> u8 { 2 }\nfn broken(\n";
        let (_, signatures) = run_pass1(LangId::Rust, "src/lib.rs", old, malformed, true);
        assert!(
            signatures.iter().any(|change| change.name == "helper"),
            "{signatures:?}"
        );
    }

    /// 引数の束縛に付く `mut` だけの差は宣言ヘッダの契約を変えない (`mut self`、パターンの
    /// 中、本体の無い宣言)。1 行の関数で本体と同時に変えても、本体だけの変更として取り消す。
    /// 対照: 型の `mut` (`&mut self`・`&mut T`) は契約の変更として残す。
    #[test]
    fn rust_binding_mut_is_not_a_header_change() {
        let same = |old: &str, new: &str, name: &str| {
            header_of(LangId::Rust, old, name).same_contract(&header_of(LangId::Rust, new, name))
        };
        for (old, new, name) in [
            (
                "impl S {\n    pub fn take(\n        self,\n    ) -> u32 {\n        1\n    }\n}\n",
                "impl S {\n    pub fn take(\n        mut self,\n    ) -> u32 {\n        1\n    }\n}\n",
                "take",
            ),
            (
                "pub fn sum((a, b): (u32, u32), S { v, ref z }: S) -> u32 { 0 }\n",
                "pub fn sum((mut a, b): (u32, u32), S { mut v, ref mut z }: S) -> u32 { 0 }\n",
                "sum",
            ),
            (
                "pub trait T {\n    fn g(self) -> u32;\n}\n",
                "pub trait T {\n    fn g(mut self) -> u32;\n}\n",
                "g",
            ),
        ] {
            assert!(same(old, new, name), "{new}");
        }
        for (old, new, name) in [
            (
                "impl S {\n    pub fn take(&self) -> u32 { 1 }\n}\n",
                "impl S {\n    pub fn take(&mut self) -> u32 { 1 }\n}\n",
                "take",
            ),
            (
                "pub fn add(x: &u32) -> u32 { 0 }\n",
                "pub fn add(x: &mut u32) -> u32 { 0 }\n",
                "add",
            ),
        ] {
            assert!(!same(old, new, name), "{new}");
        }

        let old = "pub struct S;\nimpl S {\n    pub fn take(self) -> u8 { 1 }\n}\n";
        let new = "pub struct S;\nimpl S {\n    pub fn take(mut self) -> u8 { 2 }\n}\n";
        let (_, raw) = run_pass1(LangId::Rust, "src/lib.rs", old, new, false);
        assert!(raw.iter().any(|change| change.name == "take"), "{raw:?}");
        let (_, reconciled) = run_pass1(LangId::Rust, "src/lib.rs", old, new, true);
        assert!(reconciled.is_empty(), "{reconciled:?}");
        let type_mut = "pub struct S;\nimpl S {\n    pub fn take(&mut self) -> u8 { 2 }\n}\n";
        let old_ref = "pub struct S;\nimpl S {\n    pub fn take(&self) -> u8 { 1 }\n}\n";
        let (_, signatures) = run_pass1(LangId::Rust, "src/lib.rs", old_ref, type_mut, true);
        assert!(
            signatures.iter().any(|change| change.name == "take"),
            "{signatures:?}"
        );
    }

    /// 関数に `const` を足しただけのヘッダ変更は、シグネチャ変更を残したまま証明に載せる。
    /// 別名の束縛先の変更や、旧新でパスの違う (rename の) 差分では載せない。
    #[test]
    fn rust_const_addition_is_proven_only_with_unchanged_bindings_and_path() {
        let path = "src/lib.rs";
        let plain = "pub struct S;\nimpl S {\n    pub fn label(&self, x: u8) -> u8 {\n        x\n    }\n}\n";
        let constant = plain.replace("pub fn label", "pub const fn label");
        let aliased = |alias: &str, qualifier: &str| {
            format!(
                "type Original = {alias};\nuse self::Original as Arg;\npub {qualifier}fn label(x: Arg) -> u8 {{\n    0\n}}\n"
            )
        };
        for (old, new, old_path, proven) in [
            (plain.to_string(), constant.clone(), path, true),
            (plain.to_string(), constant, "src/old.rs", false),
            (aliased("u8", ""), aliased("u8", "const "), path, true),
            (aliased("u8", ""), aliased("u16", "const "), path, false),
        ] {
            let diff_text = unified_diff(path, &old, &new);
            let hunks = diff::parse_unified_diff(&diff_text)
                .into_iter()
                .find(|file| file.new_path == path)
                .expect("diff file")
                .hunks;
            let tree = parser::parse_source(new.as_bytes(), LangId::Rust).expect("parse");
            let root = tree.root_node();
            let syms = symbols::extract_symbols(root, new.as_bytes(), LangId::Rust).expect("syms");
            let facts = diff::extract_changed_line_facts(&diff_text, path);
            let reexport_moves = super::super::ReexportMoveIndex::build(&diff_text);
            let mut affected = super::super::find_affected_symbols(&syms, &hunks, Some(&facts));
            let mut sig_changes = super::super::signature::detect_signature_changes(
                &diff_text,
                path,
                &affected,
                LangId::Rust,
            );
            let proof = reconcile_declaration_changes(
                &mut LazyOldSide::default(),
                &DeclarationChangeInput {
                    file_diff: &diff_text,
                    complete_single_file_diff: path == old_path,
                    file_path: path,
                    old_file_path: old_path,
                    syms: &syms,
                    hunks: super::super::HunkIndex::new(&hunks, Some(&facts)),
                    root,
                    source: new.as_bytes(),
                    lang_id: LangId::Rust,
                    facts: &facts,
                    reexport_moves: &reexport_moves,
                },
                &mut affected,
                &mut sig_changes,
            );
            assert_eq!(
                proof.rust_const_additions.contains("label"),
                proven,
                "{old_path}: {new}"
            );
            assert!(
                sig_changes.iter().any(|change| change.name == "label"),
                "{new}: {sig_changes:?}"
            );
        }
    }

    /// 複数行の引数リストの継続行だけを変えた変更を、シグネチャ変更として記録する。
    /// 行ベースの検出は関数名を含む行同士しか比べないため、補完が無いと「本体だけの変更」扱いで
    /// cross-file 検索から落ちていた。
    #[test]
    fn multi_line_parameter_addition_is_recorded_as_signature_change() {
        let old = "pub fn helper(\n    a: u32,\n) -> u32 {\n    a\n}\n";
        let new = "pub fn helper(\n    a: u32,\n    b: u32,\n) -> u32 {\n    a\n}\n";
        let (_, before) = run_pass1(LangId::Rust, "src/util.rs", old, new, false);
        assert!(
            before.is_empty(),
            "前提: 行ベースの検出だけでは拾えない: {before:?}"
        );

        let (affected, sig_changes) = run_pass1(LangId::Rust, "src/util.rs", old, new, true);
        assert_eq!(change_type_of(&affected, "helper"), Some("modified"));
        assert_eq!(sig_changes.len(), 1, "{sig_changes:?}");
        assert_eq!(sig_changes[0].old_signature, "pub fn helper(a: u32) -> u32");
        assert_eq!(
            sig_changes[0].new_signature,
            "pub fn helper(a: u32, b: u32) -> u32"
        );

        // 対照: 同じ関数の本体だけの変更はシグネチャ変更にしない。
        let body_only = "pub fn helper(\n    a: u32,\n) -> u32 {\n    a + 1\n}\n";
        let (_, sig_changes) = run_pass1(LangId::Rust, "src/util.rs", old, body_only, true);
        assert!(sig_changes.is_empty(), "{sig_changes:?}");

        // JS/TS の関数を束縛した変数 (`const f = (...) => ...`) も同じ。
        let old_ts = "export const arrow = (\n  a: number,\n): number => a;\n";
        let new_ts = "export const arrow = (\n  a: number,\n  b: number,\n): number => a;\n";
        let (_, sig_changes) = run_pass1(LangId::Typescript, "src/a.ts", old_ts, new_ts, true);
        assert_eq!(sig_changes.len(), 1, "{sig_changes:?}");
        let body_ts = "export const arrow = (\n  a: number,\n): number => a + 1;\n";
        let (_, sig_changes) = run_pass1(LangId::Typescript, "src/a.ts", old_ts, body_ts, true);
        assert!(sig_changes.is_empty(), "{sig_changes:?}");
    }

    /// 同じファイル内で移動しつつシグネチャを変えた関数は "added" ではなく "modified"。
    /// 移動先の hunk は純追加なので "added" と判定され、フィルタ 6 で cross-file 検索から
    /// 外れて呼び出し側を見逃していた。
    #[test]
    fn moved_function_with_signature_change_is_modified_not_added() {
        let old = "pub fn helper(a: u32) -> u32 {\n    a + 1\n}\n\npub fn other() -> u32 {\n    1\n}\n\npub fn third() -> u32 {\n    3\n}\n\npub fn fourth() -> u32 {\n    4\n}\n";
        let moved_changed = "pub fn other() -> u32 {\n    1\n}\n\npub fn third() -> u32 {\n    3\n}\n\npub fn fourth() -> u32 {\n    4\n}\n\npub fn helper(a: u32, b: u32) -> u32 {\n    a + b\n}\n";
        let (before, _) = run_pass1(LangId::Rust, "src/util.rs", old, moved_changed, false);
        assert_eq!(
            change_type_of(&before, "helper"),
            Some("added"),
            "前提: 移動先の hunk は純追加なので行ベースでは added になる"
        );
        let (affected, sig_changes) =
            run_pass1(LangId::Rust, "src/util.rs", old, moved_changed, true);
        assert_eq!(change_type_of(&affected, "helper"), Some("modified"));
        assert!(
            sig_changes.iter().any(|sc| sc.name == "helper"),
            "{sig_changes:?}"
        );

        // 複数行のヘッダで移動 + 引数追加 (関数名の行が変わらないので行ベースでは拾えない)。
        let old_ml = "pub fn helper(\n    a: u32,\n) -> u32 {\n    a\n}\n\npub fn other() -> u32 {\n    1\n}\n\npub fn third() -> u32 {\n    3\n}\n\npub fn fourth() -> u32 {\n    4\n}\n";
        let moved_ml = "pub fn other() -> u32 {\n    1\n}\n\npub fn third() -> u32 {\n    3\n}\n\npub fn fourth() -> u32 {\n    4\n}\n\npub fn helper(\n    a: u32,\n    b: u32,\n) -> u32 {\n    a\n}\n";
        let (affected, sig_changes) =
            run_pass1(LangId::Rust, "src/util.rs", old_ml, moved_ml, true);
        assert_eq!(change_type_of(&affected, "helper"), Some("modified"));
        assert_eq!(sig_changes.len(), 1, "{sig_changes:?}");
        assert_eq!(
            sig_changes[0].new_signature,
            "pub fn helper(a: u32, b: u32) -> u32"
        );

        // 対照: 呼び出し契約を変えない移動 (純粋な移動 / 本体だけの変更) は従来どおり added。
        for (label, new) in [
            (
                "純粋な移動",
                "pub fn other() -> u32 {\n    1\n}\n\npub fn third() -> u32 {\n    3\n}\n\npub fn fourth() -> u32 {\n    4\n}\n\npub fn helper(a: u32) -> u32 {\n    a + 1\n}\n",
            ),
            (
                "移動 + 本体だけの変更",
                "pub fn other() -> u32 {\n    1\n}\n\npub fn third() -> u32 {\n    3\n}\n\npub fn fourth() -> u32 {\n    4\n}\n\npub fn helper(a: u32) -> u32 {\n    a + 2\n}\n",
            ),
        ] {
            let (affected, sig_changes) = run_pass1(LangId::Rust, "src/util.rs", old, new, true);
            assert_eq!(
                change_type_of(&affected, "helper"),
                Some("added"),
                "{label}: {affected:?}"
            );
            assert!(sig_changes.is_empty(), "{label}: {sig_changes:?}");
        }

        // 対照: 同じ名前でも別の型のメソッド (container 違い) の追加は移動ではない。
        // 変更同士を 7 行以上離し、B::run の追加を独立した純追加 hunk にする
        // (近接すると削除を含む混在 hunk になり、行ベースで既に modified になる)。
        let old_impl = "pub struct A;\npub struct B;\n\nimpl A {\n    pub fn run(&self, x: u32) -> u32 {\n        x\n    }\n}\n\npub fn f1() -> u32 {\n    1\n}\n\npub fn f2() -> u32 {\n    2\n}\n";
        let new_impl = "pub struct A;\npub struct B;\n\nimpl A {\n    pub fn run(&self, x: u64) -> u64 {\n        x\n    }\n}\n\npub fn f1() -> u32 {\n    1\n}\n\npub fn f2() -> u32 {\n    2\n}\n\nimpl B {\n    pub fn run(&self) -> u32 {\n        0\n    }\n}\n";
        let (affected, _) = run_pass1(LangId::Rust, "src/util.rs", old_impl, new_impl, true);
        let mut run_change_types: Vec<&str> = affected
            .iter()
            .filter(|a| a.name == "run")
            .map(|a| a.change_type.as_str())
            .collect();
        run_change_types.sort_unstable();
        assert_eq!(
            run_change_types,
            vec!["added", "modified"],
            "A::run はその場の変更、B::run は新規追加のまま: {affected:?}"
        );
    }

    /// 同名のオーバーロードを足した変更を、既存の宣言の「移動 + シグネチャ変更」と取り違えない。
    /// (1) 既存の `f(int a)` の本体をその場で書き換えた場合、行が 1 行でも削除された宣言を
    /// 移動元とみなすと、足した `f(int a, int b)` の移動元と誤認する。(2) 既存の `f(int a)` を
    /// 契約を変えずに移動した場合、移動元の `f(int a)` は移動後の自分自身に引き継がれており、
    /// 足した方の移動元ではない。どちらも呼び出し側を壊さない変更なのにブロックしていた。
    #[test]
    fn adding_overload_is_not_mistaken_for_move_of_existing_declaration() {
        let others = "\n    public int g() {\n        return 1;\n    }\n\n    public int h() {\n        return 2;\n    }\n\n    public int k() {\n        return 3;\n    }\n";
        let overload = "\n    public int f(int a, int b) {\n        return a + b;\n    }\n";
        let multi_line_f = |body: &str| {
            format!(
                "    public int f(int a) {{\n        int x = a + {body};\n        return x;\n    }}\n"
            )
        };
        let cases = [
            (
                "既存の宣言の本体だけを書き換え",
                format!("class Calc {{\n{}{others}}}\n", multi_line_f("1")),
                format!("class Calc {{\n{}{others}{overload}}}\n", multi_line_f("2")),
                vec!["added", "modified"],
            ),
            (
                "既存の宣言を移動 (契約は同じ) + オーバーロードを追加",
                format!("class Calc {{\n{}{others}}}\n", multi_line_f("1")),
                format!("class Calc {{{others}\n{}{overload}}}\n", multi_line_f("1")),
                vec!["added", "added"],
            ),
        ];
        for (label, old, new, expected) in &cases {
            let (affected, sig_changes) = run_pass1(LangId::Java, "Calc.java", old, new, true);
            let mut change_types: Vec<&str> = affected
                .iter()
                .filter(|a| a.name == "f")
                .map(|a| a.change_type.as_str())
                .collect();
            change_types.sort_unstable();
            assert_eq!(
                &change_types, expected,
                "{label}: 足したオーバーロードは新規追加のまま: {affected:?}"
            );
            assert!(sig_changes.is_empty(), "{label}: {sig_changes:?}");
        }

        // 対照: 元の宣言が消え、離れた位置に契約の違う同名の宣言が現れたら移動 + 変更。
        let old = format!("class Calc {{\n{}{others}}}\n", multi_line_f("1"));
        let new = format!("class Calc {{{others}{overload}}}\n");
        let (affected, sig_changes) = run_pass1(LangId::Java, "Calc.java", &old, &new, true);
        assert_eq!(
            change_type_of(&affected, "f"),
            Some("modified"),
            "{affected:?}"
        );
        assert_eq!(sig_changes.len(), 1, "{sig_changes:?}");
    }

    /// 移動しただけの同一行 (名前を含みシグネチャらしく見える囮行) を、行ベースの検出が
    /// 削除側・追加側の両方で最初に拾っても、それがこの宣言自身の行でなければ AST の
    /// ヘッダ比較で補う。旧実装は「それらしい行が両側にある」だけで行比較の結論 (囮行同士が
    /// 同じ = 変更なし) を採り、本物のヘッダの戻り値型・引数の変更を見逃していた。
    #[test]
    fn moved_decoy_line_does_not_hide_signature_change() {
        let path = "src/a.ts";
        let decoy = "export const run = async () => foo(1);\n";
        let bar = "export function bar(): number {\n  return 2;\n}\n";
        let foo = |header: &str, body: &str| format!("{header}\n  {body}\n}}\n");
        let old = format!(
            "{decoy}{bar}{}",
            foo("export function foo(x: number): number {", "return x;")
        );
        for (label, header, body) in [
            (
                "戻り値型の変更",
                "export function foo(x: number): string {",
                "return String(x);",
            ),
            (
                "引数の追加",
                "export function foo(x: number, y: number): number {",
                "return x + y;",
            ),
        ] {
            let expected = header.trim_end_matches(" {");
            // 囮行を foo の直前へ動かす (修正前に見逃した形) / 動かさない (対照)。
            for (variant, new) in [
                ("囮行を移動", format!("{bar}{decoy}{}", foo(header, body))),
                (
                    "囮行はそのまま",
                    format!("{decoy}{bar}{}", foo(header, body)),
                ),
            ] {
                let (affected, sig_changes) = run_pass1(LangId::Typescript, path, &old, &new, true);
                assert_eq!(
                    change_type_of(&affected, "foo"),
                    Some("modified"),
                    "{label} / {variant}: {affected:?}"
                );
                let change = sig_changes
                    .iter()
                    .find(|sc| sc.name == "foo")
                    .unwrap_or_else(|| panic!("{label} / {variant}: {sig_changes:?}"));
                // 行比較で検出した場合は行全体 (末尾の ` {` 付き)、AST 比較で補った場合は
                // ヘッダだけが入る。どちらでも変更後のヘッダを指していることを確かめる。
                assert!(
                    change.new_signature.starts_with(expected),
                    "{label} / {variant}: {change:?}"
                );
            }
        }
        // 対照: 囮行を動かしたうえで foo の本体だけを変えた場合はシグネチャ変更にしない。
        let body_only = format!(
            "{bar}{decoy}{}",
            foo("export function foo(x: number): number {", "return x + 0;")
        );
        let (_, sig_changes) = run_pass1(LangId::Typescript, path, &old, &body_only, true);
        assert!(
            !sig_changes.iter().any(|sc| sc.name == "foo"),
            "{sig_changes:?}"
        );
    }

    /// 修正前の再帰版 (浅い入力で反復版と比べるためだけに残す)。
    fn collect_rust_use_tree_bindings_recursive(
        node: Node<'_>,
        source: &[u8],
        names: &mut HashSet<String>,
        uncertain: &mut bool,
    ) {
        match node.kind() {
            "identifier" => match node.utf8_text(source) {
                Ok(name) => {
                    names.insert(name.to_string());
                }
                Err(_) => *uncertain = true,
            },
            "scoped_identifier" => match node.child_by_field_name("name") {
                Some(leaf) => {
                    collect_rust_use_tree_bindings_recursive(leaf, source, names, uncertain)
                }
                None => *uncertain = true,
            },
            "use_as_clause" => {
                let mut cursor = node.walk();
                match node.named_children(&mut cursor).last() {
                    Some(alias) => {
                        collect_rust_use_tree_bindings_recursive(alias, source, names, uncertain)
                    }
                    None => *uncertain = true,
                }
            }
            "scoped_use_list" => match node.child_by_field_name("list") {
                Some(list) => {
                    collect_rust_use_tree_bindings_recursive(list, source, names, uncertain)
                }
                None => *uncertain = true,
            },
            "use_list" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    collect_rust_use_tree_bindings_recursive(child, source, names, uncertain);
                }
            }
            _ => *uncertain = true,
        }
    }

    /// 反復に書き換えた use の束縛名の収集が、浅い入力で修正前の再帰版と同じ名前の集合と
    /// 不確実の印を返す (別名・入れ子の group・`self`・glob を含む)。
    #[test]
    fn iterative_use_binding_collection_matches_recursive_version() {
        let source = b"use a::b;\nuse c::{d, e::{f, g as h}};\nuse i::{self, j::*};\nuse k as l;\nuse {m, n::{o::{p, q}}};\nuse crate::r::{s as _, t};\n";
        let tree = parser::parse_source(source, LangId::Rust).unwrap();
        let mut cursor = tree.root_node().walk();
        let mut checked = 0;
        for item in tree.root_node().named_children(&mut cursor) {
            let argument = item.child_by_field_name("argument").unwrap();
            let (mut names, mut uncertain) = (HashSet::new(), false);
            let glob = collect_rust_use_tree_bindings(argument, source, &mut names, &mut uncertain);
            let (mut expected, mut expected_uncertain) = (HashSet::new(), false);
            collect_rust_use_tree_bindings_recursive(
                argument,
                source,
                &mut expected,
                &mut expected_uncertain,
            );
            assert_eq!(
                (names, uncertain || glob),
                (expected, expected_uncertain),
                "{}",
                item.utf8_text(source).unwrap()
            );
            checked += 1;
        }
        assert_eq!(checked, 6);
    }
}
