//! TS/TSX/JS 固有のシグネチャ解析と互換 API 変更判定ヘルパー
//! (React HOC ラップ / object member / 末尾 optional 引数 / 引数なし→省略可能 destructured)。

use anyhow::Result;
use rayon::prelude::*;
use std::collections::{BTreeSet, HashMap, HashSet};

use crate::engine::node_index::NameNodes;
use crate::engine::parser;
use crate::models::review::CompatibleApiModification;

use super::js_names::{JsNames, JsTree};
use super::source_pair::{CompatibleModSite, SharedSourcePair, SignatureSourceCache};
use super::{ApiClosureCaches, ApiRefIndex, has_blocking_value_usage};

mod added_props;
mod callable;
mod callback_contract;
mod constructor_params;
mod dependency_changes;
mod function_params;
mod installed_types;
mod literal_union;
pub(super) mod module_targets;
mod nullable_input;
mod object_members;
mod outside;
mod pattern_extension;
mod react;
mod react_memo;
mod removed_params;
mod removed_props;
mod repository_audit;
mod source_scan;
mod type_dependencies;
pub(crate) mod type_members;
pub(crate) use dependency_changes::compatible_dependencies_unchanged;
pub(crate) use dependency_changes::{DependencyChanges, DependencySnapshot, DependencyStatus};

use super::signature_tokens::{
    SigTokens, js_literal_text, node_signature_tokens, signature_tokens_in_range,
};
pub(super) use callable::ts_const_value_header_guard;
use callable::with_resolved_ts_callable_pair;

pub(crate) use callback_contract::{
    FixedCallbackCache, detect_fixed_callback_contract_compatible_mod,
};
pub(crate) use function_params::*;
pub(crate) use literal_union::*;
pub(crate) use nullable_input::{
    collect_nullable_type_evidence, detect_nullable_input_compatible_mod,
};
pub(crate) use object_members::*;
pub(super) use pattern_extension::inferred_parameter_pattern;
pub(crate) use react::*;
pub(crate) use react_memo::ReactMemoCache;
pub(super) use removed_params::proof_source;
pub(crate) use removed_params::{
    OptionalRemovalCache, detect_trailing_optional_params_removed_compatible_mod,
    optional_removal_words,
};
pub(crate) use removed_props::{
    ProvenPropertyRemoval, detect_optional_object_props_removed_compatible_mod,
    prove_local_alias_property_removal,
};
pub(crate) use removed_props::{
    RemovedParameterProps, call_omits_removed_props, removed_parameter_props,
};
pub(super) use repository_audit::repository_jsdoc_imports;
pub(super) use type_dependencies::local_type_values;
pub(super) use type_members::ModuleSyntax;
pub(crate) use type_members::{
    classify_member_property_removal, classify_member_type_narrowing,
    classify_required_member_addition, detect_trailing_default_type_params_compatible_mod,
    detect_type_members_compatible_mod,
};

/// TS/TSX/JS 全体を対象にする判定器の言語ゲート。
const TS_JS_LANGS: &[crate::language::LangId] = &[
    crate::language::LangId::Typescript,
    crate::language::LangId::Tsx,
    crate::language::LangId::Javascript,
];

/// トップレベル関数 / class method の AST 解決を要する判定器の言語ゲート (JS を含まない)。
const TS_ONLY_LANGS: &[crate::language::LangId] = &[
    crate::language::LangId::Typescript,
    crate::language::LangId::Tsx,
];

/// TypeScript の有限 literal union を決定的な集合へ正規化するための値。
///
/// string / number は raw token を保持する。`"x"` と `'x'`、`1` と `1.0` のような
/// 実行上は同値になりうる表記まで同一視すると escape / 数値正規化が必要になるため、
/// 現段階では保守的に別値として扱う。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum TsLiteralValue {
    String(String),
    Number(String),
    Boolean(bool),
    Null,
}

/// 同一ファイル内の `type` alias を有限 literal 集合へ評価する。
///
/// 対応範囲は literal / union / 冗長括弧 / 同一ファイル内の一意な alias chain のみ。
/// import 越し、非 literal、循環、多重宣言、parse error は `None` に倒し、呼び出し側が
/// blocking な `api.mod` を維持できるようにする。
fn eval_named_literal_union(tree: JsTree<'_>, name: &str) -> Option<BTreeSet<TsLiteralValue>> {
    let value = unique_top_level_type_alias_value(tree, name)?;
    let mut visiting = BTreeSet::new();
    visiting.insert(name.to_string());
    eval_literal_union(value, tree, &mut visiting, 0)
}

fn eval_literal_union(
    node: tree_sitter::Node<'_>,
    tree: JsTree<'_>,
    visiting: &mut BTreeSet<String>,
    depth: usize,
) -> Option<BTreeSet<TsLiteralValue>> {
    const MAX_ALIAS_DEPTH: usize = 32;
    let source = tree.source;
    if depth > MAX_ALIAS_DEPTH {
        return None;
    }

    match node.kind() {
        "parenthesized_type" => {
            let inner = node.named_child(0)?;
            eval_literal_union(inner, tree, visiting, depth + 1)
        }
        "union_type" => {
            let mut values = BTreeSet::new();
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                values.extend(eval_literal_union(child, tree, visiting, depth + 1)?);
            }
            (!values.is_empty()).then_some(values)
        }
        "literal_type" => {
            let literal = node.named_child(0)?;
            let value = match literal.kind() {
                "string" => TsLiteralValue::String(literal.utf8_text(source).ok()?.to_string()),
                "number" => TsLiteralValue::Number(literal.utf8_text(source).ok()?.to_string()),
                "true" => TsLiteralValue::Boolean(true),
                "false" => TsLiteralValue::Boolean(false),
                "null" => TsLiteralValue::Null,
                _ => return None,
            };
            Some(BTreeSet::from([value]))
        }
        "type_identifier" => {
            let alias = node.utf8_text(source).ok()?.to_string();
            if !visiting.insert(alias.clone()) {
                return None;
            }
            let value = unique_top_level_type_alias_value(tree, &alias)?;
            let result = eval_literal_union(value, tree, visiting, depth + 1);
            visiting.remove(&alias);
            result
        }
        _ => None,
    }
}

/// トップレベルに同名の `type_alias_declaration` がちょうど 1 件ある場合だけ宣言ノードを返す。
/// interface merge や同名多重宣言、import された alias は解決しない。
fn unique_top_level_type_alias_decl<'a>(
    tree: JsTree<'a>,
    name: &str,
) -> Option<tree_sitter::Node<'a>> {
    let decls = tree.top_level_types(name);
    let [decl] = decls.as_slice() else {
        return None;
    };
    (decl.kind() == "type_alias_declaration").then_some(*decl)
}

/// トップレベルに同名の `type_alias_declaration` がちょうど 1 件ある場合だけ RHS を返す。
fn unique_top_level_type_alias_value<'a>(
    tree: JsTree<'a>,
    name: &str,
) -> Option<tree_sitter::Node<'a>> {
    unique_top_level_type_alias_decl(tree, name)?.child_by_field_name("value")
}

/// 型エイリアスの型パラメータ列 (`<T extends string = "x">`) を token 列として返す。
/// 型パラメータが無ければ空の Vec。
///
/// **RHS だけを比べて降格してはいけない**: `type Category<T extends string> = "a" | "b"` を
/// `type Category = "a" | "b"` にすると RHS は不変だが、利用側の `Category<"x">` は
/// `TS2315: Type 'Category' is not generic.` で落ちる。逆向き (型パラメータの追加) も
/// `TS2314: Generic type 'Mode' requires 1 type argument(s).` で落ちる。どちらも公開契約の
/// 破壊なので、fail-closed 規約どおり blocking な api.mod を維持しなければならない。
///
/// 個数だけでなく constraint / default / variance modifier (`in` / `out`) / `const` も
/// 契約なので、列全体を比較する。`T` → `U` の alpha rename も blocking に残るが、これは
/// false negative を避ける安全側 (降格できるはずのものが降格しないだけ)。
///
/// 比較単位は **AST の leaf token (kind + 元テキスト) の列**。整形差 (トークン間の空白・
/// 改行・コメント) だけを無視し、トークン境界は保つ。
/// **テキストから空白を除去する正規化にしてはならない** — 2 つの壊れ方がある:
/// (a) 文字列リテラル**内**の空白まで落ちて `T extends "a b"` と `T extends "ab"` が
/// 同一になる (`Category<"a b">` が変更後に型エラーになるのに降格してしまう)、
/// (b) トークン境界が消えて `<T extends string>` と `<Textendsstring>` が衝突する。
fn type_alias_type_parameter_tokens(tree: JsTree<'_>, name: &str) -> Option<Vec<(String, String)>> {
    let decl = unique_top_level_type_alias_decl(tree, name)?;
    let Some(params) = decl.child_by_field_name("type_parameters") else {
        return Some(Vec::new());
    };
    let mut tokens = Vec::new();
    collect_leaf_tokens(params, tree.source, &mut tokens)?;
    Some(tokens)
}

/// ノード配下の leaf token を `(kind, 元テキスト)` の列として集める。
/// `extra` ノード (コメント等) は整形の一部なので読み飛ばす。
///
/// 走査は単一 `TreeCursor` の反復 pre-order (`walk_refs` と同じ方式)。constraint / default
/// には任意に深い型を書けるため、再帰にするとスタックオーバーフローし得る。
fn collect_leaf_tokens(
    node: tree_sitter::Node<'_>,
    source: &[u8],
    out: &mut LeafTokens,
) -> Option<()> {
    let mut cursor = node.walk();
    loop {
        let current = cursor.node();
        let skip_subtree = current.is_extra() || current.kind() == "comment";
        if !skip_subtree {
            if current.child_count() == 0 {
                let text =
                    std::str::from_utf8(source.get(current.start_byte()..current.end_byte())?)
                        .ok()?;
                out.push((current.kind().to_string(), text.to_string()));
            } else if cursor.goto_first_child() {
                continue;
            }
        }
        // 兄弟へ進む。無ければ親へ戻り、起点まで戻ったら終了。
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return Some(());
            }
            if cursor.node().id() == node.id() {
                return Some(());
            }
        }
    }
}

