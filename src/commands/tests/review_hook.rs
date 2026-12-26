//! `build_review_hook_json` の blocking / informational 分類のテスト。

#[allow(unused_imports)]
use crate::commands::tests::common::*;
#[allow(unused_imports)]
use crate::commands::*;
#[allow(unused_imports)]
use crate::models::review::{
    ApiChanges, ApiSymbol, ApiSymbolChange, CompatibleApiModification, MissingCochange,
    MovedSymbol, PropertyToFieldChange, ReviewResult,
};
#[allow(unused_imports)]
use std::collections::HashSet;
#[allow(unused_imports)]
use std::fs;
#[allow(unused_imports)]
use std::io::Cursor;
#[allow(unused_imports)]
use std::process::Command;

#[test]
fn change_evidence_hook_requires_proven_change_or_existing_detection() {
    use crate::models::change_evidence::{
        ChangeAnalysis, ChangeEvidence, ChangeUnknownReason, ChangedPart,
    };
    use crate::models::impact::{AffectedSymbol, ContextResult, FileImpact};
    let result = |evidence| ReviewResult {
        impact: ContextResult {
            changes: vec![FileImpact {
                path: "a.rs".into(),
                hunks: Vec::new(),
                affected_symbols: vec![AffectedSymbol {
                    qualified_name: None,
                    name: "helper".into(),
                    kind: "function".into(),
                    change_type: "modified".into(),
                    change_evidence: Some(evidence),
                }],
                signature_changes: Vec::new(),
                impacted_callers: Vec::new(),
                low_confidence_callers: Vec::new(),
                informational_callers: Vec::new(),
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    let unknown = ChangeEvidence::unknown(ChangeUnknownReason::UnsupportedSyntax);
    let empty = ChangeEvidence {
        analysis: ChangeAnalysis::Known,
        changed_parts: Vec::new(),
        annotation_only: Some(false),
        call_shape_unchanged: Some(true),
        unknown_reason: None,
    };
    for evidence in [unknown.clone(), empty] {
        let build = build_review_hook_json(&result(evidence), ".", false);
        assert!(build.value.is_none());
        assert!(!build.is_blocking);
    }
    let mut reported = result(unknown.clone());
    reported.impact.changes[0]
        .affected_symbols
        .push(AffectedSymbol {
            qualified_name: None,
            name: "main".into(),
            kind: "function".into(),
            change_type: "modified".into(),
            change_evidence: Some(ChangeEvidence {
                analysis: ChangeAnalysis::Known,
                changed_parts: vec![ChangedPart::Body],
                annotation_only: Some(false),
                call_shape_unchanged: Some(true),
                unknown_reason: None,
            }),
        });
    let build = build_review_hook_json(&reported, ".", false);
    assert!(!build.is_blocking);
    let value = build.value.expect("proven body change is informational");
    assert_eq!(value["blocking_categories"], serde_json::json!([]));
    assert_eq!(value["change_evidence"].as_array().unwrap().len(), 2);
    assert_eq!(
        value["change_evidence"][0]["change_evidence"],
        serde_json::to_value(&unknown).unwrap()
    );
    assert_eq!(
        value["change_evidence"][1]["change_evidence"]["changed_parts"],
        serde_json::json!(["body"])
    );

    let mut blocking = result(unknown.clone());
    blocking.api_changes.removed.push(ApiSymbol {
        name: "removed".into(),
        inline_module: None,
        kind: "function".into(),
        file: "b.rs".into(),
        refs_internal: 0,
        cfg_availability: None,
        name_lookups: None,
        stale_imports: None,
    });
    let build = build_review_hook_json(&blocking, ".", false);
    assert!(build.is_blocking);
    let value = build.value.expect("existing API removal remains blocking");
    assert_eq!(value["blocking_categories"], serde_json::json!(["api.rm"]));
    assert_eq!(
        value["api"]["rm"],
        serde_json::json!([{"n": "removed", "f": "b.rs"}])
    );
    assert_eq!(value["change_evidence"].as_array().unwrap().len(), 1);
    assert_eq!(
        value["change_evidence"][0]["change_evidence"],
        serde_json::to_value(unknown).unwrap()
    );
}

fn test_only_api_fixture(const_value: bool) -> ReviewResult {
    let change = ApiSymbolChange {
        change_evidence: None,
        inline_module: None,
        unverified: None,
        name: "PAGE_URL".into(),
        kind: "variable".into(),
        file: "e2e/pages.ts".into(),
        old_signature: None,
        new_signature: None,
        reference_evidence: None,
        no_resolved_internal_callers: false,
        contract_change: None,
    };
    ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        api_changes: if const_value {
            ApiChanges {
                type_change_evidence: Vec::new(),
                const_value_changes: vec![change],
                ..Default::default()
            }
        } else {
            ApiChanges {
                type_change_evidence: Vec::new(),
                modified: vec![change],
                ..Default::default()
            }
        },
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: vec![crate::models::review::DeadSymbol {
            reference_evidence: None,
            name: "PAGE_URL".into(),
            kind: "variable".into(),
            file: "e2e/pages.ts".into(),
            line: Some(1),
        }],
        ..Default::default()
    }
}

#[test]
fn test_only_api_changes_keep_output_without_blocking() {
    for const_value in [false, true] {
        let result = test_only_api_fixture(const_value);
        for strict in [false, true] {
            let build = build_review_hook_json(&result, ".", strict);
            assert!(
                !build.is_blocking,
                "test-only, const={const_value}, strict={strict}"
            );
            let json = build.value.unwrap();
            let bucket = if const_value { "const_value" } else { "mod" };
            assert_eq!(json["api"][bucket][0]["n"], "PAGE_URL", "{json}");
            assert_eq!(json["blocking_categories"], serde_json::json!([]), "{json}");
        }
    }
}

#[test]
fn test_only_api_proof_requires_same_identity_and_complete_analysis() {
    for const_value in [false, true] {
        for case in [
            "file",
            "name",
            "kind",
            "line",
            "truncated",
            "impact truncated",
            "no refs",
            "mixed",
        ] {
            let mut result = test_only_api_fixture(const_value);
            match case {
                "file" => result.test_only_symbols[0].file = "other.ts".into(),
                "name" => result.test_only_symbols[0].name = "OTHER".into(),
                "kind" => result.test_only_symbols[0].kind = "function".into(),
                "line" => result.test_only_symbols[0].line = None,
                "truncated" => {
                    result
                        .truncations
                        .push(crate::models::truncation::TruncationInfo::new(
                            None,
                            crate::models::truncation::TruncationReason::UnanalyzableSource,
                            "incomplete source inventory".into(),
                        ))
                }
                "no refs" => result.test_only_symbols.clear(),
                "impact truncated" => {
                    result
                        .impact
                        .truncations
                        .push(crate::models::truncation::TruncationInfo::new(
                            None,
                            crate::models::truncation::TruncationReason::ParseErrorRegion,
                            "incomplete impact analysis".into(),
                        ))
                }
                "mixed" => {
                    let changes = if const_value {
                        &mut result.api_changes.const_value_changes
                    } else {
                        &mut result.api_changes.modified
                    };
                    let mut production = changes[0].clone();
                    production.name = "LIVE_URL".into();
                    changes.push(production);
                }
                _ => unreachable!(),
            }
            let build = build_review_hook_json(&result, ".", true);
            assert!(build.is_blocking, "{const_value}/{case}");
            let json = build.value.unwrap();
            let bucket = if const_value { "const_value" } else { "mod" };
            assert_eq!(json["api"][bucket][0]["n"], "PAGE_URL", "{json}");
            assert!(
                json["blocking_categories"]
                    .as_array()
                    .unwrap()
                    .contains(&serde_json::json!(format!("api.{bucket}"))),
                "{json}"
            );
        }
    }
}

#[test]
fn callback_body_hook_reports_unverified_changes_and_supports_strict_mode() {
    use crate::models::review::{CallbackBodyChange, CallbackBodyChangeReason};
    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        api_changes: ApiChanges {
            type_change_evidence: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            callback_body_changes: vec![CallbackBodyChange {
                change: ApiSymbolChange {
                    change_evidence: None,
                    inline_module: None,
                    unverified: None,
                    name: "store".into(),
                    kind: "variable".into(),
                    file: "store.ts".into(),
                    old_signature: Some(
                        "export const store = create(() => ({ a: 1, b: 2 }))".into(),
                    ),
                    new_signature: Some("export const store = create(() => ({ a: 1 }))".into()),
                    reference_evidence: None,
                    no_resolved_internal_callers: false,
                    contract_change: None,
                },
                reason: CallbackBodyChangeReason::CallbackBodyChange,
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    let json = serde_json::to_value(&result).unwrap();
    assert_eq!(
        json["api_changes"]["callback_body_changes"][0]["name"],
        "store"
    );
    assert_eq!(
        json["api_changes"]["callback_body_changes"][0]["reason"],
        "callback_body_change"
    );
    assert!(
        !json["api_changes"]["callback_body_changes"][0]["old_signature"]
            .as_str()
            .unwrap()
            .is_empty()
    );
    for strict in [false, true] {
        let build = build_review_hook_json(&result, ".", strict);
        assert_eq!(build.is_blocking, strict);
        let json = build.value.unwrap();
        assert_eq!(
            json["api"]["callback_body"][0]["reason"],
            "callback_body_change"
        );
        assert_eq!(
            json["blocking_categories"],
            if strict {
                serde_json::json!(["api.callback_body"])
            } else {
                serde_json::json!([])
            }
        );
    }
}

/// compatible_modified (mod_compat) のみの api 変更は informational として hook JSON に
/// 出すが blocking にはしない。
#[test]
fn build_review_hook_json_compatible_modified_is_informational() {
    let dir = tempfile::tempdir().expect("tempdir");
    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: Vec::new(),
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: Vec::new(),
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: vec![CompatibleApiModification {
                change_evidence: None,
                inline_module: None,
                name: "ScheduleItem".to_string(),
                kind: "constant".to_string(),
                file: "ScheduleItem.tsx".to_string(),
                old_signature: None,
                new_signature: None,
                reason: "react_component_wrapper".to_string(),
            }],
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };
    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    assert!(
        build.value.is_some(),
        "mod_compat は情報提供として hook JSON に出すべき"
    );
    assert!(!build.is_blocking, "mod_compat (互換変更) は非 blocking");
    assert_eq!(
        build.value.unwrap().to_string(),
        concat!(
            r#"{"api":{"mod_compat":[{"f":"ScheduleItem.tsx","n":"ScheduleItem","reason":"react_component_wrapper"}]},"#,
            r#""blocking_categories":[],"#,
            r#""hint":"False positives? Run astro-sight-triage skill."}"#
        ),
        "preserve_order が有効でも hook の JSON キー順を保つ"
    );
}

/// mod_compat に分類済みのシンボルに紐づく cross-file impact は、破壊的影響ではなく
/// 参考情報として扱う。api 側だけ非 blocking でも impacts が残ると Stop hook が
/// 自己矛盾した blocking 出力になるため、同じシンボルの impacts から除外する。
#[test]
fn build_review_hook_json_compatible_modified_impact_is_informational() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("TaskDetailHeader.tsx"),
        "export const TaskDetailHeader = memo(function TaskDetailHeader() { return null; });\n",
    )
    .expect("write changed file");
    fs::write(
        dir.path().join("TaskDetailContent.tsx"),
        "export const view = <TaskDetailHeader />;\n",
    )
    .expect("write caller file");

    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: vec![crate::models::impact::FileImpact {
                path: "TaskDetailHeader.tsx".to_string(),
                hunks: Vec::new(),
                affected_symbols: vec![crate::models::impact::AffectedSymbol {
                    qualified_name: None,
                    change_evidence: None,
                    name: "TaskDetailHeader".to_string(),
                    kind: "function".to_string(),
                    change_type: "modified".to_string(),
                }],
                signature_changes: Vec::new(),
                impacted_callers: vec![crate::models::impact::ImpactedCaller {
                    path: "TaskDetailContent.tsx".to_string(),
                    name: "TaskDetailContent".to_string(),
                    line: 1,
                    symbols: vec!["TaskDetailHeader".to_string()],
                    confidence: None,
                    removed_symbols: Vec::new(),
                    stale_symbols: Vec::new(),
                }],
                low_confidence_callers: Vec::new(),
                informational_callers: Vec::new(),
            }],
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: Vec::new(),
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: vec![CompatibleApiModification {
                change_evidence: None,
                inline_module: None,
                name: "TaskDetailHeader".to_string(),
                kind: "function".to_string(),
                file: "TaskDetailHeader.tsx".to_string(),
                old_signature: Some("export function TaskDetailHeader()".to_string()),
                new_signature: Some(
                    "export const TaskDetailHeader = memo(function TaskDetailHeader()".to_string(),
                ),
                reason: "react_component_wrapper".to_string(),
            }],
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    let hook_json = build.value.expect("hook json should be generated");
    assert!(
        !build.is_blocking,
        "mod_compat 起因の impact だけなら Stop hook を止めないべき"
    );
    assert!(
        hook_json.get("impacts").is_none(),
        "mod_compat と同じシンボルの impacts は hook の blocking 出力から除外されるべき"
    );
    assert_eq!(
        hook_json["api"]["mod_compat"][0]["reason"],
        "react_component_wrapper"
    );
}

#[test]
fn build_review_hook_json_mixed_compatible_and_breaking_impact_keeps_breaking_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("TaskDetailHeader.tsx"),
        "export const TaskDetailHeader = memo(function TaskDetailHeader() { return null; });\nexport function loadTask(id: string, required: boolean) {}\n",
    )
    .expect("write changed file");
    fs::write(
        dir.path().join("TaskDetailContent.tsx"),
        "export const view = <TaskDetailHeader />;\nloadTask('1');\n",
    )
    .expect("write caller file");

    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: vec![crate::models::impact::FileImpact {
                path: "TaskDetailHeader.tsx".to_string(),
                hunks: Vec::new(),
                affected_symbols: vec![
                    crate::models::impact::AffectedSymbol {
                        qualified_name: None,
                        change_evidence: None,
                        name: "TaskDetailHeader".to_string(),
                        kind: "function".to_string(),
                        change_type: "modified".to_string(),
                    },
                    crate::models::impact::AffectedSymbol {
                        qualified_name: None,
                        change_evidence: None,
                        name: "loadTask".to_string(),
                        kind: "function".to_string(),
                        change_type: "modified".to_string(),
                    },
                ],
                signature_changes: Vec::new(),
                impacted_callers: vec![crate::models::impact::ImpactedCaller {
                    path: "TaskDetailContent.tsx".to_string(),
                    name: "TaskDetailContent".to_string(),
                    line: 2,
                    symbols: vec!["TaskDetailHeader".to_string(), "loadTask".to_string()],
                    confidence: None,
                    removed_symbols: Vec::new(),
                    stale_symbols: Vec::new(),
                }],
                low_confidence_callers: Vec::new(),
                informational_callers: Vec::new(),
            }],
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: vec![ApiSymbolChange {
                change_evidence: None,
                inline_module: None,
                unverified: None,
                name: "loadTask".to_string(),
                kind: "function".to_string(),
                file: "TaskDetailHeader.tsx".to_string(),
                old_signature: Some("export function loadTask(id: string)".to_string()),
                new_signature: Some(
                    "export function loadTask(id: string, required: boolean)".to_string(),
                ),
                reference_evidence: None,
                no_resolved_internal_callers: false,
                contract_change: None,
            }],
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: vec![CompatibleApiModification {
                change_evidence: None,
                inline_module: None,
                name: "TaskDetailHeader".to_string(),
                kind: "function".to_string(),
                file: "TaskDetailHeader.tsx".to_string(),
                old_signature: Some("export function TaskDetailHeader()".to_string()),
                new_signature: Some(
                    "export const TaskDetailHeader = memo(function TaskDetailHeader()".to_string(),
                ),
                reason: "react_component_wrapper".to_string(),
            }],
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    let hook_json = build.value.expect("hook json should be generated");
    assert!(
        build.is_blocking,
        "破壊的 api.mod が同じ caller にあれば blocking を維持すべき"
    );
    let impacts = hook_json["impacts"].as_array().expect("impacts array");
    assert_eq!(impacts[0]["syms"], serde_json::json!(["loadTask"]));
    assert_eq!(impacts[0]["refs"][0]["s"], serde_json::json!(["loadTask"]));
}

#[test]
fn build_review_hook_json_returns_none_when_no_issues() {
    let dir = tempfile::tempdir().expect("tempdir");

    let build = build_review_hook_json(
        &ReviewResult::default(),
        dir.path().to_str().expect("utf-8 path"),
        false,
    );
    assert!(
        build.value.is_none(),
        "問題がない review 結果では hook JSON を生成しないべき"
    );
    assert!(!build.is_blocking, "出力なしなら blocking にしないべき");
}

/// cochange のみの場合は出力はするが exit 1 にはしない (informational)
#[test]
fn build_review_hook_json_cochange_only_is_informational() {
    let dir = tempfile::tempdir().expect("tempdir");

    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: Vec::new(),
            ..Default::default()
        },
        missing_cochanges: vec![MissingCochange {
            file: "a.rs".to_string(),
            expected_with: "b.rs".to_string(),
            confidence: 0.9,
            co_changes: 9,
            denominator: Some(10),
            evidence: None,
            interpretation: crate::models::cochange::CoChangeInterpretation::HISTORY_ONLY,
            ranking_score: None,
        }],
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: Vec::new(),
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    assert!(
        build.value.is_some(),
        "cochange は情報提供として JSON 出力はするべき"
    );
    assert!(
        !build.is_blocking,
        "cochange のみの場合は Stop hook を止めないべき"
    );

    // 標本の大きさを出力から読めるようにする。`c` (confidence %) だけでは 1/1 と 9/10 の
    // 区別がつかず、「共変更 90%」の表示だけでトリアージが判断してしまう。
    let entry = build.value.expect("hook JSON")["cochange"][0].clone();
    assert_eq!(entry["c"], 90, "confidence は百分率");
    assert_eq!(entry["n"], 9, "共変更コミット数 (分子) を併記する");
    assert_eq!(entry["d"], 10, "集計対象コミット数 (分母) を併記する");
    assert_eq!(entry["e"], "blame", "変更行の履歴も証拠種別を明示する");
}

