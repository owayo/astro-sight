//! Pass 3/4 per-fc 組み立て: 呼び出し元の復号と `FileImpact` の最終化。
//!
//! `analyze_impact_streaming` は各 `FileContext` を 1 件ずつ回し、
//!   Pass 3: `decode_caller_map` で `TypedCallerMap` → `CallerMap` (String 版) に decode
//!   Pass 4: `build_file_impact` で call_edges マージ + `ImpactedCaller` 整形 → `FileImpact`
//! を実行してすぐ callback に渡す。中間 `Vec<CallerMap>` を保持しないため RSS が節約される。
use std::collections::{HashMap, HashSet};

use crate::language::normalize_identifier;
use crate::models::impact::{FileImpact, ImpactedCaller};

use super::FileContext;
use super::types::{CallerMap, StringPool, TypedCallerMap};

/// Pass 3 (per-fc): 1 つの `TypedCallerMap` の ID を剥がして `CallerMap` を返す。
/// 呼び出し側で 1 fc_ix ずつ処理し、完了後
/// すぐ drop することで、旧実装の `Vec<CallerMap>` 全件同時保持 (0.7-1.2 GB) を回避する。
pub(super) fn decode_caller_map(typed_map: TypedCallerMap, pool: &StringPool) -> CallerMap {
    let mut out: CallerMap = HashMap::with_capacity(typed_map.len());
    for ((path_id, line), (caller_name_id, sym_entries)) in typed_map {
        let path_str = pool.get(path_id).to_string();
        let caller_name = pool.get(caller_name_id).to_string();
        let mut kept: Vec<String> = Vec::with_capacity(sym_entries.len());
        for (_, sym_name_id) in sym_entries {
            let sym_name = pool.get(sym_name_id).to_string();
            if !kept.contains(&sym_name) {
                kept.push(sym_name);
            }
        }
        if !kept.is_empty() {
            out.insert((path_str, line), (caller_name, kept));
        }
    }
    out
}

fn merge_same_file_calls(
    ctx: &FileContext,
    callers: &mut CallerMap,
    informational: &mut CallerMap,
) {
    if ctx.affected.is_empty() || ctx.call_edges.is_empty() {
        return;
    }

    let signatures: HashSet<_> = ctx.sig_changes.iter().map(|sc| sc.name.as_str()).collect();
    let mut affected = HashSet::new();
    let mut seen = HashSet::new();
    let mut by_callee: HashMap<_, Vec<_>> = HashMap::new();
    let mut targets = Vec::new();
    for sym in &ctx.affected {
        let key = normalize_identifier(ctx.lang_id, &sym.name);
        // 呼び出し元の除外には、シグネチャが変わらなかった関数も含める。
        affected.insert(key.clone());
        if matches!(sym.kind.as_str(), "function" | "method")
            && !signatures.contains(sym.name.as_str())
        {
            continue;
        }
        // 同じ呼び出し先でも、出力する名前は変更元の表記ごとに残す。
        if seen.insert(&sym.name) {
            by_callee.entry(key.clone()).or_default();
            targets.push((key, &sym.name));
        }
    }
    if targets.is_empty() {
        return;
    }

    for edge in &ctx.call_edges {
        #[cfg(test)]
        tests::visit_edge();
        let callee = normalize_identifier(ctx.lang_id, &edge.callee.name);
        let Some(edges) = by_callee.get_mut(callee.as_ref()) else {
            continue;
        };
        if !affected.contains(normalize_identifier(ctx.lang_id, &edge.caller.name).as_ref()) {
            edges.push(edge);
        }
    }

    // 同じ行に複数の呼び出し元があれば、従来どおり変更元の順、次に辺の順で先勝ち。
    for (key, name) in targets {
        let target = if ctx.compatible_signature_keys.contains(key.as_ref()) {
            &mut *informational
        } else {
            &mut *callers
        };
        for edge in &by_callee[&key] {
            #[cfg(test)]
            tests::visit_edge();
            let (_, symbols) = target
                .entry((ctx.new_path.clone(), edge.call_site.line))
                .or_insert_with(|| (edge.caller.name.clone(), Vec::new()));
            if !symbols.contains(name) {
                symbols.push(name.clone());
            }
        }
    }
}