/// TypeScript / TSX の公開 type alias が、同一ファイル内で証明できる有限 literal 集合として
/// old/new 同値なら `compatible_modified` へ降格する。
///
/// 値集合の拡大・縮小・置換、import 越し alias、generic / conditional / intersection 等は
/// 一切降格せず、従来どおり blocking な `api.mod` を維持する。
///
/// **RHS の同値だけでは足りない**: 型パラメータ列 (`<T extends string>`) は RHS の外にある
/// 公開契約なので、old/new で一致することも要求する (`type_alias_type_parameter_tokens`)。
/// TS/TSX/JS の exported component を `memo` / `forwardRef` 等の HOC でラップしただけの
/// api.mod を互換変更 (`react_component_wrapper`) として判定する。
///
/// `export function X(props: T) {}` → `export const X = memo(function X(props: T) {})` の
/// ように宣言種別が変わると signature 文字列が変化して api.mod になるが、export 名・props
/// 型・JSX 利用互換性が維持されるなら公開契約は不変。次をすべて満たすとき降格する:
/// - 言語が TS / TSX / JS
/// - new 側が `memo` / `forwardRef` (`React.*` 含む) でラップされている
/// - old / new 双方から `function <name>(<params>)` の引数リストを抽出でき正規化一致する
/// - 引数に型注釈がある (型なしは JSX 互換を保証できないため除外)
/// - 当該シンボルに値利用参照 (`X(...)` / `new X` / `typeof X` / `X.foo` / `X[...]`) が無い
///
/// 抽出失敗・型注釈なし・参照解析失敗・判定不能な参照は None を返し blocking を維持する
/// (false negative 回避)。
/// new 側 signature が `memo(` / `forwardRef(` / `React.memo(` / `React.forwardRef(` で
/// ラップされているか (identifier 境界を確認し `somememo` 等の部分一致を弾く)。
pub(crate) fn new_sig_has_react_wrapper(sig: &str) -> bool {
    let bytes = sig.as_bytes();
    for kw in ["memo", "forwardRef"] {
        let kb = kw.as_bytes();
        let mut i = 0;
        while i + kb.len() <= bytes.len() {
            if &bytes[i..i + kb.len()] == kb {
                let before_ok = i == 0 || {
                    let p = bytes[i - 1];
                    // `React.memo` の `.` は許容、識別子継続文字は不可
                    !(p.is_ascii_alphanumeric() || p == b'_' || p == b'$')
                };
                let after = sig[i + kb.len()..].trim_start();
                if before_ok && after.starts_with('(') {
                    return true;
                }
            }
            i += 1;
        }
    }
    false
}

/// TS/TSX/JS ソースから、トップレベル exported な `name` のコンポーネント関数の第1引数
/// (props) の型注釈テキスト (例 `: ScheduleItemProps`、whitespace 正規化済み) を抽出する。
/// `export function name(p: T)` / `export const name = memo(function(p: T))` /
/// `forwardRef((p: T, ref) => ...)` に対応し、宣言 subtree の最初の formal_parameters を見る。
/// 宣言が見つからない / 同名宣言が複数 / 第1引数に型注釈が無い / parse 失敗なら None
/// (呼び出し側で blocking 維持)。
pub(super) fn component_props_type(tree: JsTree<'_>, name: &str) -> Option<String> {
    let decls = tree.top_level_values(name);
    if decls.len() != 1 {
        return None;
    }
    let params = first_descendant_formal_parameters(decls[0])?;
    first_param_type_text(params, tree.source)
}

#[cfg(test)]
pub(crate) fn extract_component_props_type(
    source: &[u8],
    lang_id: crate::language::LangId,
    name: &str,
) -> Option<String> {
    let tree = parser::parse_source(source, lang_id).ok()?;
    let names = JsNames::default();
    component_props_type(JsTree::new(tree.root_node(), source, &names), name)
}

/// program 直下 (export_statement のラップを潜る) の function_declaration と
/// variable_declarator ノードを、`name` フィールドの字面で引く索引。
pub(in crate::commands::api_changes) fn index_top_level_values(
    root: tree_sitter::Node<'_>,
    source: &[u8],
) -> NameNodes {
    let mut result = NameNodes::default();
    let mut insert = |decl: tree_sitter::Node<'_>| {
        if let Some(name) = decl
            .child_by_field_name("name")
            .and_then(|name| name.utf8_text(source).ok())
        {
            result.insert(name, decl);
        }
    };
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        let decl = if child.kind() == "export_statement" {
            match child.named_child(0) {
                Some(d) => d,
                None => continue,
            }
        } else {
            child
        };
        match decl.kind() {
            "function_declaration" | "generator_function_declaration" => insert(decl),
            "lexical_declaration" | "variable_declaration" => {
                let mut c2 = decl.walk();
                for d in decl.named_children(&mut c2) {
                    if d.kind() == "variable_declarator" {
                        insert(d);
                    }
                }
            }
            _ => {}
        }
    }
    result
}

/// ノードの `name` フィールドのテキストが `name` と一致するか。
pub(crate) fn node_field_name_eq(node: tree_sitter::Node, name: &str, source: &[u8]) -> bool {
    node.child_by_field_name("name")
        .and_then(|n| n.utf8_text(source).ok())
        == Some(name)
}

/// `node` の subtree を深さ優先で走査し最初の formal_parameters ノードを返す。
/// 引数より前に深い式があれば木の深さぶん潜るため、再帰せず前順の走査で辿る。
pub(crate) fn first_descendant_formal_parameters(
    node: tree_sitter::Node,
) -> Option<tree_sitter::Node> {
    match crate::engine::tree_walk::walk_preorder(
        node,
        crate::engine::tree_walk::Children::Named,
        |node, _| {
            if node.kind() == "formal_parameters" {
                std::ops::ControlFlow::Break(node)
            } else {
                std::ops::ControlFlow::Continue(crate::engine::tree_walk::Walk::Descend)
            }
        },
    ) {
        std::ops::ControlFlow::Break(found) => Some(found),
        std::ops::ControlFlow::Continue(()) => None,
    }
}

/// formal_parameters の第1引数の型注釈テキスト (whitespace 正規化済み) を返す。
/// 第1引数が required/optional_parameter で `type` フィールドを持つときのみ Some。
/// 型注釈が無い (JS 風 identifier param 等) / 引数なしなら None。
pub(crate) fn first_param_type_text(params: tree_sitter::Node, source: &[u8]) -> Option<String> {
    let mut cursor = params.walk();
    let first = params.named_children(&mut cursor).next()?;
    match first.kind() {
        "required_parameter" | "optional_parameter" => {
            let type_node = first.child_by_field_name("type")?;
            let text = type_node.utf8_text(source).ok()?;
            Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
        }
        _ => None,
    }
}

/// TS/TSX/JS の exported object (`export const X = { ... }`) のプロパティ削除を互換変更
/// (`unused_object_members`) として判定する。
///
/// initializer の object literal を flat object または homogeneous record として抽出し、
/// 削除された schema キーが無い (追加のみ) か、削除された schema キーすべてが repo 全体で
/// member access (`.key` / `['key']` / `["key"]`) として参照されていない場合に降格する。
/// 値のみ変更 / spread / computed key / mixed shape / record schema 不揃い / object でない /
/// 抽出不能 / 同名複数宣言 / 削除キーの参照残存はすべて blocking 維持 (false negative 回避)。
/// TS/TSX のトップレベル exported function / class method で、末尾 optional/default
/// 引数追加だけを compatible_modified (`trailing_optional_params`) として判定する。
///
/// 次をすべて満たす場合だけ降格する:
/// - 関数シンボル (bare 名) はトップレベル関数として old/new とも一意に取得できる
/// - method シンボル (`Class.method` qualname) はトップレベル (export 文直下含む) の
///   class 宣言が一意で、class body 直下の同名 callable member が method_definition
///   1 件のみ (overload signature / abstract signature を含め同名複数なら不成立)
/// - 関数名・型パラメータ・戻り値・modifier など parameters 外の signature が不変
/// - 既存引数の順序・型・optional/default 指定が不変
/// - 追加された末尾引数がすべて optional (`?`) または default value 付き
///
/// const arrow function / nested class / import 型の解決などは対象外にして blocking を
/// 維持する。false negative (破壊的変更の見逃し) を避けるため、AST 取得や git show に
/// 失敗した場合も None。
/// TS/TSX のトップレベル exported function / class method で、引数の inline object type
/// literal へ optional プロパティを追加しただけの変更を compatible_modified
/// (`optional_object_props`) として判定する
/// (Issue 2026-07-20-api-mod-additive-optional-param-overreport)。
///
/// `decide(input: { a: number })` → `decide(input: { a: number; cap?: number })` のような
/// 変更は、引数 (反変) 位置の受理集合を広げるだけで既存呼び出しを壊さない。
///
/// 次をすべて満たす場合だけ降格する:
/// - シンボル解決条件は trailing_optional_params と同一 (トップレベル関数 / class method
///   が old/new とも一意)
/// - 関数名・型パラメータ・戻り値・modifier など parameters 外の signature が不変
/// - 引数の個数が不変で、各引数はテキスト不変、または「引数名・default 値が不変で
///   type annotation が object type literal 同士、既存メンバーがテキスト完全一致で残り、
///   追加メンバーがすべて optional (`?`) の property_signature」
///
/// ネストした object type の内部変更は既存メンバーのテキスト不一致になるため対象外
/// (第一階層の追加のみ許容)。メンバー削除・型変更・必須メンバー追加は blocking を維持する。
/// 「object type literal 引数へ**必須**プロパティを追加しただけ」の signature 変更で、
/// 追加された必須プロパティ名と対象引数の位置を返す。
///
/// これは互換変更**ではない** (呼び出し側は必ず新プロパティを渡す必要がある) ので
/// `compatible_modified` には使わない。用途は `is_modified_closed_in_diff` の追加証拠で、
/// 「呼び出し式は無変更だが、渡している共有 const の定義側に同一 diff 内で当該プロパティが
/// 追加されている」= 呼び出し側は追随済み、を判定するための入力になる
/// (Issue 2026-08-05-api-mod-callers-updated-indirectly のパターン C)。
///
/// 次をすべて満たす場合だけ `Some` を返す (それ以外は None = 追加証拠を使わない):
/// - シンボル解決条件は他の TS 判定器と同一 (トップレベル関数 / class method が old/new とも一意)
/// - 関数名・型パラメータ・戻り値・modifier など parameters 外の signature が不変
/// - 引数の個数が不変で、**テキストが変わった引数はちょうど 1 つ**
/// - その引数は名前・default 値・required/optional の別が不変で、type annotation が
///   object type literal 同士、既存メンバーがテキスト完全一致で残り、追加メンバーが
///   すべて**非** optional の `property_signature` (= 必須プロパティ追加のみ)
pub(crate) struct AddedRequiredObjectProps {
    /// テキストが変わった引数の 0-indexed 位置。
    pub(crate) param_index: usize,
    /// 新たに必須になったプロパティ名。
    pub(crate) names: Vec<String>,
}