/// ファイル履歴 fallback で作った証拠は `e: "history"` として区別できるようにする。
///
/// 変更行 blame は「今回触った行の履歴」なので相関が今回の変更に紐づくが、history
/// fallback は「ファイル全体の直近コミット」なので今回の変更内容と無関係な共変更まで
/// 含む。同じ `c` / `n` / `d` でも証拠の強さが違うため、トリアージがそこを読めるようにする。
#[test]
fn build_review_hook_json_cochange_marks_history_evidence() {
    let dir = tempfile::tempdir().expect("tempdir");

    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: Vec::new(),
            ..Default::default()
        },
        missing_cochanges: vec![MissingCochange {
            file: "a.rs".to_string(),
            expected_with: "b.rs".to_string(),
            confidence: 1.0,
            co_changes: 3,
            denominator: Some(3),
            evidence: Some(crate::models::cochange::CoChangeEvidence::History),
            interpretation: crate::models::cochange::CoChangeInterpretation::HISTORY_ONLY,
            ranking_score: None,
        }],
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: Vec::new(),
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    let entry = build.value.expect("hook JSON")["cochange"][0].clone();
    assert_eq!(
        entry["e"], "history",
        "履歴 fallback 由来の証拠は e で区別できるべき"
    );
    assert!(!build.is_blocking, "cochange は informational のまま");
}