/// Pass 4 (per-fc): 1 ファイル分の `CallerMap` と `FileContext` から `FileImpact` を組み立てる。
/// 同一ファイル内の `call_edges` もここでマージする。
///
/// `low_caller_map` は Phase 4 で導入された低確信度 caller (BareNameOnly + generic name)。
/// `impacted_callers` を汚染しないよう別フィールドで保持し、出力時には `confidence: "low"`
/// を付与する。
pub(super) fn build_file_impact(
    ctx: FileContext,
    mut caller_map: CallerMap,
    low_caller_map: CallerMap,
    mut informational_caller_map: CallerMap,
) -> FileImpact {
    merge_same_file_calls(&ctx, &mut caller_map, &mut informational_caller_map);

    let mut impacted_callers: Vec<ImpactedCaller> = caller_map
        .into_iter()
        .map(|((path, line), (name, mut symbols))| {
            // ahash RandomState 採用で HashMap の iteration 順序が非決定的になるため、
            // 出力の安定性を保つため各 caller 内の symbols もソートする。
            symbols.sort_unstable();
            ImpactedCaller {
                path,
                name,
                line,
                symbols,
                confidence: None,
                removed_symbols: Vec::new(),
                stale_symbols: Vec::new(),
            }
        })
        .collect();
    impacted_callers.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.line.cmp(&b.line)));

    // Phase 4: 低確信度 caller を `low_confidence_callers` として整形する。
    //
    // 二重計上の意図は「同じ caller 行で同じシンボルが両方に出ないこと」。
    // 旧実装は (path, line) ペア単位で除外していたが、これだと同じ caller 行で
    // 異なるシンボル参照が両方ある場合（例: high `config` + low `new`）に
    // low 側全体が消える誤動作があった (codex 分析)。
    //
    // 正しい dedupe:
    //   - `impacted_callers` 側に同じ (path, line, symbol) があれば low から消す
    //   - 同 (path, line) でも別 symbol なら low に残す
    //
    // 効率のため (path, line) 単位の `HashSet<&String>` を一度作ってから
    // O(1) lookup で retain する。
    let mut impacted_index: HashMap<(&str, usize), HashSet<&str>> = HashMap::new();
    for c in &impacted_callers {
        impacted_index
            .entry((c.path.as_str(), c.line))
            .or_default()
            .extend(c.symbols.iter().map(String::as_str));
    }

    let mut low_confidence_callers: Vec<ImpactedCaller> = low_caller_map
        .into_iter()
        .filter_map(|((path, line), (name, mut symbols))| {
            if let Some(impacted_syms) = impacted_index.get(&(path.as_str(), line)) {
                symbols.retain(|s| !impacted_syms.contains(s.as_str()));
            }
            if symbols.is_empty() {
                return None;
            }
            symbols.sort_unstable();
            Some(ImpactedCaller {
                path,
                name,
                line,
                symbols,
                confidence: Some("low".to_string()),
                removed_symbols: Vec::new(),
                stale_symbols: Vec::new(),
            })
        })
        .collect();
    low_confidence_callers.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.line.cmp(&b.line)));

    let mut low_index: HashMap<(&str, usize), HashSet<&str>> = HashMap::new();
    for c in &low_confidence_callers {
        low_index
            .entry((c.path.as_str(), c.line))
            .or_default()
            .extend(c.symbols.iter().map(String::as_str));
    }

    let mut informational_callers: Vec<ImpactedCaller> = informational_caller_map
        .into_iter()
        .filter_map(|((path, line), (name, mut symbols))| {
            if let Some(impacted_syms) = impacted_index.get(&(path.as_str(), line)) {
                symbols.retain(|s| !impacted_syms.contains(s.as_str()));
            }
            if let Some(low_syms) = low_index.get(&(path.as_str(), line)) {
                symbols.retain(|s| !low_syms.contains(s.as_str()));
            }
            if symbols.is_empty() {
                return None;
            }
            symbols.sort_unstable();
            Some(ImpactedCaller {
                path,
                name,
                line,
                symbols,
                confidence: Some("informational".to_string()),
                removed_symbols: Vec::new(),
                stale_symbols: Vec::new(),
            })
        })
        .collect();
    informational_callers.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.line.cmp(&b.line)));

    FileImpact {
        path: ctx.new_path,
        hunks: ctx.hunks,
        affected_symbols: ctx.affected,
        signature_changes: ctx.sig_changes,
        impacted_callers,
        low_confidence_callers,
        informational_callers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::language::LangId;
    use crate::models::call::{CallEdge, CallEndpoint, CallSite};
    use crate::models::impact::{AffectedSymbol, SignatureChange};
    use crate::models::location::{Point, Range};

    thread_local! {
        static EDGE_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    pub(super) fn visit_edge() {
        EDGE_VISITS.set(EDGE_VISITS.get() + 1);
    }

    fn affected(name: &str, kind: &str) -> AffectedSymbol {
        AffectedSymbol {
            qualified_name: None,
            change_evidence: None,
            name: name.into(),
            kind: kind.into(),
            change_type: "modified".into(),
        }
    }

    fn signature(name: &str) -> SignatureChange {
        SignatureChange {
            name: name.into(),
            old_signature: format!("{name}(a)"),
            new_signature: format!("{name}(a, b)"),
        }
    }

    fn call(caller: &str, callee: &str, line: usize) -> CallEdge {
        let point = Point { line, column: 0 };
        let endpoint = |name: &str| CallEndpoint {
            name: name.into(),
            range: Range {
                start: point,
                end: point,
            },
        };
        CallEdge {
            caller: endpoint(caller),
            callee: endpoint(callee),
            call_site: CallSite { line, column: 0 },
        }
    }

    #[test]
    fn same_file_calls_visit_only_matching_edges_per_distinct_name() {
        for repeated in [false, true] {
            let mut ctx = empty_ctx("app.ts");
            ctx.lang_id = LangId::Typescript;
            for i in 0..32 {
                let name = if repeated {
                    "f".into()
                } else {
                    format!("f{i}")
                };
                ctx.affected.push(affected(&name, "method"));
                ctx.sig_changes.push(signature(&name));
                ctx.call_edges.push(call("run", "other", i));
                ctx.call_edges.push(call("run", &name, i));
            }
            let edges = ctx.call_edges.len();
            EDGE_VISITS.set(0);
            let imp = build_file_impact(ctx, HashMap::new(), HashMap::new(), HashMap::new());
            assert_eq!(imp.impacted_callers.len(), 32);
            for (i, caller) in imp.impacted_callers.iter().enumerate() {
                let name = if repeated {
                    "f".into()
                } else {
                    format!("f{i}")
                };
                assert_eq!(caller.line, i);
                assert_eq!(caller.symbols, [name]);
            }
            assert!(
                EDGE_VISITS.get() <= edges * 2,
                "{} visits",
                EDGE_VISITS.get()
            );
        }
    }

    #[test]
    fn same_file_calls_keep_original_spellings_and_first_caller() {
        let mut ctx = empty_ctx("app.xojo_code");
        ctx.lang_id = LangId::Xojo;
        ctx.affected = vec![
            affected("Write", "method"),
            affected("WRITE", "method"),
            affected("Read", "function"),
            affected("read", "function"),
            affected("Body", "method"),
            affected("Flag", "function"),
            affected("Flag", "constant"),
            affected("Safe", "method"),
        ];
        ctx.sig_changes = ["Write", "Read", "read", "Safe"].map(signature).into();
        ctx.compatible_signature_keys.insert("safe".into());
        ctx.call_edges = vec![
            call("second", "READ", 8),
            call("first", "write", 8),
            call("again", "Write", 8),
            call("later", "Read", 9),
            call("BODY", "Write", 10),
            call("other", "Body", 11),
            call("other", "FLAG", 12),
            call("other", "SAFE", 13),
        ];
        let existing = caller_map(vec![("app.xojo_code", 9, "existing", vec!["Read"])]);
        let imp = build_file_impact(ctx, existing, HashMap::new(), HashMap::new());
        let high = &imp.impacted_callers;
        assert_eq!(high.len(), 3);
        assert_eq!(high[0].line, 8);
        assert_eq!(high[0].name, "first");
        assert_eq!(high[0].symbols, ["Read", "Write", "read"]);
        assert_eq!(high[1].line, 9);
        assert_eq!(high[1].name, "existing");
        assert_eq!(high[1].symbols, ["Read", "read"]);
        assert_eq!(high[2].line, 12);
        assert_eq!(high[2].symbols, ["Flag"]);
        assert_eq!(imp.informational_callers.len(), 1);
        assert_eq!(imp.informational_callers[0].line, 13);
        assert_eq!(imp.informational_callers[0].symbols, ["Safe"]);
    }

    fn empty_ctx(path: &str) -> FileContext {
        FileContext {
            rebound_const_callers: Default::default(),
            python_modified_direct_function_names: Default::default(),
            python_modified_module_function_names: Default::default(),
            js_modified_direct_function_names: Default::default(),
            new_path: path.to_string(),
            lang_id: LangId::Php,
            affected: Vec::new(),
            sig_changes: Vec::new(),
            compatible_signature_keys: std::collections::HashSet::new(),
            hunks: Vec::new(),
            call_edges: Vec::new(),
            cross_file_symbol_keys: std::collections::HashSet::new(),
            method_parent_types: Default::default(),
            changed_methods: Default::default(),
            reach: Default::default(),
            affected_name_by_cikey: std::collections::HashMap::new(),
            object_member_changes: std::collections::HashMap::new(),
            jsx_prop_changes: std::collections::HashMap::new(),
            rust_function_names: Default::default(),
            rust_free_function_names: Default::default(),
            rust_super_functions: Default::default(),
            rust_receiverless_associated_names: Default::default(),
            rust_free_function_diff: None,
            rust_method_visibility: None,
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

    fn caller_map(entries: Vec<(&str, usize, &str, Vec<&str>)>) -> CallerMap {
        let mut m: CallerMap = HashMap::new();
        for (p, l, caller, syms) in entries {
            m.insert(
                (p.to_string(), l),
                (
                    caller.to_string(),
                    syms.into_iter().map(String::from).collect(),
                ),
            );
        }
        m
    }

    /// 同 (path, line) の caller に異なるシンボル参照がある場合、
    /// high 側に存在しない low シンボルは保持されること。
    /// 旧実装は (path, line) ペア単位で除外していたため、
    /// 同行の `config` (high) があるだけで `new` (low) も消えていた。
    #[test]
    fn build_file_impact_keeps_low_when_different_symbol_at_same_line() {
        let ctx = empty_ctx("src/Caller.php");
        let high = caller_map(vec![("src/Caller.php", 42, "doStuff", vec!["config"])]);
        let low = caller_map(vec![("src/Caller.php", 42, "doStuff", vec!["new"])]);

        let imp = build_file_impact(ctx, high, low, HashMap::new());

        assert_eq!(imp.impacted_callers.len(), 1);
        assert_eq!(imp.impacted_callers[0].symbols, vec!["config".to_string()]);
        assert_eq!(imp.low_confidence_callers.len(), 1);
        assert_eq!(
            imp.low_confidence_callers[0].symbols,
            vec!["new".to_string()]
        );
        assert_eq!(
            imp.low_confidence_callers[0].confidence.as_deref(),
            Some("low")
        );
    }

    /// 同 (path, line) で同じシンボル名が high/low 両方にある場合は
    /// low 側から除外されること（強い信号を優先）。
    #[test]
    fn build_file_impact_drops_low_when_same_symbol_at_same_line() {
        let ctx = empty_ctx("src/Caller.php");
        let high = caller_map(vec![("src/Caller.php", 42, "doStuff", vec!["new"])]);
        let low = caller_map(vec![("src/Caller.php", 42, "doStuff", vec!["new"])]);

        let imp = build_file_impact(ctx, high, low, HashMap::new());

        assert_eq!(imp.impacted_callers.len(), 1);
        assert_eq!(imp.impacted_callers[0].symbols, vec!["new".to_string()]);
        assert!(imp.low_confidence_callers.is_empty());
    }

    /// 同 (path, line) の low caller で symbols が一部だけ high と被っているとき、
    /// 被っていないシンボルだけが low に残ること。
    #[test]
    fn build_file_impact_drops_only_overlapping_symbols_from_low() {
        let ctx = empty_ctx("src/Caller.php");
        let high = caller_map(vec![("src/Caller.php", 42, "doStuff", vec!["new"])]);
        let low = caller_map(vec![(
            "src/Caller.php",
            42,
            "doStuff",
            vec!["new", "update"],
        )]);

        let imp = build_file_impact(ctx, high, low, HashMap::new());

        assert_eq!(imp.impacted_callers.len(), 1);
        assert_eq!(imp.impacted_callers[0].symbols, vec!["new".to_string()]);
        assert_eq!(imp.low_confidence_callers.len(), 1);
        assert_eq!(
            imp.low_confidence_callers[0].symbols,
            vec!["update".to_string()]
        );
    }

    /// high 側に caller がない場合、low 側がそのまま保持されること。
    #[test]
    fn build_file_impact_keeps_low_when_no_high() {
        let ctx = empty_ctx("src/Caller.php");
        let high: CallerMap = HashMap::new();
        let low = caller_map(vec![("src/Caller.php", 42, "doStuff", vec!["new"])]);

        let imp = build_file_impact(ctx, high, low, HashMap::new());

        assert!(imp.impacted_callers.is_empty());
        assert_eq!(imp.low_confidence_callers.len(), 1);
        assert_eq!(
            imp.low_confidence_callers[0].symbols,
            vec!["new".to_string()]
        );
    }

    /// informational caller は high / low より弱い信号として扱う。
    /// 同じ (path, line, symbol) が high または low にある場合は informational から除外し、
    /// 同じ行でも別シンボルなら情報提供として残す。
    #[test]
    fn build_file_impact_dedupes_informational_after_high_and_low() {
        let ctx = empty_ctx("src/Caller.php");
        let high = caller_map(vec![("src/Caller.php", 42, "doStuff", vec!["config"])]);
        let low = caller_map(vec![("src/Caller.php", 42, "doStuff", vec!["new"])]);
        let info = caller_map(vec![(
            "src/Caller.php",
            42,
            "doStuff",
            vec!["config", "new", "readOnlyImport"],
        )]);

        let imp = build_file_impact(ctx, high, low, info);

        assert_eq!(imp.impacted_callers.len(), 1);
        assert_eq!(imp.low_confidence_callers.len(), 1);
        assert_eq!(imp.informational_callers.len(), 1);
        assert_eq!(
            imp.informational_callers[0].symbols,
            vec!["readOnlyImport".to_string()]
        );
        assert_eq!(
            imp.informational_callers[0].confidence.as_deref(),
            Some("informational")
        );
    }
}