pub(crate) fn detect_added_required_object_props(
    site: &CompatibleModSite<'_>,
    sources: &mut SignatureSourceCache<'_>,
) -> Option<AddedRequiredObjectProps> {
    with_resolved_ts_fn_pair(site, sources, |old_fn, old_source, new_fn, new_source| {
        let old_parts = ts_function_signature_parts(old_fn, old_source)?;
        let new_parts = ts_function_signature_parts(new_fn, new_source)?;
        if old_parts.head != new_parts.head || old_parts.tail != new_parts.tail {
            return None;
        }

        let old_params_node = old_fn.child_by_field_name("parameters")?;
        let new_params_node = new_fn.child_by_field_name("parameters")?;
        let mut old_cursor = old_params_node.walk();
        let old_children: Vec<tree_sitter::Node> =
            old_params_node.named_children(&mut old_cursor).collect();
        let mut new_cursor = new_params_node.walk();
        let new_children: Vec<tree_sitter::Node> =
            new_params_node.named_children(&mut new_cursor).collect();
        if old_children.len() != new_children.len() {
            return None;
        }

        let mut changed: Option<(usize, Vec<String>)> = None;
        for (ix, (old_param, new_param)) in old_children.iter().zip(new_children.iter()).enumerate()
        {
            let old_text = node_signature_tokens(*old_param, old_source)?;
            let new_text = node_signature_tokens(*new_param, new_source)?;
            if old_text == new_text {
                continue;
            }
            // 変更された引数が 2 つ以上あると「どの引数の追加プロパティか」を一意に
            // 決められないので追加証拠に使わない (blocking 維持)。
            if changed.is_some() {
                return None;
            }
            let names = ts_param_pair_added_required_prop_names(
                *old_param, old_source, *new_param, new_source,
            )?;
            changed = Some((ix, names));
        }
        let (param_index, names) = changed?;
        (!names.is_empty()).then_some(AddedRequiredObjectProps { param_index, names })
    })
}

/// 引数ペアが「inline object type literal への**必須**プロパティ追加だけ」かを判定し、
/// 追加された必須プロパティ名を返す。引数の kind (required/optional)・名前 (pattern)・
/// default 値は不変であること。既存メンバーの削除・変更、optional プロパティの追加が
/// 混ざっていれば None (追加証拠に使わない = blocking 維持)。
fn ts_param_pair_added_required_prop_names(
    old_param: tree_sitter::Node<'_>,
    old_source: &[u8],
    new_param: tree_sitter::Node<'_>,
    new_source: &[u8],
) -> Option<Vec<String>> {
    if old_param.kind() != new_param.kind()
        || !matches!(
            old_param.kind(),
            "required_parameter" | "optional_parameter"
        )
    {
        return None;
    }
    let (old_pattern, new_pattern) = (
        old_param.child_by_field_name("pattern")?,
        new_param.child_by_field_name("pattern")?,
    );
    if node_signature_tokens(old_pattern, old_source)
        != node_signature_tokens(new_pattern, new_source)
    {
        return None;
    }
    let old_value = ts_parameter_default_tokens(old_param, old_source)?;
    let new_value = ts_parameter_default_tokens(new_param, new_source)?;
    if old_value != new_value {
        return None;
    }
    let (old_ty, new_ty) = (
        ts_param_object_type(old_param)?,
        ts_param_object_type(new_param)?,
    );
    ts_object_type_added_required_members(old_ty, old_source, new_ty, new_source)
}

/// old object_type の全メンバーが new にテキスト一致で残り、new の追加メンバーがすべて
/// 必須 (`?` なし) の property_signature なら、その名前一覧を返す。
/// メンバー削除・変更、optional 追加の混在は None。メンバーの間と中の通常のコメントは
/// 比べない ([`object_type_members`])。
fn ts_object_type_added_required_members(
    old_ty: tree_sitter::Node<'_>,
    old_source: &[u8],
    new_ty: tree_sitter::Node<'_>,
    new_source: &[u8],
) -> Option<Vec<String>> {
    use std::collections::HashMap;
    let mut new_members: HashMap<SigTokens, Vec<tree_sitter::Node>> = HashMap::new();
    for (tokens, member) in object_type_members(new_ty, new_source)? {
        new_members.entry(tokens).or_default().push(member);
    }
    for (text, _) in object_type_members(old_ty, old_source)? {
        match new_members.get_mut(&text) {
            Some(nodes) if !nodes.is_empty() => {
                nodes.pop();
            }
            // 既存メンバーの削除・変更があれば「必須プロパティ追加のみ」ではない
            _ => return None,
        }
    }
    // 出力順を決定論的にするため、追加メンバーはソース上の出現順に並べる。
    let mut added: Vec<tree_sitter::Node> = new_members.values().flatten().copied().collect();
    added.sort_by_key(tree_sitter::Node::start_byte);
    let mut names = Vec::with_capacity(added.len());
    for member in added {
        if member.kind() != "property_signature" || ts_property_signature_is_optional(member) {
            return None;
        }
        let key = member.child_by_field_name("name")?;
        names.push(object_key_text(key, new_source)?);
    }
    Some(names)
}

/// TSX/TS の exported function component へ `async` キーワードを追加しただけの変更を
/// compatible_modified (`async_jsx_component`) として判定する
/// (Issue 2026-07-20-react-rsc-async-component-impact-classification)。
///
/// React Server Component 規約 (Next.js App Router 等) では、async server component も
/// 同期 component も `<Foo />` の JSX 記法で呼び出され、async 化しても呼び出し側の
/// 書き換えは不要。次をすべて満たす場合だけ降格する:
/// - トップレベル関数 (bare 名) が old/new とも一意に解決できる
/// - 変更が `async` キーワードの追加のみ (params / 戻り値型など他の signature は不変)
/// - 変更後ファイルに `"use client"` directive が無い (Client Component の async 化は
///   React ランタイムエラーになる破壊的変更のため blocking 維持)
/// - repo 内の参照が JSX タグ利用 / import / re-export / 定義のみ (関数呼び出し
///   `Foo()` は戻り値が Promise になり await が必要になるため blocking 維持)
///
/// 新 head から keyword の `async` を 1 個だけ除いて比較する。
/// method 名の `async` (property_identifier) は取り除かない。
fn head_is_async_addition(old_head: &SigTokens, new_head: &SigTokens) -> bool {
    let mut positions = new_head
        .0
        .iter()
        .enumerate()
        .filter(|(_, token)| token.0 == "async" && token.1 == "async")
        .map(|(index, _)| index);
    let Some(position) = positions.next() else {
        return false;
    };
    if positions.next().is_some() {
        return false;
    }
    new_head
        .0
        .iter()
        .enumerate()
        .filter_map(|(index, token)| (index != position).then_some(token))
        .eq(old_head.0.iter())
}

/// ノードから module root (program ノード) まで遡る。
fn module_root(mut node: tree_sitter::Node<'_>) -> tree_sitter::Node<'_> {
    while let Some(parent) = node.parent() {
        node = parent;
    }
    node
}

/// module 先頭の directive prologue に `"use client"` があるか。
fn ts_module_has_use_client_directive(root: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        match child.kind() {
            "comment" => continue,
            "expression_statement" => {
                let mut inner = child.walk();
                let Some(string_node) = child
                    .named_children(&mut inner)
                    .find(|n| n.kind() == "string")
                else {
                    return false; // directive prologue 終了
                };
                let text = string_node.utf8_text(source).unwrap_or("");
                if text.trim_matches(|c| c == '"' || c == '\'') == "use client" {
                    return true;
                }
                // "use strict" 等の他 directive は読み飛ばして続行
            }
            _ => return false,
        }
    }
    false
}

/// TS/TSX の compatible 判定で共通の「old/new 両ツリーから対象関数ノードを一意解決する」
/// 前段。`check` に解決済みノードとソースを渡し、その結果を返す。解決不能 (git show 失敗 /
/// parse 失敗 / シンボル非一意) は None = blocking 維持。
fn with_resolved_ts_fn_pair<T>(
    site: &CompatibleModSite<'_>,
    sources: &mut SignatureSourceCache<'_>,
    check: impl FnOnce(tree_sitter::Node<'_>, &[u8], tree_sitter::Node<'_>, &[u8]) -> Option<T>,
) -> Option<T> {
    let lang = site.lang_in(TS_ONLY_LANGS)?;
    // 対象は「bare 名のトップレベル関数」または「Class.method の 2 要素 qualname メソッド」。
    let class_method = match site.kind {
        "function" if !site.name.contains('.') => None,
        "method" => Some(split_two_segment_qualname(site.name)?),
        _ => return None,
    };
    let pair = sources.get(site)?.js_pair(lang)?;
    let (old, new) = (pair.old_tree(), pair.new_tree());

    let (old_fn, new_fn) = match class_method {
        None => (
            old.top_level_function(site.name)?,
            new.top_level_function(site.name)?,
        ),
        Some((class_name, method_name)) => (
            find_unique_top_level_class_method(old, class_name, method_name)?,
            find_unique_top_level_class_method(new, class_name, method_name)?,
        ),
    };
    check(old_fn, old.source, new_fn, new.source)
}

/// 既定値なしとトークン化不能を区別し、失敗を「なし」と同一視しない。
fn ts_parameter_default_tokens(
    param: tree_sitter::Node<'_>,
    source: &[u8],
) -> Option<Option<SigTokens>> {
    match param.child_by_field_name("value") {
        Some(value) => Some(Some(node_signature_tokens(value, source)?)),
        None => Some(None),
    }
}