/// 分母が算出できなかった missing_cochange では `d` を省略する
/// (存在しない値を 0 として出すと「分母 0」と読めてしまう)。
#[test]
fn build_review_hook_json_cochange_omits_denominator_when_unknown() {
    let dir = tempfile::tempdir().expect("tempdir");
    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: Vec::new(),
            ..Default::default()
        },
        missing_cochanges: vec![MissingCochange {
            file: "a.rs".to_string(),
            expected_with: "b.rs".to_string(),
            confidence: 1.0,
            co_changes: 3,
            denominator: None,
            evidence: None,
            interpretation: crate::models::cochange::CoChangeInterpretation::HISTORY_ONLY,
            ranking_score: None,
        }],
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: Vec::new(),
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    let entry = build.value.expect("hook JSON")["cochange"][0].clone();
    assert_eq!(entry["n"], 3, "分子は常に出す");
    assert!(
        entry.get("d").is_none(),
        "分母が不明なら省略する: {entry:?}"
    );
}

/// import-only などの informational impact は hook JSON に出すが、blocking にはしない。
#[test]
fn build_review_hook_json_impact_info_only_is_informational() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src_dir = dir.path().join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");
    fs::write(
        src_dir.join("lib.ts"),
        "export function compute() { return 1; }\n",
    )
    .expect("write changed file");
    fs::write(
        src_dir.join("consumer.ts"),
        "import { compute } from './lib';\n",
    )
    .expect("write caller file");

    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: vec![crate::models::impact::FileImpact {
                path: "src/lib.ts".to_string(),
                hunks: Vec::new(),
                affected_symbols: vec![crate::models::impact::AffectedSymbol {
                    qualified_name: None,
                    change_evidence: None,
                    name: "compute".to_string(),
                    kind: "function".to_string(),
                    change_type: "modified".to_string(),
                }],
                signature_changes: Vec::new(),
                impacted_callers: Vec::new(),
                low_confidence_callers: Vec::new(),
                informational_callers: vec![crate::models::impact::ImpactedCaller {
                    path: "src/consumer.ts".to_string(),
                    name: "compute".to_string(),
                    line: 1,
                    symbols: vec!["compute".to_string()],
                    confidence: Some("informational".to_string()),
                    removed_symbols: Vec::new(),
                    stale_symbols: Vec::new(),
                }],
            }],
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: Vec::new(),
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    let hook_json = build.value.expect("impact_info should be emitted");
    assert!(
        !build.is_blocking,
        "impact_info だけなら Stop hook を止めないべき"
    );
    assert!(
        hook_json.get("impacts").is_none(),
        "informational impact は blocking impacts には混ぜない"
    );
    assert_eq!(
        hook_json["impact_info"][0]["refs"][0]["s"],
        serde_json::json!(["compute"])
    );
}

/// api.add のみの場合は informational として出力されるが blocking にはしない
#[test]
fn build_review_hook_json_api_add_only_is_informational() {
    let dir = tempfile::tempdir().expect("tempdir");

    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: Vec::new(),
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: vec![ApiSymbol {
                inline_module: None,
                name: "foo".to_string(),
                kind: "function".to_string(),
                file: "a.rs".to_string(),
                refs_internal: 0,
                cfg_availability: None,
                name_lookups: None,
                stale_imports: None,
            }],
            removed: Vec::new(),
            modified: Vec::new(),
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    assert!(build.value.is_some(), "api.add は hook JSON に出すべき");
    assert!(
        !build.is_blocking,
        "api.add のみ (additive) は Stop hook を止めないべき"
    );
}

/// api.add には抽出条件の自己記述 `add_scope` が付き、`add` が空なら付かない。
/// これが無いと「載らない新規 export = 検出漏れ」と誤認したトリアージが走る
/// (Issue 2026-07-27-api-add-scope-not-visible)
#[test]
fn build_review_hook_json_api_add_carries_extraction_scope() {
    let dir = tempfile::tempdir().expect("tempdir");
    let empty_api = || ApiChanges {
        implementations: Vec::new(),
        type_change_evidence: Vec::new(),
        added_reference_summary: Vec::new(),
        type_dependency_symbols: Default::default(),
        unresolved_modified_callers: vec![],
        unchanged_static_consts: Vec::new(),
        type_annotation_changes: Vec::new(),
        unchanged_type_annotations: Vec::new(),
        callback_body_changes: Vec::new(),
        uncertain_removals: Vec::new(),
        removed_unresolved: Vec::new(),
        parse_truncations: Vec::new(),
        added: Vec::new(),
        removed: Vec::new(),
        modified: Vec::new(),
        moved: Vec::new(),
        property_to_field: Vec::new(),
        removed_dead: Vec::new(),
        modified_closed_in_diff: Vec::new(),
        const_value_changes: Vec::new(),
        import_rebindings: Vec::new(),
        compatible_modified: Vec::new(),
    };
    let review_with = |api_changes: ApiChanges| ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: Vec::new(),
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes,
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let with_add = review_with(ApiChanges {
        type_change_evidence: Vec::new(),
        unchanged_static_consts: Vec::new(),
        type_annotation_changes: Vec::new(),
        unchanged_type_annotations: Vec::new(),
        uncertain_removals: Vec::new(),
        removed_unresolved: Vec::new(),
        parse_truncations: Vec::new(),
        added: vec![ApiSymbol {
            inline_module: None,
            name: "foo".to_string(),
            kind: "function".to_string(),
            file: "a.rs".to_string(),
            refs_internal: 0,
            cfg_availability: None,
            name_lookups: None,
            stale_imports: None,
        }],
        ..empty_api()
    });
    let build = build_review_hook_json(&with_add, dir.path().to_str().expect("utf-8 path"), false);
    let api = build.value.expect("hook JSON")["api"].clone();
    assert_eq!(
        api["add_scope"], "no_cross_file_refs_in_diff",
        "api.add の抽出条件 (同一 diff の他ファイルから実利用参照なし) を出力から読めるようにする"
    );

    // `add` が空なら `add_scope` も出さない (無意味なトークンを増やさない)
    let without_add = review_with(ApiChanges {
        type_change_evidence: Vec::new(),
        unchanged_static_consts: Vec::new(),
        type_annotation_changes: Vec::new(),
        unchanged_type_annotations: Vec::new(),
        uncertain_removals: Vec::new(),
        removed_unresolved: Vec::new(),
        parse_truncations: Vec::new(),
        removed: vec![ApiSymbol {
            inline_module: None,
            name: "bar".to_string(),
            kind: "function".to_string(),
            file: "a.rs".to_string(),
            refs_internal: 0,
            cfg_availability: None,
            name_lookups: None,
            stale_imports: None,
        }],
        ..empty_api()
    });
    let build = build_review_hook_json(
        &without_add,
        dir.path().to_str().expect("utf-8 path"),
        false,
    );
    let api = build.value.expect("hook JSON")["api"].clone();
    assert!(
        api.get("add_scope").is_none(),
        "add が空なら add_scope も省略する"
    );
}

/// api.add の各シンボルには同一ファイル内の実利用参照数 `ri` が付き、0 なら省略される。
/// `add_scope` は「同一 diff の他ファイルから参照されていない」抽出範囲しか表せず、
/// 同一ファイル内の型注釈参照があるケースを「完全に未参照」と読み違えたトリアージが
/// 走った (Issue 2026-08-04-review-add-scope-naming)
#[test]
fn build_review_hook_json_api_add_carries_internal_ref_count() {
    let dir = tempfile::tempdir().expect("tempdir");
    let review_with_added = |added: Vec<ApiSymbol>| ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: Vec::new(),
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            type_change_evidence: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added,
            ..Default::default()
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    // 同一ファイル内に実利用参照が 2 件 → `ri: 2` を出して refs 再実行を不要にする
    let with_internal_refs = review_with_added(vec![ApiSymbol {
        inline_module: None,
        name: "TypeObservation".to_string(),
        kind: "interface".to_string(),
        file: "module.ts".to_string(),
        refs_internal: 2,
        cfg_availability: None,
        name_lookups: None,
        stale_imports: None,
    }]);
    let build = build_review_hook_json(
        &with_internal_refs,
        dir.path().to_str().expect("utf-8 path"),
        false,
    );
    let api = build.value.expect("hook JSON")["api"].clone();
    assert_eq!(
        api["add"][0]["ri"], 2,
        "同一ファイル内の実利用参照数を api.add に添えるべき: {api}"
    );

    // 完全に未参照なら `ri` は省略する (compact 規約: 0 は出さない)
    let without_internal_refs = review_with_added(vec![ApiSymbol {
        inline_module: None,
        name: "Orphan".to_string(),
        kind: "interface".to_string(),
        file: "module.ts".to_string(),
        refs_internal: 0,
        cfg_availability: None,
        name_lookups: None,
        stale_imports: None,
    }]);
    let build = build_review_hook_json(
        &without_internal_refs,
        dir.path().to_str().expect("utf-8 path"),
        false,
    );
    let api = build.value.expect("hook JSON")["api"].clone();
    assert!(
        api["add"][0].get("ri").is_none(),
        "参照 0 件なら ri を省略する (トークンを増やさない): {api}"
    );
}