/// inline object、または union の一意な object 枝への optional プロパティ追加を判定する。
/// kind/default は不変で、pattern の追加束縛は別途 signature 全体でも検査する。
fn ts_param_pair_optional_object_extension<'new>(
    old_param: tree_sitter::Node<'_>,
    old_source: &[u8],
    new_param: tree_sitter::Node<'new>,
    new_source: &[u8],
    types: (tree_sitter::Node<'_>, tree_sitter::Node<'new>),
    site: Option<&CompatibleModSite<'_>>,
    bindings: &mut Vec<pattern_extension::AddedBinding>,
) -> Option<added_props::PropertyTypes<'new>> {
    if old_param.kind() != new_param.kind()
        || !matches!(
            old_param.kind(),
            "required_parameter" | "optional_parameter"
        )
    {
        return None;
    }
    let old_pattern = old_param.child_by_field_name("pattern")?;
    let new_pattern = new_param.child_by_field_name("pattern")?;
    let old_tokens = node_signature_tokens(old_pattern, old_source)?;
    let new_tokens = node_signature_tokens(new_pattern, new_source)?;
    let old_value = ts_parameter_default_tokens(old_param, old_source)?;
    let new_value = ts_parameter_default_tokens(new_param, new_source)?;
    if old_value != new_value {
        return None;
    }
    let old_annotation = old_param.child_by_field_name("type")?;
    let new_annotation = new_param.child_by_field_name("type")?;
    let (old_ty, new_ty) = types;
    let members = ts_type_optional_property_additions(old_ty, old_source, new_ty, new_source)?;
    if old_tokens == new_tokens {
        return Some(members);
    }
    // pattern/type 以外の modifier、区切り、引数全体の default は変更しない。
    for (old_start, old_end, new_start, new_end) in [
        (
            old_param.start_byte(),
            old_pattern.start_byte(),
            new_param.start_byte(),
            new_pattern.start_byte(),
        ),
        (
            old_pattern.end_byte(),
            old_annotation.start_byte(),
            new_pattern.end_byte(),
            new_annotation.start_byte(),
        ),
        (
            old_annotation.end_byte(),
            old_param.end_byte(),
            new_annotation.end_byte(),
            new_param.end_byte(),
        ),
    ] {
        if signature_tokens_in_range(old_param, old_source, old_start, old_end)?
            != signature_tokens_in_range(new_param, new_source, new_start, new_end)?
        {
            return None;
        }
    }
    let added = pattern_extension::added_optional_keys(old_ty, old_source, new_ty, new_source)?;
    bindings.extend(pattern_extension::added_bindings(
        old_pattern,
        old_source,
        new_pattern,
        new_source,
        &added,
        site,
    )?);
    Some(members)
}

/// union の枝は同順・同数で、変更する object 枝以外のトークンがすべて一致すること。
/// 括弧や intersection は展開せず、既存の inline object の証明に限って比較する。
fn ts_type_optional_property_additions<'new>(
    old_ty: tree_sitter::Node<'_>,
    old_source: &[u8],
    new_ty: tree_sitter::Node<'new>,
    new_source: &[u8],
) -> Option<added_props::PropertyTypes<'new>> {
    if old_ty.has_error() || new_ty.has_error() {
        return None;
    }
    match (old_ty.kind(), new_ty.kind()) {
        ("object_type", "object_type") | ("interface_body", "interface_body") => {
            ts_object_type_members_optional_superset(old_ty, old_source, new_ty, new_source)
        }
        ("union_type", "union_type") => {
            let old_parts = ts_union_type_parts(old_ty);
            let new_parts = ts_union_type_parts(new_ty);
            if old_parts.len() != new_parts.len() {
                return None;
            }
            let mut object = None;
            for (old, new) in old_parts.into_iter().zip(new_parts) {
                if old.kind() != new.kind() {
                    return None;
                }
                match old.kind() {
                    "object_type" => {
                        if object.is_some() {
                            return None;
                        }
                        object = Some(ts_object_type_members_optional_superset(
                            old, old_source, new, new_source,
                        )?);
                    }
                    "intersection_type" | "parenthesized_type" => return None,
                    _ => {
                        if node_signature_tokens(old, old_source)?
                            != node_signature_tokens(new, new_source)?
                        {
                            return None;
                        }
                    }
                }
            }
            object
        }
        _ => None,
    }
}

/// 左結合の union だけを反復で平坦化する。コメントも位置を保って比較へ渡す。
fn ts_union_type_parts(root: tree_sitter::Node<'_>) -> Vec<tree_sitter::Node<'_>> {
    let mut parts = Vec::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if node.kind() == "union_type" {
            let mut cursor = node.walk();
            pending.extend(
                node.named_children(&mut cursor)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev(),
            );
        } else {
            parts.push(node);
        }
    }
    parts
}

/// 引数の type annotation が inline object type literal (`{ ... }`) ならそのノードを返す。
fn ts_param_object_type(param: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    let annotation = param.child_by_field_name("type")?;
    let mut cursor = annotation.walk();
    let ty = annotation.named_children(&mut cursor).next()?;
    (ty.kind() == "object_type").then_some(ty)
}

/// old object_type の全メンバーが new にテキスト一致で残り、new の追加メンバーがすべて
/// optional (`?`) の property_signature なら、追加したキーと型を返す。メンバーの間と
/// 中の通常のコメントは比べない ([`object_type_members`])。
fn ts_object_type_members_optional_superset<'new>(
    old_ty: tree_sitter::Node<'_>,
    old_source: &[u8],
    new_ty: tree_sitter::Node<'new>,
    new_source: &[u8],
) -> Option<added_props::PropertyTypes<'new>> {
    use std::collections::HashMap;
    let new = object_type_members(new_ty, new_source)?;
    let old = object_type_members(old_ty, old_source)?;
    // signature tokens -> 出現ノード列 (同一テキストの重複は TS エラーだが multiset で保守)
    let mut new_members: HashMap<SigTokens, Vec<tree_sitter::Node>> = HashMap::new();
    for (text, member) in new {
        new_members.entry(text).or_default().push(member);
    }
    for (text, _) in old {
        // 既存メンバーは new 側で 1 つ消費できなければ削除/変更あり → 不成立
        match new_members.get_mut(&text) {
            Some(nodes) if !nodes.is_empty() => {
                nodes.pop();
            }
            _ => return None,
        }
    }
    // 残った new 側メンバー = 追加分。すべて optional property_signature であること。
    let mut additions = added_props::PropertyTypes::default();
    for member in new_members.into_values().flatten() {
        if member.kind() != "property_signature" || !ts_property_signature_is_optional(member) {
            return None;
        }
        let key = member.child_by_field_name("name")?;
        let name = match key.kind() {
            "property_identifier" => key.utf8_text(new_source).ok().filter(|s| !s.contains('\\')),
            "string" => static_js_string_text(key, new_source),
            _ => None,
        };
        if let (Some(name), Some(ty)) = (
            name,
            member
                .child_by_field_name("type")
                .and_then(|n| n.named_child(0)),
        ) {
            additions.unresolved |= additions.named.insert(name.to_owned(), ty).is_some();
        } else {
            additions.unresolved = true;
        }
    }
    Some(additions)
}

/// 型リテラルのメンバーと、比べるトークン。説明のコメントは型を変えないので、メンバーの間の
/// コメントは飛ばし、メンバーの中のコメントのトークンも除く (interface の宣言の比較と同じ規約)。
/// `stripInternal` で宣言の出力からメンバーを外す `@internal` と、型検査の診断を変える `@ts-` の
/// 指示 (`@ts-ignore`・`@ts-expect-error` など) は、どこにあっても None (コメントを除いて比べると
/// その付け外しを見落とす)。解析できないメンバーも None。
fn object_type_members<'a>(
    ty: tree_sitter::Node<'a>,
    source: &[u8],
) -> Option<Vec<(SigTokens, tree_sitter::Node<'a>)>> {
    if has_ts_signature_directive(ty, source) {
        return None;
    }
    let mut cursor = ty.walk();
    ty.named_children(&mut cursor)
        .filter(|member| member.kind() != "comment")
        .map(|member| {
            let mut tokens = node_signature_tokens(member, source)?;
            tokens.0.retain(|(kind, _)| kind != "comment");
            Some((tokens, member))
        })
        .collect()
}

fn has_ts_signature_directive(root: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    crate::engine::tree_walk::any_node(root, crate::engine::tree_walk::Children::Named, |node| {
        node.kind() == "comment"
            && node
                .utf8_text(source)
                .is_ok_and(|text| text.contains("@internal") || text.contains("@ts-"))
    })
}

/// property_signature が optional (`?` トークン付き) か。`?` は named child に現れない
/// anonymous token のため全 child を走査する。
fn ts_property_signature_is_optional(prop: tree_sitter::Node<'_>) -> bool {
    let mut cursor = prop.walk();
    prop.children(&mut cursor).any(|c| c.kind() == "?")
}

/// `Class.method` 形式の 2 要素 qualname を分解する。3 要素以上 (nested class 等) は
/// 解決対象外として None。
fn split_two_segment_qualname(name: &str) -> Option<(&str, &str)> {
    let (class_name, method_name) = name.split_once('.')?;
    if class_name.is_empty() || method_name.is_empty() || method_name.contains('.') {
        return None;
    }
    Some((class_name, method_name))
}

/// トップレベル (または export 文直下) の class 宣言 `class_name` を一意に解決し、
/// その body 直下の method `method_name` を返す。
///
/// blocking 維持 (None) にするケース:
/// - 同名 class がトップレベルに複数ある (どちらの変更か特定できない)
/// - class body 直下に同名 member が複数ある (overload signature / abstract signature /
///   同名 field 等。単一 `method_definition` に絞れない)
/// - 唯一の同名 member が method_definition でない (arrow function field 等)
///
/// nested class / class expression は走査対象にしない (トップレベル children のみ)。
/// computed name (`["x"]`) は name テキストが一致しないため自然に不成立。
fn find_unique_top_level_class_method<'a>(
    tree: JsTree<'a>,
    class_name: &str,
    method_name: &str,
) -> Option<tree_sitter::Node<'a>> {
    // 同名 class が複数あるか、overload signature / abstract signature / 同名 field が併存する場合は
    // 単一の method_definition へ安全に対応付けられないため不成立。
    match tree.class_members(class_name, method_name).as_slice() {
        [member] if member.kind() == "method_definition" => Some(*member),
        _ => None,
    }
}