/// 打ち切り (未追跡の巨大ファイル除外) は hook 出力の `trunc` に載り、blocking にはしない。
/// hook で沈黙させると「レビュー範囲が欠けたこと」に気付けず「全部見た」と読める
/// (Issue 2026-08-04-review-git-untracked-huge-file-blowup)
#[test]
fn build_review_hook_json_reports_truncations_without_blocking() {
    let dir = tempfile::tempdir().expect("tempdir");
    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        truncations: vec![
            crate::models::truncation::TruncationInfo::untracked_file_too_large(
                "generated.rs",
                "lines",
                80_000,
                5_000,
            ),
        ],
        ..Default::default()
    };

    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    let value = build.value.expect("打ち切りだけでも hook 出力を出すべき");
    assert_eq!(
        value["trunc"][0]["f"], "generated.rs",
        "除外したファイルを hook にも出すべき: {value}"
    );
    assert_eq!(
        value["trunc"][0]["r"], "untracked_file_too_large",
        "打ち切り理由を機械可読キーで出すべき: {value}"
    );
    assert!(
        !build.is_blocking,
        "打ち切りは検出ではなく解析範囲の申告なので Stop hook を止めない"
    );

    // 打ち切りが無ければ `trunc` キー自体を出さない (compact 規約)。
    let clean = ReviewResult::default();
    let build = build_review_hook_json(&clean, dir.path().to_str().expect("utf-8 path"), false);
    assert!(
        build.value.is_none(),
        "検出も打ち切りも無ければ hook は無出力"
    );
}

/// api.removed は破壊的変更の可能性があるため blocking になる
#[test]
fn build_review_hook_json_api_removed_is_blocking() {
    let dir = tempfile::tempdir().expect("tempdir");

    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: Vec::new(),
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: vec![ApiSymbol {
                inline_module: None,
                name: "foo".to_string(),
                kind: "function".to_string(),
                file: "a.rs".to_string(),
                refs_internal: 0,
                cfg_availability: None,
                name_lookups: None,
                stale_imports: None,
            }],
            modified: Vec::new(),
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    assert!(build.value.is_some(), "api.rm は hook JSON に出すべき");
    assert!(build.is_blocking, "api.rm は blocking にすべき");
}

/// api.modified は破壊的変更の可能性があるため blocking になる
#[test]
fn build_review_hook_json_api_modified_is_blocking() {
    let dir = tempfile::tempdir().expect("tempdir");

    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: Vec::new(),
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: vec![ApiSymbolChange {
                change_evidence: None,
                inline_module: None,
                unverified: None,
                name: "foo".to_string(),
                kind: "function".to_string(),
                file: "a.rs".to_string(),
                old_signature: Some("fn foo()".to_string()),
                new_signature: Some("fn foo(x: u32)".to_string()),
                reference_evidence: None,
                no_resolved_internal_callers: false,
                contract_change: None,
            }],
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    let hook_json = build.value.expect("api.mod は hook JSON に出すべき");
    assert!(build.is_blocking, "api.mod は blocking にすべき");
    assert!(
        hook_json["api"]["mod"][0].get("no_callers").is_none(),
        "呼び出し参照ありなら no_callers は省略される: {hook_json}"
    );
}

/// 型契約変更として分類された api.mod には hook 出力にも `contract` を添える。
/// `ApiSymbolChange` に足しただけでは hook 専用 DTO には載らないため、実出力で検証する
/// (Issue 2026-08-18-python-typeddict-contract-change-classification)。
#[test]
fn build_review_hook_json_api_modified_carries_contract_change() {
    let dir = tempfile::tempdir().expect("tempdir");

    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: Vec::new(),
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: vec![ApiSymbolChange {
                change_evidence: None,
                inline_module: None,
                unverified: None,
                name: "Payload".to_string(),
                kind: "class".to_string(),
                file: "models.py".to_string(),
                old_signature: Some("class Payload(TypedDict, total=False):".to_string()),
                new_signature: Some("class Payload(TypedDict):".to_string()),
                reference_evidence: None,
                no_resolved_internal_callers: false,
                contract_change: Some(crate::models::review::ApiContractChange {
                    kind: crate::models::review::ApiContractChangeKind::TypedDictTotalFalseRemoved,
                    breaks: crate::models::review::ApiContractSide::Producer,
                }),
            }],
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    let hook_json = build.value.expect("api.mod は hook JSON に出すべき");
    assert!(
        build.is_blocking,
        "分類しても blocking は変えない: {hook_json}"
    );
    assert_eq!(
        hook_json["api"]["mod"][0]["contract"]["kind"], "typed_dict_total_false_removed",
        "{hook_json}"
    );
    assert_eq!(
        hook_json["api"]["mod"][0]["contract"]["breaks"], "producer",
        "{hook_json}"
    );
}

/// 解決できた呼び出し参照が 0 件の api.mod には `no_callers` を添える。
/// 分類 (`api.mod`) も blocking も変えず、トリアージ用の情報だけ足す
/// (Issue 2026-08-05-api-mod-callers-updated-indirectly のパターン B)。
#[test]
fn build_review_hook_json_api_modified_without_callers_is_flagged_but_still_blocking() {
    let dir = tempfile::tempdir().expect("tempdir");

    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: Vec::new(),
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: vec![ApiSymbolChange {
                change_evidence: None,
                inline_module: None,
                unverified: None,
                name: "foo".to_string(),
                kind: "function".to_string(),
                file: "a.rs".to_string(),
                old_signature: Some("fn foo()".to_string()),
                new_signature: Some("fn foo(x: u32)".to_string()),
                reference_evidence: None,
                no_resolved_internal_callers: true,
                contract_change: None,
            }],
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    let hook_json = build.value.expect("api.mod は hook JSON に出すべき");
    assert_eq!(
        hook_json["api"]["mod"][0]["no_callers"],
        serde_json::json!(true),
        "呼び出し参照 0 件は no_callers で示す: {hook_json}"
    );
    assert!(
        build.is_blocking,
        "呼び出し参照 0 件でも api.mod は blocking のまま (外部利用・動的呼び出しと区別できない)"
    );
}

/// `rm_dead` (削除前参照ゼロの dead symbol 削除) は破壊的変更ではないため、
/// 単独では Stop hook を blocking しない (informational)。moon-star-link 報告
/// (2026-06-13) の「rm_dead が hook failure の原因」は誤診断で、実際の blocking は
/// 同時に出ていた api.mod (Kotlin body-only 誤検出) が原因だった。rm_dead が
/// 非 blocking である契約を回帰テストで固定する。
#[test]
fn build_review_hook_json_removed_dead_only_is_not_blocking() {
    let dir = tempfile::tempdir().expect("tempdir");
    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: Vec::new(),
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: Vec::new(),
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: vec![
                ApiSymbol {
                    inline_module: None,
                    name: "MapZoomUtils".to_string(),
                    kind: "object".to_string(),
                    file: "MapZoomUtils.kt".to_string(),
                    refs_internal: 0,
                    cfg_availability: None,
                    name_lookups: None,
                    stale_imports: None,
                },
                ApiSymbol {
                    inline_module: None,
                    name: "MapZoomUtils.zoomForBounds".to_string(),
                    kind: "function".to_string(),
                    file: "MapZoomUtils.kt".to_string(),
                    refs_internal: 0,
                    cfg_availability: None,
                    name_lookups: None,
                    stale_imports: None,
                },
            ],
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    assert!(
        build.value.is_some(),
        "rm_dead は informational として hook JSON に出すべき"
    );
    assert!(
        !build.is_blocking,
        "rm_dead 単独は blocking にすべきでない (informational)"
    );
}

#[test]
fn build_review_hook_json_const_value_only_is_informational() {
    let dir = tempfile::tempdir().expect("tempdir");
    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: Vec::new(),
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: Vec::new(),
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: vec![ApiSymbolChange {
                change_evidence: None,
                inline_module: None,
                unverified: None,
                name: "ENEMY_SPEED".to_string(),
                kind: "constant".to_string(),
                file: "src/constants.rs".to_string(),
                old_signature: Some("pub const ENEMY_SPEED: f32".to_string()),
                new_signature: Some("pub const ENEMY_SPEED: f32".to_string()),
                reference_evidence: None,
                no_resolved_internal_callers: false,
                contract_change: None,
            }],
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };
    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    assert!(
        build.value.is_some(),
        "const_value 変更は informational として hook JSON に出すべき"
    );
    assert!(
        !build.is_blocking,
        "const_value のみの変更はデフォルトで blocking にしないべき"
    );
}

#[test]
fn build_review_hook_json_const_value_is_blocking_under_strict() {
    let dir = tempfile::tempdir().expect("tempdir");
    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: Vec::new(),
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: Vec::new(),
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: vec![ApiSymbolChange {
                change_evidence: None,
                inline_module: None,
                unverified: None,
                name: "ENEMY_SPEED".to_string(),
                kind: "constant".to_string(),
                file: "src/constants.rs".to_string(),
                old_signature: Some("pub const ENEMY_SPEED: f32".to_string()),
                new_signature: Some("pub const ENEMY_SPEED: f32".to_string()),
                reference_evidence: None,
                no_resolved_internal_callers: false,
                contract_change: None,
            }],
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };
    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), true);
    assert!(
        build.is_blocking,
        "--strict-public-const-values 指定時は const_value を blocking に昇格すべき"
    );
}