/// トップレベル (または export 文直下) の class 宣言を名前で引く索引と、その body 直下の要素を
/// `Class.member` で引く索引。
pub(in crate::commands::api_changes) fn index_top_level_class_members(
    root: tree_sitter::Node<'_>,
    source: &[u8],
) -> (NameNodes, NameNodes) {
    let class_kinds = |k: &str| matches!(k, "class_declaration" | "abstract_class_declaration");
    let name_of = |node: tree_sitter::Node<'_>| {
        let name = node.child_by_field_name("name")?;
        std::str::from_utf8(source.get(name.start_byte()..name.end_byte())?).ok()
    };
    let mut classes = NameNodes::default();
    let mut members = NameNodes::default();
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        let candidate = if child.kind() == "export_statement" {
            let mut sub_cursor = child.walk();
            child
                .children(&mut sub_cursor)
                .find(|c| class_kinds(c.kind()))
        } else if class_kinds(child.kind()) {
            Some(child)
        } else {
            None
        };
        let Some((class, class_name)) = candidate.and_then(|class| Some((class, name_of(class)?)))
        else {
            continue;
        };
        classes.insert(class_name, class);
        let Some(body) = class.child_by_field_name("body") else {
            continue;
        };
        let mut cursor = body.walk();
        for member in body.named_children(&mut cursor) {
            if let Some(member_name) = name_of(member) {
                members.insert(&format!("{class_name}.{member_name}"), member);
            }
        }
    }
    (classes, members)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TsFunctionParam {
    tokens: SigTokens,
    omittable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TsFunctionSignatureParts {
    head: SigTokens,
    tail: SigTokens,
    params: Vec<TsFunctionParam>,
}

/// function node を head / parameters / tail に分ける。tail には戻り値型や `async` 後続など、
/// parameters 以降から body 直前までを含める。
pub(crate) fn ts_function_signature_parts(
    fn_node: tree_sitter::Node<'_>,
    source: &[u8],
) -> Option<TsFunctionSignatureParts> {
    function_signature_parts(fn_node, source, false)
}

fn function_signature_parts(
    fn_node: tree_sitter::Node<'_>,
    source: &[u8],
    allow_parameter_comments: bool,
) -> Option<TsFunctionSignatureParts> {
    let (params_node, params) = match (
        fn_node.child_by_field_name("parameters"),
        fn_node.child_by_field_name("parameter"),
    ) {
        (Some(list), None) => (
            list,
            ts_function_params(list, source, allow_parameter_comments)?,
        ),
        // `x => ...` は引数なしではなく、必須引数が 1 個ある。
        (None, Some(identifier)) if identifier.kind() == "identifier" => (
            identifier,
            vec![TsFunctionParam {
                tokens: node_signature_tokens(identifier, source)?,
                omittable: false,
            }],
        ),
        _ => return None,
    };
    let sig_end = fn_node
        .child_by_field_name("body")
        .map(|body| body.start_byte())
        .unwrap_or_else(|| fn_node.end_byte());
    let head = signature_tokens_in_range(
        fn_node,
        source,
        fn_node.start_byte(),
        params_node.start_byte(),
    )?;
    let tail = signature_tokens_in_range(fn_node, source, params_node.end_byte(), sig_end)?;
    Some(TsFunctionSignatureParts { head, tail, params })
}

/// formal_parameters 直下の実引数ノードを抽出する。判定不能な kind や
/// rest の後続引数・省略可能な rest は blocking を維持する。
fn ts_function_params(
    params: tree_sitter::Node<'_>,
    source: &[u8],
    allow_parameter_comments: bool,
) -> Option<Vec<TsFunctionParam>> {
    if params.kind() != "formal_parameters"
        || params.has_error()
        || (allow_parameter_comments && has_ts_signature_directive(params, source))
    {
        return None;
    }
    let mut result = Vec::new();
    let mut saw_rest = false;
    let mut cursor = params.walk();
    for child in params.named_children(&mut cursor) {
        if allow_parameter_comments && child.kind() == "comment" {
            continue;
        }
        if saw_rest {
            return None;
        }
        match child.kind() {
            "required_parameter" | "optional_parameter" | "formal_parameter" | "identifier" => {
                let is_rest = child
                    .child_by_field_name("pattern")
                    .is_some_and(|pattern| pattern.kind() == "rest_pattern");
                let omittable = ts_param_is_omittable(child);
                if is_rest && omittable {
                    return None;
                }
                saw_rest = is_rest;
                result.push(TsFunctionParam {
                    tokens: node_signature_tokens(child, source)?,
                    omittable,
                });
            }
            // TS の rest は required_parameter.pattern。JS の直下 rest は対象外。
            "rest_pattern" => return None,
            _ => return None,
        }
    }
    Some(result)
}

/// 実引数の番号で追加部分を確認する。ほかの互換判定は従来どおりコメントも含めて比較する。
fn trailing_optional_prefix_len(
    old_fn: tree_sitter::Node<'_>,
    old_source: &[u8],
    new_fn: tree_sitter::Node<'_>,
    new_source: &[u8],
) -> Option<usize> {
    let old = function_signature_parts(old_fn, old_source, true)?;
    let new = function_signature_parts(new_fn, new_source, true)?;
    (old.head == new.head
        && old.tail == new.tail
        && ts_params_prefix_same_with_optional_tail(&old.params, &new.params))
    .then_some(old.params.len())
}

/// 引数が呼び出し側から省略可能かを AST 上で判定する。
pub(crate) fn ts_param_is_omittable(param: tree_sitter::Node<'_>) -> bool {
    param.kind() == "optional_parameter" || param.child_by_field_name("value").is_some()
}

/// old の全引数が new の先頭と一致し、new の追加分がすべて省略可能なら true。
pub(crate) fn ts_params_prefix_same_with_optional_tail(
    old_params: &[TsFunctionParam],
    new_params: &[TsFunctionParam],
) -> bool {
    if new_params.len() <= old_params.len() {
        return false;
    }
    for (old, new) in old_params.iter().zip(new_params.iter()) {
        if old != new {
            return false;
        }
    }
    new_params[old_params.len()..].iter().all(|p| p.omittable)
}

#[derive(Debug, Clone)]
pub(crate) struct ObjectMemberKeys {
    pub(crate) member_keys: HashSet<String>,
    pub(crate) record_keys: Option<HashSet<String>>,
    /// flat object は top-level key、record は (record key, member key) ごとの値の比較用テキスト。
    ///
    /// キー集合だけでは「既存キーの値が別物に差し替わった」破壊的変更
    /// (`{a: () => {}}` → `{a: 42, b: () => {}}`) を検出できないため、
    /// 両側に残存するキーの値同一性を照合する用途で持つ。
    pub(crate) entry_values: HashMap<ObjectEntryKey, String>,
    methods: HashMap<ObjectEntryKey, String>,
    /// `variable_declarator` の型注釈 (`const cfg: { alpha: number } = ...`) の token 列。
    /// 注釈が無ければ `None`。
    ///
    /// **型注釈を見ずに member キーだけで降格してはいけない**: `cfg: { alpha: number }` →
    /// `cfg: { alpha: number | string; beta: number }` は「キー追加」だけを見ると後方互換に
    /// 見えるが、公開されているのは注釈の型なので利用側は `TS2322` で落ちる。
    pub(crate) declarator_type: Option<LeafTokens>,
    /// object literal を包む `as` / `satisfies` の連なり。要素は
    /// `(ノード種別, 型部分の token 列)`。冗長括弧は整形なので記録しない。
    ///
    /// `as const` の付け外しや `satisfies T` の型変更は公開契約の変更なので、
    /// 無条件に剥がして member キーだけ比較すると誤って降格する。
    pub(crate) wrappers: Vec<ObjectLiteralWrapper>,
    /// homogeneous record のとき: record key → その entry (nested object) を包む
    /// `as` / `satisfies` の連なり。
    ///
    /// トップレベルの `wrappers` だけでは entry 側の wrapper 変更を見逃す。
    /// `{ google: { alpha: 1 } as const }` → `{ google: { alpha: 1, beta: 2 } }` は
    /// トップレベルの wrapper も型注釈も不変で、共通キーの値も同じなので「キー追加のみ」に
    /// 見えるが、公開型は `{ readonly alpha: 1 }` から `{ alpha: number; beta: number }` へ
    /// 変わる。
    pub(crate) entry_wrappers: HashMap<String, Vec<ObjectLiteralWrapper>>,
}

/// `entry_values` のキー。flat は top-level key 単独、record は (record key, member key)。
pub(crate) type ObjectEntryKey = (String, Option<String>);

/// 構文上のトークン間だけ、空白の連なりを 1 個にそろえる。JSX の子要素間とテンプレートの
/// 固定部分の隙間は値に含まれる。関数・クラスも toString() でソースを読めるので原文で比べる。
fn normalized_value_text(value: tree_sitter::Node<'_>, source: &[u8]) -> Option<String> {
    use crate::engine::tree_walk::{Children, Walk, walk_preorder};
    use std::ops::ControlFlow;

    let raw = value.utf8_text(source).ok()?;
    let mut result = String::with_capacity(raw.len());
    let mut covered = value.start_byte();
    let mut literal_gaps = Vec::new();
    let walked = walk_preorder(value, Children::All, |node, depth| {
        literal_gaps.truncate(depth);
        let Some(gap) = source
            .get(covered..node.start_byte())
            .and_then(|s| std::str::from_utf8(s).ok())
        else {
            return ControlFlow::Break(());
        };
        if !gap.is_empty() {
            if literal_gaps.last() == Some(&true) || !gap.chars().all(char::is_whitespace) {
                result.push_str(gap);
            } else {
                result.push(' ');
            }
        }
        let kind = node.kind();
        if node.child_count() == 0
            || js_literal_text(kind)
            || matches!(
                kind,
                "arrow_function" | "function_expression" | "generator_function" | "class"
            )
        {
            let Ok(text) = node.utf8_text(source) else {
                return ControlFlow::Break(());
            };
            if kind == "comment" && !text.starts_with("/**") && !text.contains('@') {
                result.push_str(&crate::engine::normalize_whitespace(text.as_bytes()));
            } else {
                result.push_str(text);
            }
            covered = node.end_byte();
            return ControlFlow::Continue(Walk::Skip);
        }
        covered = node.start_byte();
        literal_gaps.push(matches!(kind, "jsx_element" | "template_string"));
        ControlFlow::Continue(Walk::Descend)
    });
    (walked.is_continue() && covered == value.end_byte()).then_some(result)
}

/// TS/TSX/JS ソースから、トップレベル exported な `name` の初期化子 object literal の
/// member schema を抽出する。
///
/// - flat object: top-level key を `member_keys` とする
/// - homogeneous record: top-level key を `record_keys`、各 value object の共通 key を
///   `member_keys` とする
///
/// `as const` / `satisfies T` は unwrap する。object literal でない / spread / computed key /
/// mixed shape / record schema 不揃い / 宣言が見つからない / 同名複数なら None (呼び出し側で
/// blocking 維持)。
pub(super) fn object_member_keys(tree: JsTree<'_>, name: &str) -> Option<ObjectMemberKeys> {
    let source = tree.source;
    if tree.root.has_error() {
        return None;
    }
    let decls = tree.top_level_values(name);
    if decls.len() != 1 {
        return None;
    }
    let value = decls[0].child_by_field_name("value")?;
    let (obj, wrappers) = unwrap_to_object_literal_with_wrappers(value, source)?;
    if !crate::engine::js_string::quoted_strings_are_valid(obj, source) {
        return None;
    }
    // 型注釈は object literal の外にある公開契約なので、member キーとは別に持って比較する。
    let declarator_type = match decls[0].child_by_field_name("type") {
        Some(annotation) => {
            let mut tokens = Vec::new();
            collect_leaf_tokens(annotation, source, &mut tokens)?;
            Some(tokens)
        }
        None => None,
    };
    let mut keys = collect_object_keys(obj, source)?;
    keys.declarator_type = declarator_type;
    keys.wrappers = wrappers;
    Some(keys)
}

#[cfg(test)]
pub(crate) fn extract_object_member_keys(
    source: &[u8],
    lang_id: crate::language::LangId,
    name: &str,
) -> Option<ObjectMemberKeys> {
    let tree = parser::parse_source(source, lang_id).ok()?;
    let names = JsNames::default();
    object_member_keys(JsTree::new(tree.root_node(), source, &names), name)
}

/// AST の leaf token 列。要素は `(ノード種別, 元テキスト)`。
pub(crate) type LeafTokens = Vec<(String, String)>;

/// object literal を包む `as` / `satisfies` の 1 段。`(ノード種別, 型部分の token 列)`。
pub(crate) type ObjectLiteralWrapper = (String, LeafTokens);

/// `unwrap_to_object_literal` の wrapper 記録版。剥がした `as` / `satisfies` を
/// `(ノード種別, 型部分の token 列)` として順に返す。冗長括弧は整形なので記録しない。
///
/// 型部分は「wrapper 全体の leaf token 列」から「内側の式の leaf token 列」を除いた残り。
/// leaf の pre-order 走査では内側の式 (`named_child(0)` = 最左) のトークンが先に並ぶため、
/// 先頭ぶんを落とせば `as const` / `satisfies Shape` の部分がそのまま残る。
fn unwrap_to_object_literal_with_wrappers<'tree>(
    node: tree_sitter::Node<'tree>,
    source: &[u8],
) -> Option<(tree_sitter::Node<'tree>, Vec<ObjectLiteralWrapper>)> {
    let mut cur = node;
    let mut wrappers = Vec::new();
    loop {
        match cur.kind() {
            "object" => return Some((cur, wrappers)),
            "parenthesized_expression" => {
                cur = cur.named_child(0)?;
            }
            "as_expression" | "satisfies_expression" => {
                let inner = cur.named_child(0)?;
                let mut whole = Vec::new();
                collect_leaf_tokens(cur, source, &mut whole)?;
                let mut inner_tokens = Vec::new();
                collect_leaf_tokens(inner, source, &mut inner_tokens)?;
                // 長さだけでなく prefix 一致も確認する。grammar 変更や異常 AST で
                // 内側の式が最左でなくなった場合に、無関係な token を型部分として
                // 拾わず fail-closed に倒れる。
                if !whole.starts_with(&inner_tokens) {
                    return None;
                }
                wrappers.push((cur.kind().to_string(), whole[inner_tokens.len()..].to_vec()));
                cur = inner;
            }
            _ => return None,
        }
    }
}