#[test]
fn build_review_hook_json_uses_changed_symbols_in_summary() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src_dir = dir.path().join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");
    fs::write(src_dir.join("lib.rs"), "pub fn compute() {}\n").expect("write changed file");
    fs::write(src_dir.join("main.rs"), "fn main() { compute(); }\n").expect("write caller");

    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: vec![crate::models::impact::FileImpact {
                path: "src/lib.rs".to_string(),
                hunks: Vec::new(),
                affected_symbols: vec![crate::models::impact::AffectedSymbol {
                    qualified_name: None,
                    change_evidence: None,
                    name: "compute".to_string(),
                    kind: "function".to_string(),
                    change_type: "modified".to_string(),
                }],
                signature_changes: Vec::new(),
                impacted_callers: vec![crate::models::impact::ImpactedCaller {
                    path: "src/main.rs".to_string(),
                    name: "main".to_string(),
                    line: 1,
                    // caller.symbols は「この caller が参照している、変更ファイル内の
                    // シンボル名」(pass3.rs::build_file_impact の構築意図)。
                    // 呼び出し元関数の名前は ImpactedCaller.name 側に入る。
                    symbols: vec!["compute".to_string()],
                    confidence: None,
                    removed_symbols: Vec::new(),
                    stale_symbols: Vec::new(),
                }],
                low_confidence_callers: Vec::new(),
                informational_callers: Vec::new(),
            }],
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: Vec::new(),
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    let hook_json = build.value.expect("hook json should be generated");
    assert!(build.is_blocking, "impacts があれば blocking にすべき");
    let impacts = hook_json["impacts"]
        .as_array()
        .expect("impacts should be an array");
    assert_eq!(impacts.len(), 1);
    assert_eq!(impacts[0]["src"], "src/lib.rs");
    assert_eq!(impacts[0]["syms"], serde_json::json!(["compute"]));
    assert_eq!(impacts[0]["refs"][0]["s"], serde_json::json!(["compute"]));
}

/// hook の `syms` には cross-file caller を発生させた causal symbol だけを残し、
/// 非 export const や本体未変更の export を除外する (Issue 2026-05-14
/// private-const-and-unchanged-export-noise)。
#[test]
fn build_review_hook_json_filters_non_causal_affected_symbols_from_syms() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src_dir = dir.path().join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");
    fs::write(src_dir.join("a.rs"), "pub fn foo() {}\n").expect("write changed file");
    fs::write(src_dir.join("b.rs"), "fn caller() { foo(); }\n").expect("write caller");

    // affected_symbols は変更ファイル内で hunk と overlap した全シンボル。
    // PRIVATE_CONST と unchanged_export は cross-file 検索で is_symbol_exported に
    // 弾かれて caller.symbols には含まれないため、hook の syms にも出てはならない。
    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: vec![crate::models::impact::FileImpact {
                path: "src/a.rs".to_string(),
                hunks: Vec::new(),
                affected_symbols: vec![
                    crate::models::impact::AffectedSymbol {
                        qualified_name: None,
                        change_evidence: None,
                        name: "foo".to_string(),
                        kind: "function".to_string(),
                        change_type: "modified".to_string(),
                    },
                    crate::models::impact::AffectedSymbol {
                        qualified_name: None,
                        change_evidence: None,
                        name: "PRIVATE_CONST".to_string(),
                        kind: "constant".to_string(),
                        change_type: "modified".to_string(),
                    },
                    crate::models::impact::AffectedSymbol {
                        qualified_name: None,
                        change_evidence: None,
                        name: "unchanged_export".to_string(),
                        kind: "function".to_string(),
                        change_type: "modified".to_string(),
                    },
                ],
                signature_changes: Vec::new(),
                impacted_callers: vec![crate::models::impact::ImpactedCaller {
                    path: "src/b.rs".to_string(),
                    name: "caller".to_string(),
                    line: 1,
                    symbols: vec!["foo".to_string()],
                    confidence: None,
                    removed_symbols: Vec::new(),
                    stale_symbols: Vec::new(),
                }],
                low_confidence_callers: Vec::new(),
                informational_callers: Vec::new(),
            }],
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: Vec::new(),
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    let hook_json = build.value.expect("hook json should be generated");
    assert!(build.is_blocking, "未解決 impact があれば blocking");
    let impacts = hook_json["impacts"]
        .as_array()
        .expect("impacts should be an array");
    assert_eq!(impacts.len(), 1);
    assert_eq!(
        impacts[0]["syms"],
        serde_json::json!(["foo"]),
        "syms は cross-file caller を発生させた causal symbol だけになるべき (PRIVATE_CONST と unchanged_export は除外)"
    );
    // refs[].s は元々 caller.symbols そのまま (causal の絞り込みは不要)
    assert_eq!(impacts[0]["refs"][0]["s"], serde_json::json!(["foo"]));
}

/// 新規追加 (`change_type=added`) シンボルへの caller のみがある場合、
/// hook blocking には含めない。同コミットで新規シンボルと新規参照が
/// セットで導入されるのは自然な依存関係で、breaking change ではない
/// (Issue 2026-05-27-added-symbol-initial-reference)。
#[test]
fn build_review_hook_json_added_only_caller_is_not_blocking() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src_dir = dir.path().join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");
    fs::write(src_dir.join("constants.rs"), "pub const FOO: u32 = 1;\n").unwrap();
    fs::write(
        src_dir.join("user.rs"),
        "use crate::constants::FOO; fn x() { let _ = FOO; }\n",
    )
    .unwrap();

    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: vec![crate::models::impact::FileImpact {
                path: "src/constants.rs".to_string(),
                hunks: Vec::new(),
                affected_symbols: vec![crate::models::impact::AffectedSymbol {
                    qualified_name: None,
                    change_evidence: None,
                    name: "FOO".to_string(),
                    kind: "constant".to_string(),
                    change_type: "added".to_string(),
                }],
                signature_changes: Vec::new(),
                impacted_callers: vec![crate::models::impact::ImpactedCaller {
                    path: "src/user.rs".to_string(),
                    name: "x".to_string(),
                    line: 1,
                    symbols: vec!["FOO".to_string()],
                    confidence: None,
                    removed_symbols: Vec::new(),
                    stale_symbols: Vec::new(),
                }],
                low_confidence_callers: Vec::new(),
                informational_callers: Vec::new(),
            }],
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: Vec::new(),
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().unwrap(), false);
    // 新規追加シンボルへの caller のみ → impacts は空 (blocking 対象外)
    assert!(
        build.value.is_none() || {
            let v = build.value.as_ref().unwrap();
            v.get("impacts")
                .and_then(|i| i.as_array())
                .is_none_or(|a| a.is_empty())
        },
        "added シンボルのみへの caller は hook impacts から除外されるべき: {:?}",
        build.value
    );
    assert!(
        !build.is_blocking,
        "added のみの場合は Stop hook を止めないべき"
    );
}

/// 同 caller が added と modified の両方を参照している場合、modified だけを
/// causal symbol として残し blocking する。
#[test]
fn build_review_hook_json_mixed_added_and_modified_keeps_only_modified() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src_dir = dir.path().join("src");
    fs::create_dir_all(&src_dir).expect("create src dir");
    fs::write(
        src_dir.join("a.rs"),
        "pub fn modified_fn() {}\npub const NEW_CONST: u32 = 1;\n",
    )
    .unwrap();
    fs::write(
            src_dir.join("b.rs"),
            "use crate::a::{modified_fn, NEW_CONST}; fn caller() { modified_fn(); let _ = NEW_CONST; }\n",
        )
        .unwrap();

    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: vec![crate::models::impact::FileImpact {
                path: "src/a.rs".to_string(),
                hunks: Vec::new(),
                affected_symbols: vec![
                    crate::models::impact::AffectedSymbol {
                        qualified_name: None,
                        change_evidence: None,
                        name: "modified_fn".to_string(),
                        kind: "function".to_string(),
                        change_type: "modified".to_string(),
                    },
                    crate::models::impact::AffectedSymbol {
                        qualified_name: None,
                        change_evidence: None,
                        name: "NEW_CONST".to_string(),
                        kind: "constant".to_string(),
                        change_type: "added".to_string(),
                    },
                    // 別 owner の同名追加が後続しても、先の modified を失わない。
                    crate::models::impact::AffectedSymbol {
                        qualified_name: None,
                        change_evidence: None,
                        name: "modified_fn".to_string(),
                        kind: "function".to_string(),
                        change_type: "added".to_string(),
                    },
                ],
                signature_changes: Vec::new(),
                impacted_callers: vec![crate::models::impact::ImpactedCaller {
                    path: "src/b.rs".to_string(),
                    name: "caller".to_string(),
                    line: 1,
                    symbols: vec!["modified_fn".to_string(), "NEW_CONST".to_string()],
                    confidence: None,
                    removed_symbols: Vec::new(),
                    stale_symbols: Vec::new(),
                }],
                low_confidence_callers: Vec::new(),
                informational_callers: Vec::new(),
            }],
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: Vec::new(),
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().unwrap(), false);
    let hook_json = build.value.expect("hook json should be generated");
    assert!(build.is_blocking, "modified を含むため blocking");
    let impacts = hook_json["impacts"].as_array().expect("impacts array");
    assert_eq!(impacts.len(), 1);
    // syms / refs[].s には modified_fn のみが残り、NEW_CONST (added) は落ちる
    assert_eq!(
        impacts[0]["syms"],
        serde_json::json!(["modified_fn"]),
        "added 由来の NEW_CONST は syms から除外され modified_fn のみ残るべき"
    );
    assert_eq!(
        impacts[0]["refs"][0]["s"],
        serde_json::json!(["modified_fn"]),
        "refs[].s も modified_fn のみに絞られるべき"
    );
}

/// フィールド単位の contract 変更も hook 出力に載り、blocking であること。
///
/// 疑似シンボル (`Class.field`, kind=`field`) は既存の api.mod と同じ枠に載せる。
/// 新しいトップレベルキーを足すと既存 consumer の JSON パースを壊すため
/// (Issue 2026-08-19-python-typeddict-field-requiredness-detection)。
#[test]
fn build_review_hook_json_api_modified_carries_field_contract_change() {
    let dir = tempfile::tempdir().expect("tempdir");

    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: Vec::new(),
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: vec![
                ApiSymbolChange {
                    change_evidence: None, inline_module: None,
                    unverified: None,
                    name: "Payload.y".to_string(),
                    kind: "field".to_string(),
                    file: "models.py".to_string(),
                    old_signature: Some("optional str".to_string()),
                    new_signature: Some("required str".to_string()),
                    reference_evidence: None,
                    no_resolved_internal_callers: false,
                    contract_change: Some(crate::models::review::ApiContractChange {
                        kind: crate::models::review::ApiContractChangeKind::TypedDictFieldBecameRequired,
                        breaks: crate::models::review::ApiContractSide::Producer,
                    }),
                },
                ApiSymbolChange {
                    change_evidence: None, inline_module: None,
                    unverified: None,
                    name: "Mode".to_string(),
                    kind: "type".to_string(),
                    file: "models.py".to_string(),
                    old_signature: Some("Literal['read', 'write']".to_string()),
                    new_signature: Some("Literal['read']".to_string()),
                    reference_evidence: None,
                    no_resolved_internal_callers: false,
                    contract_change: Some(crate::models::review::ApiContractChange {
                        kind: crate::models::review::ApiContractChangeKind::LiteralValuesNarrowed,
                        breaks: crate::models::review::ApiContractSide::Producer,
                    }),
                },
            ],
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };

    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    let hook_json = build
        .value
        .expect("フィールド契約変更も hook JSON に出すべき");
    assert!(
        build.is_blocking,
        "キーの必須化は破壊的変更なので blocking: {hook_json}"
    );
    assert_eq!(hook_json["api"]["mod"][0]["n"], "Payload.y", "{hook_json}");
    assert_eq!(
        hook_json["api"]["mod"][0]["contract"]["kind"], "typed_dict_field_became_required",
        "{hook_json}"
    );
    assert_eq!(
        hook_json["api"]["mod"][0]["contract"]["breaks"], "producer",
        "{hook_json}"
    );
    assert_eq!(hook_json["api"]["mod"][1]["n"], "Mode", "{hook_json}");
    assert_eq!(
        hook_json["api"]["mod"][1]["contract"]["kind"], "literal_values_narrowed",
        "{hook_json}"
    );
    assert_eq!(
        hook_json["api"]["mod"][1]["contract"]["breaks"], "producer",
        "{hook_json}"
    );
}

/// `review --hook` の「diff 内で解決済み」判定も `impact --hook` と同じ (`DiffCallerResolution`)。
/// 影響分析の結果に現れない diff 内ファイル (トップレベルの呼び出しだけを更新したスクリプト) は、
/// 呼び出し行そのものが変更されていれば解決済み、そうでなければ未解決のまま blocking。
#[test]
fn build_review_hook_json_resolves_updated_call_line_in_diff_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let dir_str = dir.path().to_str().expect("utf-8 path");
    fs::write(
        dir.path().join("util.py"),
        "def helper(a, b):\n    return a\n",
    )
    .expect("util");
    fs::write(
        dir.path().join("script.py"),
        "from util import helper\n\nprint(helper(1, 2))\n",
    )
    .expect("script");
    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        impact: crate::models::impact::ContextResult {
            changes: vec![crate::models::impact::FileImpact {
                path: "util.py".to_string(),
                hunks: Vec::new(),
                affected_symbols: vec![crate::models::impact::AffectedSymbol {
                    qualified_name: None,
                    change_evidence: None,
                    name: "helper".to_string(),
                    kind: "function".to_string(),
                    change_type: "modified".to_string(),
                }],
                signature_changes: Vec::new(),
                impacted_callers: vec![crate::models::impact::ImpactedCaller {
                    path: "script.py".to_string(),
                    name: "<module>".to_string(),
                    line: 2,
                    symbols: vec!["helper".to_string()],
                    confidence: None,
                    removed_symbols: Vec::new(),
                    stale_symbols: Vec::new(),
                }],
                low_confidence_callers: Vec::new(),
                informational_callers: Vec::new(),
            }],
            ..Default::default()
        },
        missing_cochanges: Vec::new(),
        cochange_diagnostics: Default::default(),
        api_changes: ApiChanges {
            implementations: Vec::new(),
            type_change_evidence: Vec::new(),
            added_reference_summary: Vec::new(),
            type_dependency_symbols: Default::default(),
            unresolved_modified_callers: vec![],
            unchanged_static_consts: Vec::new(),
            type_annotation_changes: Vec::new(),
            unchanged_type_annotations: Vec::new(),
            uncertain_removals: Vec::new(),
            removed_unresolved: Vec::new(),
            parse_truncations: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            modified: Vec::new(),
            moved: Vec::new(),
            property_to_field: Vec::new(),
            removed_dead: Vec::new(),
            modified_closed_in_diff: Vec::new(),
            callback_body_changes: Vec::new(),
            const_value_changes: Vec::new(),
            import_rebindings: Vec::new(),
            compatible_modified: Vec::new(),
        },
        dead_symbols: Vec::new(),
        external_entry_symbols: Vec::new(),
        unverified_symbols: Vec::new(),
        test_only_symbols: Vec::new(),
        skipped: None,
        truncations: Vec::new(),
    };
    let util_diff = "--- a/util.py\n+++ b/util.py\n@@ -1,2 +1,2 @@\n-def helper(a):\n+def helper(a, b):\n     return a\n";
    let build_for = |diff: &str| {
        let diff_files = crate::engine::diff::parse_unified_diff(diff);
        build_review_hook_json_for_diff(&result, dir_str, false, false, diff, &diff_files)
    };

    let updated_call = format!(
        "{util_diff}--- a/script.py\n+++ b/script.py\n@@ -1,3 +1,3 @@\n from util import helper\n \n-print(helper(1))\n+print(helper(1, 2))\n"
    );
    let build = build_for(&updated_call);
    assert!(
        !build.is_blocking,
        "更新済みの呼び出し行は解決済み: {:?}",
        build.value
    );

    // 対照: 同じファイルが diff に含まれても、呼び出し行が変わっていなければ blocking。
    let other_line_only = format!(
        "{util_diff}--- a/script.py\n+++ b/script.py\n@@ -1,3 +1,3 @@\n-import util\n+from util import helper\n \n print(helper(1, 2))\n"
    );
    let build = build_for(&other_line_only);
    let hook_json = build.value.expect("blocking な impacts を出すべき");
    assert!(build.is_blocking, "{hook_json}");
    assert_eq!(
        hook_json["impacts"][0]["refs"][0]["p"], "script.py",
        "{hook_json}"
    );
}
#[test]
fn build_review_hook_json_blocking_categories_match_filtered_output_and_exit() {
    use crate::models::impact::{AffectedSymbol, FileImpact, ImpactedCaller};
    use crate::models::review::DeadSymbol;
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("changed.ts"),
        "export function changed() {}\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("caller.ts"),
        "import { changed } from './changed';\nchanged();\n",
    )
    .unwrap();
    let symbol = || ApiSymbol {
        inline_module: None,
        name: "item".into(),
        kind: "function".into(),
        file: "changed.ts".into(),
        refs_internal: 0,
        cfg_availability: None,
        name_lookups: None,
        stale_imports: None,
    };
    let change = || ApiSymbolChange {
        change_evidence: None,
        inline_module: None,
        unverified: None,
        name: "item".into(),
        kind: "function".into(),
        file: "changed.ts".into(),
        old_signature: None,
        new_signature: None,
        reference_evidence: None,
        no_resolved_internal_callers: false,
        contract_change: None,
    };
    // 全組み合わせで既存の終了判定を固定する。影響の added と値変更の非 strict は
    // 出力に存在しても blocking の根拠にならない、という対照を同時に検査する。
    let mut category_mismatches = Vec::new();
    for mask in 0u8..64 {
        let mut result = ReviewResult::default();
        if mask & 32 != 0 {
            result.api_changes.added.push(symbol());
            result.api_changes.removed_dead.push(symbol());
            result.missing_cochanges.push(MissingCochange {
                file: "historical.ts".into(),
                expected_with: "changed.ts".into(),
                confidence: 0.9,
                co_changes: 9,
                denominator: Some(10),
                evidence: None,
                interpretation: crate::models::cochange::CoChangeInterpretation::HISTORY_ONLY,
                ranking_score: None,
            });
            result.truncations.push(
                crate::models::truncation::TruncationInfo::untracked_file_too_large(
                    "large.ts", "lines", 80_000, 5_000,
                ),
            );
        }
        result.impact.changes.push(FileImpact {
            path: "changed.ts".into(),
            hunks: vec![],
            affected_symbols: vec![AffectedSymbol {
                qualified_name: None,
                change_evidence: None,
                name: "changed".into(),
                kind: "function".into(),
                change_type: if mask & 1 != 0 { "modified" } else { "added" }.into(),
            }],
            signature_changes: vec![],
            impacted_callers: vec![ImpactedCaller {
                path: "caller.ts".into(),
                name: "changed".into(),
                line: 1,
                symbols: vec!["changed".into()],
                confidence: None,
                removed_symbols: Vec::new(),
                stale_symbols: Vec::new(),
            }],
            low_confidence_callers: vec![],
            informational_callers: vec![],
        });
        if mask & 2 != 0 {
            result.api_changes.removed.push(symbol());
        }
        if mask & 4 != 0 {
            result.api_changes.modified.push(change());
        }
        if mask & 8 != 0 {
            result.api_changes.const_value_changes.push(change());
        }
        if mask & 16 != 0 {
            result.dead_symbols.push(DeadSymbol {
                reference_evidence: None,
                name: "unused".into(),
                kind: "function".into(),
                file: "unused.ts".into(),
                line: Some(0),
            });
        }
        for strict in [false, true] {
            let build = build_review_hook_json(&result, dir.path().to_str().unwrap(), strict);
            let expected_exit = mask & 23 != 0 || (strict && mask & 8 != 0);
            assert_eq!(
                build.is_blocking, expected_exit,
                "mask={mask}, strict={strict}"
            );
            assert_eq!(
                build.value.is_some(),
                mask != 0,
                "mask={mask}, strict={strict}"
            );
            if mask == 0 {
                continue;
            }
            let value = build.value.unwrap();
            let expected: Vec<_> = [
                (1, "impacts"),
                (2, "api.rm"),
                (4, "api.mod"),
                (8, "api.const_value"),
                (16, "dead"),
            ]
            .into_iter()
            .filter(|(bit, _)| mask & bit != 0 && (*bit != 8 || strict))
            .map(|(_, category)| category)
            .collect();
            if value["blocking_categories"] != serde_json::json!(expected) {
                category_mismatches.push((
                    mask,
                    strict,
                    value["blocking_categories"].clone(),
                    expected,
                ));
            }
            for category in value["blocking_categories"].as_array().unwrap() {
                let mut bucket = &value;
                for key in category.as_str().unwrap().split('.') {
                    bucket = &bucket[key];
                }
                assert!(
                    !bucket.as_array().unwrap().is_empty(),
                    "停止理由に対応する実際の出力が必要: {value}"
                );
            }
            if mask & 32 != 0 {
                assert!(value["api"].get("add").is_some() && value["api"].get("rm_dead").is_some());
                assert!(value.get("trunc").is_some() && value.get("cochange").is_some());
            }
        }
    }
    let empty = build_review_hook_json(
        &ReviewResult::default(),
        dir.path().to_str().unwrap(),
        false,
    );
    assert!(empty.value.is_none() && !empty.is_blocking);
    assert!(
        category_mismatches.is_empty(),
        "終了判定を全組み合わせで確認した後の出力不一致: {category_mismatches:?}"
    );
}