/// `expr as const` / `expr satisfies T` / 冗長括弧 `(expr)` をはがして object literal
/// ノードを返す。
pub(crate) fn unwrap_to_object_literal(node: tree_sitter::Node) -> Option<tree_sitter::Node> {
    let mut cur = node;
    loop {
        match cur.kind() {
            "object" => return Some(cur),
            // parenthesized_expression: `({ a: 1 })` の冗長括弧。as/satisfies と同じく
            // named_child(0) が内側の式なので 1 段剥がす (`({ a: 1 } as const)` も透過)。
            "as_expression" | "satisfies_expression" | "parenthesized_expression" => {
                cur = cur.named_child(0)?;
            }
            _ => return None,
        }
    }
}

/// object literal の shape を flat / homogeneous record に分類して property キーを集める。
/// mixed shape / record schema 不揃い / spread (`...x`) / computed key (`[expr]:`) があれば None。
pub(crate) fn collect_object_keys(
    obj: tree_sitter::Node,
    source: &[u8],
) -> Option<ObjectMemberKeys> {
    let mut top_level_keys = HashSet::new();
    let mut entry_values: HashMap<ObjectEntryKey, String> = HashMap::new();
    let mut methods = HashMap::new();
    let mut record_member_keys: Option<HashSet<String>> = None;
    let mut entry_wrappers: HashMap<String, Vec<ObjectLiteralWrapper>> = HashMap::new();
    let mut has_object_value = false;
    let mut has_non_object_value = false;
    let mut cursor = obj.walk();
    for child in obj
        .named_children(&mut cursor)
        .filter(|child| !child.is_extra())
    {
        let (key, value) = contract_member(child, source)?;
        if !top_level_keys.insert(key.clone()) {
            return None;
        }
        if value.kind() == "method_definition" {
            methods.insert((key, None), value.utf8_text(source).ok()?.to_owned());
            continue;
        }
        if let Some((nested, nested_wrappers)) =
            unwrap_to_object_literal_with_wrappers(value, source)
        {
            has_object_value = true;
            entry_wrappers.insert(key.clone(), nested_wrappers);
            let mut nested_keys = HashSet::new();
            for member in nested
                .named_children(&mut nested.walk())
                .filter(|n| !n.is_extra())
            {
                let (name, value) = contract_member(member, source)?;
                if !nested_keys.insert(name.clone()) {
                    return None;
                }
                if value.kind() == "method_definition" {
                    methods.insert(
                        (key.clone(), Some(name)),
                        value.utf8_text(source).ok()?.to_owned(),
                    );
                    continue;
                }
                entry_values.insert(
                    (key.clone(), Some(name)),
                    normalized_value_text(value, source)?,
                );
            }
            match &record_member_keys {
                Some(existing) if existing != &nested_keys => return None,
                Some(_) => {}
                None => record_member_keys = Some(nested_keys),
            }
        } else {
            has_non_object_value = true;
            entry_values.insert((key, None), normalized_value_text(value, source)?);
        }
    }
    if has_object_value && has_non_object_value {
        return None;
    }
    if has_object_value {
        return Some(ObjectMemberKeys {
            member_keys: record_member_keys?,
            record_keys: Some(top_level_keys),
            entry_values,
            methods,
            // 宣言側の情報は object literal から見えないので、呼び出し元
            // (`extract_object_member_keys`) が埋める。
            declarator_type: None,
            wrappers: Vec::new(),
            entry_wrappers,
        });
    }
    Some(ObjectMemberKeys {
        member_keys: top_level_keys,
        record_keys: None,
        entry_values,
        methods,
        declarator_type: None,
        wrappers: Vec::new(),
        entry_wrappers,
    })
}

/// 公開オブジェクトの実行時のキーと値。計算キーや spread は上書き先を証明できない。
fn contract_member<'tree>(
    member: tree_sitter::Node<'tree>,
    source: &[u8],
) -> Option<(String, tree_sitter::Node<'tree>)> {
    let (key, value) = match member.kind() {
        "pair" => (
            member.child_by_field_name("key")?,
            member.child_by_field_name("value")?,
        ),
        "shorthand_property_identifier" => (member, member),
        "method_definition" => (member.child_by_field_name("name")?, member),
        _ => return None,
    };
    let name = decoded_member_key(key, source)?;
    (name != "__proto__").then(|| (name.into_owned(), value))
}

pub(super) fn decoded_member_key<'a>(
    key: tree_sitter::Node<'_>,
    source: &'a [u8],
) -> Option<std::borrow::Cow<'a, str>> {
    use crate::engine::js_string::{decoded, quoted_contents};
    let raw = key.utf8_text(source).ok()?;
    match key.kind() {
        "property_identifier"
        | "shorthand_property_identifier"
        | "shorthand_property_identifier_pattern" => decoded(raw),
        "string" => decoded(quoted_contents(raw)?),
        "template_string" | "template_literal_type" => {
            let body = raw.strip_prefix('`')?.strip_suffix('`')?;
            if body.contains('\r') {
                // テンプレートの生の CR と CRLF は、値ではどちらも LF になる。
                return decoded(&body.replace("\r\n", "\n").replace('\r', "\n"))
                    .map(|s| std::borrow::Cow::Owned(s.into_owned()));
            }
            decoded(body)
        }
        _ => None,
    }
}

/// flat object として 1 階層分の property キーだけを抽出する。nested object を再帰しない。
pub(crate) fn collect_flat_object_keys(
    obj: tree_sitter::Node,
    source: &[u8],
) -> Option<HashSet<String>> {
    let mut keys = HashSet::new();
    let mut cursor = obj.walk();
    for child in obj.named_children(&mut cursor) {
        match child.kind() {
            "pair" => {
                let key = child.child_by_field_name("key")?;
                keys.insert(object_key_text(key, source)?);
            }
            "shorthand_property_identifier" => {
                keys.insert(child.utf8_text(source).ok()?.to_string());
            }
            "spread_element" => return None,
            _ => {}
        }
    }
    Some(keys)
}

pub(crate) fn object_key_text(key: tree_sitter::Node, source: &[u8]) -> Option<String> {
    match key.kind() {
        "property_identifier" | "shorthand_property_identifier" => {
            Some(key.utf8_text(source).ok()?.to_string())
        }
        "string" => Some(static_js_string_text(key, source)?.to_string()),
        // computed key は静的解析できないので blocking
        _ => None,
    }
}

/// `keys` のいずれかへの member access (`.key` / `['key']` / `["key"]`) が repo 全体に
/// 残っているか。解析失敗は保守的に true (残存ありとみなし blocking)。
fn member_access_keys_have_ref(dir: &str, keys: &HashSet<&str>, owner: &str) -> bool {
    if keys.is_empty() {
        return false;
    }
    let ac = match aho_corasick::AhoCorasick::new(keys.iter().copied()) {
        Ok(ac) => ac,
        Err(_) => return true,
    };
    let collection = match crate::engine::refs::collect_files_scan(
        std::path::Path::new(dir),
        None,
        crate::engine::refs::FileScanOptions::default(),
    ) {
        Ok(collection) => collection,
        Err(_) => return true,
    };
    // `.vue` などの解析できない埋め込みソースにある `config.b` は走査できない。削除キーが単語として
    // 現れ得るソースがあれば、削除キーが使われていないとは言えない。
    let key_list: Vec<&str> = keys.iter().copied().collect();
    if super::EmbeddedJsSources::from_collection(&collection).may_hide_removed_keys(&key_list) {
        return true;
    }
    collection.files.into_par_iter().any(|path| {
        file_has_any_member_access_ref(path.as_path(), keys, &ac, owner).unwrap_or(true)
    })
}

fn file_has_any_member_access_ref(
    path: &std::path::Path,
    keys: &HashSet<&str>,
    ac: &aho_corasick::AhoCorasick,
    owner: &str,
) -> Result<bool> {
    use crate::language::LangId;
    let Some(path_str) = path.to_str() else {
        return Ok(true);
    };
    let utf8_path = camino::Utf8Path::new(path_str);
    let lang = match LangId::from_path(utf8_path) {
        Ok(lang @ (LangId::Javascript | LangId::Typescript | LangId::Tsx)) => lang,
        Err(_) if path.extension().is_none() => {
            let source = parser::read_file(utf8_path)?;
            return match LangId::detect(utf8_path, source.as_bytes()) {
                Ok(lang @ (LangId::Javascript | LangId::Typescript | LangId::Tsx)) => {
                    source_has_any_member_access_ref_with_ac(
                        source.as_bytes(),
                        lang,
                        keys,
                        ac,
                        Some(owner),
                    )
                }
                Ok(_) | Err(_) => Ok(false),
            };
        }
        Ok(_) | Err(_) => return Ok(false),
    };
    let source = parser::read_file(utf8_path)?;
    source_has_any_member_access_ref_with_ac(source.as_bytes(), lang, keys, ac, Some(owner))
}