/// 集約された未解析ソースの根拠は、message を読まずに hook から判断できる。
#[test]
fn build_review_hook_json_preserves_unanalyzable_source_detail() {
    use crate::models::truncation::TruncationInfo;
    let dir = tempfile::tempdir().unwrap();
    let mut result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        truncations: vec![
            TruncationInfo::unanalyzable_source("vue", 12, &["a.vue".into(), "b.vue".into()]),
            TruncationInfo::unanalyzable_source("svelte", 2, &[]),
            TruncationInfo::untracked_file_too_large("large.ts", "lines", 6000, 5000),
            TruncationInfo::untracked_diff_size_limit(
                "rs".into(),
                9,
                vec!["late.rs".into()],
                101,
                100,
            ),
        ],
        ..Default::default()
    };
    for blocking in [false, true] {
        if blocking {
            result.api_changes.removed.push(ApiSymbol {
                inline_module: None,
                name: "Removed".into(),
                kind: "class".into(),
                file: "api.ts".into(),
                refs_internal: 0,
                cfg_availability: None,
                name_lookups: None,
                stale_imports: None,
            });
        }
        let build = build_review_hook_json(&result, dir.path().to_str().unwrap(), false);
        assert_eq!(build.is_blocking, blocking);
        let value = build.value.unwrap();
        assert_eq!(
            value["blocking_categories"],
            if blocking {
                serde_json::json!(["api.rm"])
            } else {
                serde_json::json!([])
            }
        );
        assert_eq!(
            value["trunc"][0],
            serde_json::json!({"r":"unanalyzable_source", "d":{"x":"vue", "n":12, "e":["a.vue","b.vue"]}})
        );
        assert_eq!(
            value["trunc"][1],
            serde_json::json!({"r":"unanalyzable_source", "d":{"x":"svelte", "n":2}})
        );
        assert_eq!(
            value["trunc"][2],
            serde_json::json!({"f":"large.ts", "r":"untracked_file_too_large"})
        );
        assert_eq!(
            value["trunc"][3],
            serde_json::json!({"r":"untracked_diff_size_limit", "d":{"x":"rs", "n":9, "e":["late.rs"]}})
        );
    }
}

#[test]
fn build_review_hook_json_cochange_interpretation_is_unassessed_for_both_evidence_kinds() {
    let dir = tempfile::tempdir().unwrap();
    for evidence in [
        None,
        Some(crate::models::cochange::CoChangeEvidence::History),
    ] {
        let item = MissingCochange {
            file: "docs/detail.md".into(),
            expected_with: "docs/spec.md".into(),
            confidence: 1.0,
            co_changes: 5,
            denominator: Some(5),
            evidence,
            interpretation: crate::models::cochange::CoChangeInterpretation::HISTORY_ONLY,
            ranking_score: Some(6.0 / 14.0),
        };
        let full = serde_json::to_value(&item).unwrap();
        let expected = serde_json::json!({"relation":"historical_cochange", "actionability":"history_only", "resolution":"not_assessed"});
        assert_eq!(full["interpretation"], expected);
        assert_eq!(full["ranking_score"], serde_json::json!(6.0 / 14.0));
        let result = ReviewResult {
            rename_candidates: Vec::new(),
            rename_candidate_diagnostics: Vec::new(),
            missing_cochanges: vec![item],
            ..Default::default()
        };
        let build = build_review_hook_json(&result, dir.path().to_str().unwrap(), false);
        let compact = build.value.unwrap();
        assert_eq!(compact["cochange"][0]["i"], expected);
        assert_eq!(compact["cochange"][0]["s"], full["ranking_score"]);
        assert_eq!(compact["blocking_categories"], serde_json::json!([]));
        assert!(!build.is_blocking);
    }
}

#[test]
fn build_review_hook_json_cochange_omits_non_finite_ranking_without_losing_candidates() {
    let dir = tempfile::tempdir().unwrap();
    for ranking_score in [
        None,
        Some(f64::NAN),
        Some(f64::INFINITY),
        Some(f64::NEG_INFINITY),
    ] {
        let item = MissingCochange {
            file: "detail.md".into(),
            expected_with: "spec.md".into(),
            confidence: 0.9,
            co_changes: 9,
            denominator: None,
            evidence: None,
            interpretation: crate::models::cochange::CoChangeInterpretation::HISTORY_ONLY,
            ranking_score,
        };
        let full = serde_json::to_value(&item).unwrap();
        assert!(
            full.get("ranking_score").is_none()
                && full.get("denominator").is_none()
                && full.get("evidence").is_none()
        );
        assert_eq!(full["confidence"], 0.9);
        let build = build_review_hook_json(
            &ReviewResult {
                rename_candidates: Vec::new(),
                rename_candidate_diagnostics: Vec::new(),
                missing_cochanges: vec![item],
                ..Default::default()
            },
            dir.path().to_str().unwrap(),
            false,
        );
        assert!(!build.is_blocking);
        let value = build.value.unwrap();
        let compact = &value["cochange"][0];
        assert!(compact.get("s").is_none() && compact.get("d").is_none());
        assert_eq!(compact["e"], "blame");
        assert_eq!(compact["c"], 90);
        assert_eq!(compact["i"], full["interpretation"]);
    }
}
#[test]
fn build_review_hook_json_diff_base_mismatch_blocks_without_symbols() {
    let dir = tempfile::tempdir().expect("tempdir");
    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        truncations: vec![crate::models::truncation::TruncationInfo::new(
            Some("src/old.rs".to_string()),
            crate::models::truncation::TruncationReason::DiffBaseMismatch,
            "old source unavailable".to_string(),
        )],
        ..Default::default()
    };
    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    assert!(build.is_blocking, "missing old source must block hook");
    let value = build.value.expect("hook JSON");
    assert_eq!(value["trunc"][0]["r"], "diff_base_mismatch");
    assert_eq!(value["blocking_categories"][0], "api.diff_base_mismatch");
}

/// 有る設定の一部から消えた Rust の項目 (Issue #291) は、hook の rm / rm_dead に旧新の条件を添える。
#[test]
fn build_review_hook_json_reports_cfg_availability() {
    use crate::models::review::CfgAvailability;
    let dir = tempfile::tempdir().expect("tempdir");
    let availability = CfgAvailability {
        old: vec![vec![]],
        new: vec![vec!["cfg(feature = \"x\")".to_owned()]],
    };
    let symbol = |name: &str| ApiSymbol {
        inline_module: None,
        name: name.to_owned(),
        kind: "function".to_owned(),
        file: "src/lib.rs".to_owned(),
        refs_internal: 0,
        cfg_availability: Some(availability.clone()),
        name_lookups: None,
        stale_imports: None,
    };
    let mut result = ReviewResult::default();
    result.api_changes.removed.push(symbol("live"));
    result.api_changes.removed_dead.push(symbol("dead"));
    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    let value = build.value.expect("hook output");
    let expected = serde_json::json!({"old": [[]], "new": [["cfg(feature = \"x\")"]]});
    assert_eq!(value["api"]["rm"][0]["cfg"], expected, "{value}");
    assert_eq!(value["api"]["rm_dead"][0]["cfg"], expected, "{value}");
    assert!(build.is_blocking, "参照の残る rm は blocking");
}

/// 文字列で名前を引く式の位置 (Issue #826) は、hook の rm にも通常の JSON・TOON と同じ形で添える。
/// 位置の無い関数には欄を出さず、TOON でも `null` で埋めない。
#[test]
fn build_review_hook_json_reports_name_lookups() {
    use crate::models::review::{NameLookupKind, NameLookupSite, NameLookups};
    use crate::output::{JsonStyle, OutputFormat, OutputOptions, serialize_document};
    let site = |line, kind| NameLookupSite {
        file: "gauges.py".to_owned(),
        line,
        kind,
    };
    let symbol = |name: &str, name_lookups| ApiSymbol {
        inline_module: None,
        name: name.to_owned(),
        kind: "function".to_owned(),
        file: "ledger.py".to_owned(),
        refs_internal: 0,
        cfg_availability: None,
        name_lookups,
        stale_imports: None,
    };
    let lookups = NameLookups {
        observed: 7,
        complete: false,
        omitted: 5,
        sites: vec![
            site(8, NameLookupKind::Literal),
            site(4, NameLookupKind::Dynamic),
        ],
    };
    let mut result = ReviewResult::default();
    result.api_changes.removed = vec![symbol("settle", Some(lookups)), symbol("opening", None)];

    let expected = serde_json::json!({
        "observed": 7,
        "complete": false,
        "omitted": 5,
        "sites": [
            {"file": "gauges.py", "line": 8, "kind": "literal"},
            {"file": "gauges.py", "line": 4, "kind": "dynamic"},
        ],
    });
    let build = build_review_hook_json(&result, ".", false);
    assert!(build.is_blocking);
    let value = build.value.expect("hook output");
    assert_eq!(
        value["api"]["rm"],
        serde_json::json!([
            {"f": "ledger.py", "n": "settle", "name_lookups": expected},
            {"f": "ledger.py", "n": "opening"},
        ])
    );
    let removed = serde_json::to_value(&result.api_changes.removed).unwrap();
    assert_eq!(removed[0]["name_lookups"], expected);
    assert!(removed[1].get("name_lookups").is_none());
    let toon = serialize_document(
        &result.api_changes,
        OutputOptions::new(OutputFormat::Toon, JsonStyle::Compact),
    )
    .unwrap();
    assert!(
        toon.contains("sites[2]{file,line,kind}:") && toon.contains("gauges.py,8,literal"),
        "{toon}"
    );
    assert!(!toon.contains("null"), "{toon}");
}

/// Rust の束縛の変化を名指し得るファイルを探し切れなかった申告は、公開シグネチャの変化を見逃し得る
/// ので blocking (Issue #300)。
#[test]
fn build_review_hook_json_blocks_incomplete_rust_dependents() {
    let dir = tempfile::tempdir().expect("tempdir");
    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        truncations: vec![crate::models::truncation::TruncationInfo::new(
            Some("src/lib.rs".to_string()),
            crate::models::truncation::TruncationReason::RustDependentsIncomplete,
            "Rust sources that may name the changed bindings of this crate were not all compared"
                .to_string(),
        )],
        ..Default::default()
    };
    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    let value = build.value.expect("申告を hook に出すべき");
    assert_eq!(
        value["trunc"][0]["r"], "rust_dependents_incomplete",
        "{value}"
    );
    assert_eq!(
        value["blocking_categories"],
        serde_json::json!(["api.rust_dependents_incomplete"]),
        "{value}"
    );
    assert!(build.is_blocking, "探し切れなければ hook を止める: {value}");
}

/// module の宣言の条件が変わった Rust の module の公開の項目を探し切れなかった申告は、項目が消える
/// 設定を見逃し得るので blocking (Issue #305)。
#[test]
fn build_review_hook_json_blocks_incomplete_rust_module_availability() {
    let dir = tempfile::tempdir().expect("tempdir");
    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        truncations: vec![crate::models::truncation::TruncationInfo::new(
            Some("src/lib.rs".to_string()),
            crate::models::truncation::TruncationReason::RustModuleAvailabilityIncomplete,
            "public items of Rust modules whose declarations changed conditions were not all compared"
                .to_string(),
        )],
        ..Default::default()
    };
    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    let value = build.value.expect("申告を hook に出すべき");
    assert_eq!(
        value["trunc"][0]["r"], "rust_module_availability_incomplete",
        "{value}"
    );
    assert_eq!(
        value["blocking_categories"],
        serde_json::json!(["api.rust_module_availability_incomplete"]),
        "{value}"
    );
    assert!(build.is_blocking, "探し切れなければ hook を止める: {value}");
}

/// 変わった `use` が再公開する名前を探し切れなかった申告は、再公開した名前の削除を見逃し得るので
/// blocking (Issue #306・#318)。
#[test]
fn build_review_hook_json_blocks_incomplete_rust_reexports() {
    let dir = tempfile::tempdir().expect("tempdir");
    let result = ReviewResult {
        rename_candidates: Vec::new(),
        rename_candidate_diagnostics: Vec::new(),
        truncations: vec![crate::models::truncation::TruncationInfo::new(
            Some("src/lib.rs".to_string()),
            crate::models::truncation::TruncationReason::RustReexportsIncomplete,
            "names re-exported by changed Rust `use` declarations were not all compared"
                .to_string(),
        )],
        ..Default::default()
    };
    let build = build_review_hook_json(&result, dir.path().to_str().expect("utf-8 path"), false);
    let value = build.value.expect("申告を hook に出すべき");
    assert_eq!(
        value["trunc"][0]["r"], "rust_reexports_incomplete",
        "{value}"
    );
    assert_eq!(
        value["blocking_categories"],
        serde_json::json!(["api.rust_reexports_incomplete"]),
        "{value}"
    );
    assert!(build.is_blocking, "探し切れなければ hook を止める: {value}");
}

/// 打ち切りの理由ごとの `trunc[].r` の文字列と、hook を止める理由を固定する (Stop hook の JSON 契約)。
/// 期待値はモデルの serde から作らず、文字列で書く。
#[test]
fn hook_truncation_reasons_have_fixed_keys_and_stop_categories() {
    use crate::models::truncation::{TruncationInfo, TruncationReason};
    let reasons = [
        (TruncationReason::DiffBaseMismatch, "diff_base_mismatch"),
        (TruncationReason::ParseErrorRegion, "parse_error_region"),
        (
            TruncationReason::UntrackedFileTooLarge,
            "untracked_file_too_large",
        ),
        (TruncationReason::UnanalyzableSource, "unanalyzable_source"),
        (
            TruncationReason::StagedSnapshotUnavailable,
            "staged_snapshot_unavailable",
        ),
        (
            TruncationReason::SourceAnalysisFailed,
            "source_analysis_failed",
        ),
        (
            TruncationReason::ImpactScanIncomplete,
            "impact_scan_incomplete",
        ),
        (
            TruncationReason::TsExtensionProofUnavailable,
            "ts_extension_proof_unavailable",
        ),
        (
            TruncationReason::GeneratedDetectionUnavailable,
            "generated_detection_unavailable",
        ),
        (
            TruncationReason::TsStripInternalUnavailable,
            "ts_strip_internal_unavailable",
        ),
        (
            TruncationReason::RustDependentsIncomplete,
            "rust_dependents_incomplete",
        ),
        (
            TruncationReason::RustModuleAvailabilityIncomplete,
            "rust_module_availability_incomplete",
        ),
        (
            TruncationReason::RustReexportsIncomplete,
            "rust_reexports_incomplete",
        ),
        (
            TruncationReason::UntrackedDiffSizeLimit,
            "untracked_diff_size_limit",
        ),
    ];
    let stopping = [
        ("diff_base_mismatch", "api.diff_base_mismatch"),
        (
            "rust_dependents_incomplete",
            "api.rust_dependents_incomplete",
        ),
        (
            "rust_module_availability_incomplete",
            "api.rust_module_availability_incomplete",
        ),
        ("rust_reexports_incomplete", "api.rust_reexports_incomplete"),
        ("impact_scan_incomplete", "impacts.incomplete"),
    ];
    for (reason, key) in reasons {
        let result = ReviewResult {
            truncations: vec![TruncationInfo::new(
                Some("a.rs".into()),
                reason,
                "msg".into(),
            )],
            ..Default::default()
        };
        let build = build_review_hook_json(&result, ".", false);
        let value = build.value.expect("打ち切りは hook でも申告する");
        assert_eq!(
            value["trunc"],
            serde_json::json!([{"f": "a.rs", "r": key}]),
            "{key}"
        );
        let expected: Vec<&str> = stopping
            .iter()
            .filter(|(stopping_key, _)| *stopping_key == key)
            .map(|(_, category)| *category)
            .collect();
        assert_eq!(
            value["blocking_categories"],
            serde_json::json!(expected),
            "{key}"
        );
        assert_eq!(build.is_blocking, !expected.is_empty(), "{key}");
    }

    // 全理由を逆順に 2 件ずつ並べても、停止カテゴリは enum の順に重複なく並び、`trunc` は入力の順を保つ。
    let all = ReviewResult {
        truncations: reasons
            .iter()
            .rev()
            .flat_map(|(reason, _)| {
                [
                    TruncationInfo::new(None, *reason, "m".into()),
                    TruncationInfo::new(None, *reason, "m".into()),
                ]
            })
            .collect(),
        ..Default::default()
    };
    let value = build_review_hook_json(&all, ".", false)
        .value
        .expect("打ち切りは hook でも申告する");
    assert_eq!(
        value["blocking_categories"],
        serde_json::json!([
            "api.diff_base_mismatch",
            "api.rust_dependents_incomplete",
            "api.rust_module_availability_incomplete",
            "api.rust_reexports_incomplete",
            "impacts.incomplete"
        ])
    );
    let keys: Vec<&str> = value["trunc"]
        .as_array()
        .expect("trunc は配列")
        .iter()
        .map(|entry| {
            // パスの無い打ち切りでは `f` を省く。
            assert!(entry.get("f").is_none(), "{entry}");
            entry["r"].as_str().expect("r は文字列")
        })
        .collect();
    let expected_keys: Vec<&str> = reasons
        .iter()
        .rev()
        .flat_map(|(_, key)| [*key, *key])
        .collect();
    assert_eq!(keys, expected_keys);
}