#[cfg(test)]
pub(crate) fn source_has_member_access_ref(
    source: &[u8],
    lang: crate::language::LangId,
    key: &str,
) -> Result<bool> {
    source_has_any_member_access_ref(source, lang, &HashSet::from([key]))
}

/// 複数キー版の source 判定。テストから batch 経路の意味論を直接固定するため公開する。
#[cfg(test)]
pub(crate) fn source_has_any_member_access_ref(
    source: &[u8],
    lang: crate::language::LangId,
    keys: &HashSet<&str>,
) -> Result<bool> {
    if keys.is_empty() {
        return Ok(false);
    }
    let ac = aho_corasick::AhoCorasick::new(keys.iter().copied())?;
    source_has_any_member_access_ref_with_ac(source, lang, keys, &ac, None)
}

fn source_has_any_member_access_ref_with_ac(
    source: &[u8],
    lang: crate::language::LangId,
    keys: &HashSet<&str>,
    ac: &aho_corasick::AhoCorasick,
    owner: Option<&str>,
) -> Result<bool> {
    let dynamic_owner = owner.filter(|name| {
        source.contains(&b'[')
            && (memchr::memmem::find(source, name.as_bytes()).is_some() || source.contains(&b'\\'))
    });
    if !ac.is_match(source)
        && !source.contains(&b'\\')
        && !(keys.iter().any(|k| k.contains('\n')) && source.contains(&b'\r'))
        && dynamic_owner.is_none()
    {
        return Ok(false);
    }
    let tree = parser::parse_source(source, lang)?;
    Ok(tree.root_node().has_error()
        || ast_has_any_member_access_ref(tree.root_node(), source, keys)
        || dynamic_owner.is_some_and(|name| {
            object_members::may_read_dynamic_key(tree.root_node(), source, name)
        }))
}

fn ast_has_any_member_access_ref(
    node: tree_sitter::Node,
    source: &[u8],
    keys: &HashSet<&str>,
) -> bool {
    // ファイル全体を辿るので、再帰せず木の深さに依存しない前順の走査で辿る。
    crate::engine::tree_walk::any_node(node, crate::engine::tree_walk::Children::Named, |node| {
        reads_member_key(node, source, keys)
    })
}

fn reads_member_key(node: tree_sitter::Node, source: &[u8], keys: &HashSet<&str>) -> bool {
    let key = match node.kind() {
        "member_expression" => node
            .child_by_field_name("property")
            .filter(|p| p.kind() == "property_identifier"),
        "subscript_expression" => node.child_by_field_name("index").and_then(static_index_key),
        "shorthand_property_identifier_pattern" => Some(node),
        "pair_pattern" => node.child_by_field_name("key").and_then(|key| {
            if key.kind() == "computed_property_name" {
                key.named_children(&mut key.walk())
                    .find(|n| !n.is_extra())
                    .and_then(static_index_key)
            } else {
                Some(key)
            }
        }),
        "lookup_type" => node
            .named_children(&mut node.walk())
            .filter(|n| !n.is_extra())
            .nth(1)
            .and_then(static_index_key),
        _ => None,
    };
    key.is_some_and(|key| {
        decoded_member_key(key, source).is_none_or(|name| keys.contains(name.as_ref()))
    })
}

fn static_index_key(mut key: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    while matches!(
        key.kind(),
        "literal_type" | "parenthesized_type" | "parenthesized_expression"
    ) {
        key = key
            .named_children(&mut key.walk())
            .find(|n| !n.is_extra())?;
    }
    match key.kind() {
        "string" => Some(key),
        "template_string" | "template_literal_type" if !template_has_substitution(key) => Some(key),
        _ => None,
    }
}

/// template literal が `${expr}` の置換を含むか。
fn template_has_substitution(node: tree_sitter::Node) -> bool {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .any(|child| matches!(child.kind(), "template_substitution" | "template_type"))
}

pub(crate) fn static_js_string_text<'a>(
    node: tree_sitter::Node,
    source: &'a [u8],
) -> Option<&'a str> {
    let raw = node.utf8_text(source).ok()?;
    let bytes = raw.as_bytes();
    if bytes.len() < 2 {
        return None;
    }
    let quote = bytes[0];
    let end = *bytes.last()?;
    if matches!(quote, b'\'' | b'"' | b'`') && quote == end {
        Some(&raw[1..raw.len() - 1])
    } else {
        None
    }
}

/// 関数 parameters が「単一の destructured object parameter で、空の props object で
/// 呼べる」と判定できる場合に true。
///
/// 判定基準:
/// - parameters の named child が 1 個 (required_parameter / optional_parameter)
/// - その pattern が object_pattern
/// - 以下のいずれかを満たす:
///   1. parameter に default value (`= {}` 等の initializer) がある
///   2. type annotation の型が「全 optional な object type」と証明できる
///      (default 値も `?` も無い場合、JSX `<Foo />` は通るが直接呼び出し `foo()` は
///      TS2554 になる。直接呼び出しの有無は呼び出し側で確認すること)
///      - inline `object_type` ですべての property が `?` 付き (空も含む)
///      - 同一ファイル内の `interface` / `type alias` で同名のものが見つかり、
///        その body / value が全 optional な object type
///
/// import 型 / generic / intersection / conditional type は False を返す (型推論が
/// 必要なため、AST だけでは省略可能性を保証できない。codex 設計合意)。
pub(crate) fn is_optionally_omittable_single_destructured_param(
    params: tree_sitter::Node<'_>,
    root: tree_sitter::Node<'_>,
    source: &[u8],
) -> bool {
    let mut cursor = params.walk();
    let param_nodes: Vec<tree_sitter::Node<'_>> = params
        .children(&mut cursor)
        .filter(|n| matches!(n.kind(), "required_parameter" | "optional_parameter"))
        .collect();
    if param_nodes.len() != 1 {
        return false;
    }
    let param = param_nodes[0];

    // pattern が object_pattern
    let Some(pattern) = param.child_by_field_name("pattern") else {
        return false;
    };
    if pattern.kind() != "object_pattern" {
        return false;
    }

    // 1. default value (`= {}` 等の initializer) があるなら無条件で省略可能
    if param.child_by_field_name("value").is_some() {
        return true;
    }

    // 2. type annotation を取得 (`: T` の T を取り出す)
    let Some(type_annot) = param.child_by_field_name("type") else {
        return false;
    };
    // type_annotation の named child の最後が型ノード
    let mut tc = type_annot.walk();
    let type_node = type_annot.named_children(&mut tc).last();
    let Some(type_node) = type_node else {
        return false;
    };

    if type_node.kind() == "object_type" {
        return all_object_type_members_optional(type_node, source);
    }
    if type_node.kind() == "type_identifier" {
        let Some(name_bytes) = source.get(type_node.start_byte()..type_node.end_byte()) else {
            return false;
        };
        let Ok(name) = std::str::from_utf8(name_bytes) else {
            return false;
        };
        let mut decls = Vec::new();
        visit_top_level_types(root, source, |declared, decl| {
            if declared == name {
                decls.push(decl);
            }
        });
        return !decls.is_empty()
            && decls
                .iter()
                .all(|d| single_type_decl_all_optional(*d, source));
    }
    false
}

/// `object_type` (TS の inline `{ x?: T; y: U }`) のすべての property が `?` 付き
/// optional ならば true。method_signature / index_signature がある場合は false
/// (これらは optional マーカーの一般判定が複雑になるため保守的に拒否)。
/// property が 1 つもない (空 `{}`) ケースも全 optional と同等扱いで true。
pub(crate) fn all_object_type_members_optional(
    object_type: tree_sitter::Node<'_>,
    source: &[u8],
) -> bool {
    let mut cursor = object_type.walk();
    for child in object_type.children(&mut cursor) {
        match child.kind() {
            "property_signature" if !property_signature_has_optional_marker(child, source) => {
                return false;
            }
            "method_signature" | "index_signature" | "construct_signature" | "call_signature" => {
                return false;
            }
            _ => {}
        }
    }
    true
}

/// `property_signature` ノードに optional マーカー `?` が付いているかを tree-sitter
/// の `?` token を直接見て判定する。`"name?": string` のような string property
/// の名前に `?` を含むケースは誤判定しない。
pub(crate) fn property_signature_has_optional_marker(
    prop: tree_sitter::Node<'_>,
    _source: &[u8],
) -> bool {
    let mut cursor = prop.walk();
    for child in prop.children(&mut cursor) {
        match child.kind() {
            "?" => return true,
            "type_annotation" => return false,
            _ => {}
        }
    }
    false
}

/// `root` のトップレベル (program 直下 / `export_statement` 直下) にある
/// `interface_declaration` / `type_alias_declaration` を、name フィールドの字面とともに
/// **すべて** `visit` へ渡す。interface declaration merge では同じ名前を複数回渡す。
///
/// ネストした declaration (関数内 / ブロック内) や import 型の解決はしない。
/// 関数 scope などローカル scope の declaration を誤って拾わないため、スコープを
/// トップレベルに限定する (codex 指摘 3 対応)。
fn visit_top_level_types<'a>(
    root: tree_sitter::Node<'a>,
    source: &[u8],
    mut visit: impl FnMut(&str, tree_sitter::Node<'a>),
) {
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        let candidate = if child.kind() == "export_statement" {
            let mut sub_cursor = child.walk();
            child
                .children(&mut sub_cursor)
                .find(|c| matches!(c.kind(), "interface_declaration" | "type_alias_declaration"))
        } else if matches!(
            child.kind(),
            "interface_declaration" | "type_alias_declaration"
        ) {
            Some(child)
        } else {
            None
        };
        if let Some(decl) = candidate
            && let Some(name_node) = decl.child_by_field_name("name")
            && let Some(bytes) = source.get(name_node.start_byte()..name_node.end_byte())
            && let Ok(decl_name) = std::str::from_utf8(bytes)
        {
            visit(decl_name, decl);
        }
    }
}

/// [`visit_top_level_types`] の宣言を名前で引く索引。
pub(in crate::commands::api_changes) fn index_top_level_types(
    root: tree_sitter::Node<'_>,
    source: &[u8],
) -> NameNodes {
    let mut decls = NameNodes::default();
    visit_top_level_types(root, source, |name, decl| decls.insert(name, decl));
    decls
}

/// 単一の `interface_declaration` / `type_alias_declaration` のメンバが全 optional な
/// object 型かを判定する。
///
/// - `interface_declaration` が `extends_type_clause` を持つ場合は base interface が
///   required field を持つ可能性があるため保守的に false (codex 指摘 2 対応)
/// - `type_alias_declaration` は value が `object_type` のケースのみ判定対象。
///   union / intersection / generic / conditional / mapped 等は保守的に false
pub(crate) fn single_type_decl_all_optional(decl: tree_sitter::Node<'_>, source: &[u8]) -> bool {
    match decl.kind() {
        "interface_declaration" => {
            if interface_has_extends(decl) {
                return false;
            }
            if let Some(body) = decl.child_by_field_name("body") {
                return all_object_type_members_optional(body, source);
            }
            false
        }
        "type_alias_declaration" => {
            if let Some(value) = decl.child_by_field_name("value")
                && value.kind() == "object_type"
            {
                return all_object_type_members_optional(value, source);
            }
            false
        }
        _ => false,
    }
}

/// `interface_declaration` ノードが `extends_type_clause` を持つかを判定する。
pub(crate) fn interface_has_extends(decl: tree_sitter::Node<'_>) -> bool {
    let mut cursor = decl.walk();
    decl.children(&mut cursor)
        .any(|c| c.kind() == "extends_type_clause")
}

/// `root` のトップレベル (program 直下 / `export_statement` 直下) にある関数 /
/// メソッド宣言を、名前で引く索引 (宣言順)。ネストしたローカル関数や
/// 関数式内の宣言は対象外 (codex 指摘 6 対応)。
pub(in crate::commands::api_changes) fn index_top_level_functions(
    root: tree_sitter::Node<'_>,
    source: &[u8],
) -> NameNodes {
    let mut functions = NameNodes::default();
    let fn_kinds = |k: &str| {
        matches!(
            k,
            "function_declaration"
                | "function_definition"
                | "method_definition"
                | "function_signature_item"
        )
    };
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        let decl = if child.kind() == "export_statement" {
            child.child_by_field_name("declaration").unwrap_or(child)
        } else {
            child
        };
        let candidate = super::js_ts_call_arity::ambient_function(decl)
            .or_else(|| fn_kinds(decl.kind()).then_some(decl));
        if let Some(fn_node) = candidate
            && let Some(name_node) = fn_node.child_by_field_name("name")
            && let Some(bytes) = source.get(name_node.start_byte()..name_node.end_byte())
            && let Ok(decl_name) = std::str::from_utf8(bytes)
        {
            functions.insert(decl_name, fn_node);
        }
    }
    functions
}

#[cfg(test)]
fn find_top_level_function_by_name<'a>(
    root: tree_sitter::Node<'a>,
    source: &[u8],
    name: &str,
) -> Option<tree_sitter::Node<'a>> {
    let functions = index_top_level_functions(root, source);
    functions.refs(name).first()?.resolve(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::language::LangId;

    fn keys(src: &str, name: &str) -> Option<ObjectMemberKeys> {
        extract_object_member_keys(src.as_bytes(), LangId::Typescript, name)
    }

    /// 冗長括弧付き object literal `({ ... })` も unwrap して member schema を取れる (B-4)。
    /// 透過しないと unused object member 削除の互換降格が効かず blocking のまま残っていた。
    #[test]
    fn parenthesized_object_literal_is_unwrapped() {
        let src = "export const config = ({ a: 1, b: 2 });\n";
        let r = keys(src, "config").expect("括弧付き object literal を抽出できるべき");
        let expected: HashSet<String> = ["a", "b"].iter().map(|s| s.to_string()).collect();
        assert_eq!(r.member_keys, expected);
        assert!(r.record_keys.is_none());
    }

    /// 括弧 + `as const` の組み合わせ `({ ... } as const)` も透過できる。
    #[test]
    fn parenthesized_with_as_const_is_unwrapped() {
        let src = "export const config = ({ a: 1 } as const);\n";
        let r = keys(src, "config").expect("括弧 + as const を抽出できるべき");
        let expected: HashSet<String> = ["a"].iter().map(|s| s.to_string()).collect();
        assert_eq!(r.member_keys, expected);
    }

    /// 括弧なしの通常 object literal は従来どおり抽出できる (回帰確認)。
    #[test]
    fn plain_object_literal_is_unwrapped() {
        let src = "export const config = { a: 1 };\n";
        let r = keys(src, "config").expect("通常 object literal を抽出できるべき");
        let expected: HashSet<String> = ["a"].iter().map(|s| s.to_string()).collect();
        assert_eq!(r.member_keys, expected);
    }

    #[test]
    fn object_member_values_keep_observable_whitespace() {
        for (old, new, unchanged) in [
            ("1+\u{feff}2", "1+\u{feff}2", true),
            ("Math.abs(/* a b */ -1)", "Math.abs(/* a   b */ -1)", true),
            ("['a b']", "['a  b']", false),
            ("{child: 'a b'}", "{child: 'a  b'}", false),
            ("/a b/", "/a  b/", false),
            ("`a b`", "`a  b`", false),
            ("`a ${x} b`", "`a  ${x} b`", false),
            ("`a ${x} b`", "`a ${x}  b`", false),
            ("`a${1 + 2}b`", "`a${1   + 2}b`", true),
            ("<p>a b</p>", "<p>a  b</p>", false),
            ("<p title='x' />", "<p  title='x' />", true),
            ("()=>'x'", "() => 'x'", false),
            ("() => { return 'x'; }", "() => { return\n'x'; }", false),
        ] {
            let values = |value| {
                let source = format!("export const cfg = {{ endpoint: {value} }};");
                extract_object_member_keys(source.as_bytes(), LangId::Tsx, "cfg")
                    .unwrap()
                    .entry_values
            };
            assert_eq!(values(old) == values(new), unchanged, "{old:?} -> {new:?}");
        }
    }

    fn literal_values(source: &str, name: &str) -> Option<BTreeSet<TsLiteralValue>> {
        let tree =
            parser::parse_source(source.as_bytes(), LangId::Typescript).expect("parse TypeScript");
        assert!(!tree.root_node().has_error(), "fixture must parse");
        let names = JsNames::default();
        eval_named_literal_union(
            JsTree::new(tree.root_node(), source.as_bytes(), &names),
            name,
        )
    }

    #[test]
    fn literal_union_alias_chain_is_order_and_duplicate_insensitive() {
        let direct = literal_values(r#"type Category = "x" | "y";"#, "Category");
        let aliased = literal_values(
            concat!(
                "type Base = \"y\" | \"x\" | \"x\";\n",
                "type Category = (Base);\n"
            ),
            "Category",
        );
        assert_eq!(direct, aliased);
        assert!(direct.is_some(), "finite literal union must be evaluable");
    }

    #[test]
    fn literal_union_value_change_is_not_equivalent() {
        let old = literal_values(r#"type Category = "x" | "y";"#, "Category");
        let widened = literal_values(r#"type Category = "x" | "y" | "z";"#, "Category");
        assert_ne!(old, widened);
    }

    #[test]
    fn literal_union_import_cycle_and_non_literal_are_not_evaluable() {
        assert!(
            literal_values(
                concat!(
                    "import type { Base } from \"./base\";\n",
                    "type Category = Base;\n"
                ),
                "Category"
            )
            .is_none()
        );
        assert!(
            literal_values(
                concat!("type Base = Category;\n", "type Category = Base;\n"),
                "Category"
            )
            .is_none()
        );
        assert!(literal_values("type Category = string;", "Category").is_none());
    }

    #[test]
    fn literal_union_deep_parentheses_stop_at_depth_limit() {
        let nested = format!("type Category = {}\"x\"{};", "(".repeat(64), ")".repeat(64));
        assert!(literal_values(&nested, "Category").is_none());
    }

    /// 修正前の再帰と同じ形の参照実装 (浅い入力でだけ使う)。
    fn first_descendant_formal_parameters_recursive(
        node: tree_sitter::Node,
    ) -> Option<tree_sitter::Node> {
        if node.kind() == "formal_parameters" {
            return Some(node);
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if let Some(found) = first_descendant_formal_parameters_recursive(child) {
                return Some(found);
            }
        }
        None
    }

    /// 修正前の再帰と同じ形の参照実装 (浅い入力でだけ使う)。
    fn ast_has_any_member_access_ref_recursive(
        node: tree_sitter::Node,
        source: &[u8],
        keys: &HashSet<&str>,
    ) -> bool {
        if reads_member_key(node, source, keys) {
            return true;
        }
        let mut cursor = node.walk();
        node.named_children(&mut cursor)
            .any(|child| ast_has_any_member_access_ref_recursive(child, source, keys))
    }

    /// 反復版が、浅い入力のすべての部分木で再帰版と同じ formal_parameters と
    /// メンバー参照の有無を返す。
    #[test]
    fn descendant_helpers_match_recursive_version() {
        let src = "export const f = wrap([1, 2], (a: number, b = cfg.alpha) => a);\n\
                   export function g(x: T) { return config[`beta`] + config['gamma'] + obj.delta; }\n\
                   const h = { m(y) { return y.epsilon; } };\nclass K { n(z) {} }\n";
        let tree = parser::parse_source(src.as_bytes(), LangId::Typescript).unwrap();
        let key_sets: [&[&str]; 4] = [
            &["alpha"],
            &["beta", "gamma"],
            &["delta", "epsilon", "missing"],
            &["missing"],
        ];
        let mut params = 0;
        let mut refs = 0;
        let _: std::ops::ControlFlow<()> = crate::engine::tree_walk::walk_preorder(
            tree.root_node(),
            crate::engine::tree_walk::Children::All,
            |node, _| {
                let expected = first_descendant_formal_parameters_recursive(node).map(|n| n.id());
                assert_eq!(
                    first_descendant_formal_parameters(node).map(|n| n.id()),
                    expected,
                    "{}",
                    node.to_sexp()
                );
                params += usize::from(expected.is_some());
                for keys in key_sets {
                    let keys: HashSet<&str> = keys.iter().copied().collect();
                    let expected =
                        ast_has_any_member_access_ref_recursive(node, src.as_bytes(), &keys);
                    assert_eq!(
                        ast_has_any_member_access_ref(node, src.as_bytes(), &keys),
                        expected,
                        "{keys:?}: {}",
                        node.to_sexp()
                    );
                    refs += usize::from(expected);
                }
                std::ops::ControlFlow::Continue(crate::engine::tree_walk::Walk::Descend)
            },
        );
        assert!(
            params > 5 && refs > 5,
            "見つかる場合も比べる: {params} {refs}"
        );
    }
}
