//! 削除候補の最終分類。参照 0 件の removed_dead 振り分けと、外部 import / bash / Python 固有の帰属判定を担う。

use super::*;
use crate::models::review::{
    UnresolvedApiRemoval, UnresolvedRemovalConfidence, UnresolvedRemovalReason,
};

/// `removed` 候補のうち、HEAD ツリーで repo 内参照 0 件のものを `removed_dead` に
/// 振り分ける。残りは `removed` (破壊的削除) として返す。
/// 参照が 0 件であれば同一 diff 内で全 caller が追随済みと判断し、`api.rm` から除外する。
///
/// 実装上の配慮:
/// - **qualname → bare name**: `Container.method` 形式は refs 検索の identifier
///   マッチでは常に 0 件になるため、`bare_name` で正規化して検索する
/// - **batch refs**: 候補ごとに `find_references` を呼ぶと「候補数 × リポ全体走査」と
///   なる。`find_references_batch` で 1 回の AC + ディレクトリ走査に集約
/// - **同名複数定義の保守扱い**: 削除後の HEAD で同名 def が 2 件以上残っていれば
///   「部分削除」「同名複数 export」など破壊的削除の可能性があるため、保守的に
///   `removed` に残す (false negative より false positive を優先)
/// - **検索失敗時の保守扱い**: batch refs が `Err` を返した場合、すべて `removed`
///   に残す (false negative 防止)
/// - **対応付け不能な削除は区分を揃える**: `ambiguous_relation_keys`
///   (`reconcile_with_moves` が「追加側に同一キーがあるのに move 認定できなかった」と
///   判定したキー) の候補は、1 件でも `removed` (blocking) に落ちたらグループ全体を
///   `removed` へ揃える。降格判定 (`proves_survivor_origin`) は候補ごとの `old_path` /
///   言語 / kind に依存するため、N→1 集約で同質な削除が並んでいても片方だけ
///   `removed_dead` へ落ちうる — 実測では `pkg/alpha.py` と `pkg/beta.py` の同名クラスを
///   集約し HEAD に `alpha.Store()` だけが残るケースで、Python 属性帰属が alpha 側を
///   blocking、beta 側を informational に振り分けた。集約の非対称を解消するという本 Issue の
///   目的がここで破れるため、保守側 (blocking) で揃える
///   (Issue 2026-08-21-api-consolidation-many-to-one-move)。
///
///   **一律 blocking 固定にはしない**。グループ全員が「残存参照ゼロ」で一致した場合まで
///   blocking に上げると、重複解消リファクタのたびに Stop hook が止まる。その一致は
///   通常の削除と同じ per-candidate 判定が全員について出した結論なので、揃っている限り
///   従来どおり informational を尊重する (元 Issue のトリアージも「移設でも旧パスからは
///   import できなくなる」を**情報提供**と結論している)。揃わないときだけ保守側へ倒す
pub(crate) fn partition_removed_dead_candidates(
    dir: &str,
    base_blobs: &crate::commands::git_input::GitBlobBatch,
    rust_packages: &super::removed_cargo::RemovedRustPackages<'_>,
    candidates: Vec<ApiSymbolCandidate>,
    python: super::python_removed_references::PythonRemovals,
    ambiguous_relation_keys: &HashSet<ApiRelationKey>,
    notices: &mut Vec<crate::models::truncation::TruncationInfo>,
) -> (
    Vec<ApiSymbolCandidate>,
    Vec<ApiSymbolCandidate>,
    Vec<UnresolvedApiRemoval>,
    super::python_removed_references::RemovedNameLookups,
) {
    if candidates.is_empty() && python.renames.is_empty() {
        return Default::default();
    }
    let gitlinks = current_gitlinks(dir).unwrap_or_default();
    let (mut removed_kept, mut removed_dead, removed_unresolved) = partition_identifier_references(
        dir,
        base_blobs,
        rust_packages,
        candidates,
        ambiguous_relation_keys,
        &gitlinks,
    );
    let name_lookups = super::python_removed_references::retain_referenced(
        dir,
        &gitlinks,
        &mut removed_kept,
        &mut removed_dead,
        python,
        notices,
    );

    // 対応付け不能な削除グループの区分が割れたときだけ、保守側に揃える。
    if !ambiguous_relation_keys.is_empty() {
        let split_keys: HashSet<ApiRelationKey> = removed_kept
            .iter()
            .map(api_relation_key)
            .filter(|key| ambiguous_relation_keys.contains(key))
            .collect();
        if !split_keys.is_empty() {
            let (promote, stay): (Vec<ApiSymbolCandidate>, Vec<ApiSymbolCandidate>) = removed_dead
                .into_iter()
                .partition(|c| split_keys.contains(&api_relation_key(c)));
            removed_dead = stay;
            removed_kept.extend(promote);
        }
    }
    (removed_kept, removed_dead, removed_unresolved, name_lookups)
}

fn partition_identifier_references(
    dir: &str,
    base_blobs: &crate::commands::git_input::GitBlobBatch,
    rust_packages: &super::removed_cargo::RemovedRustPackages<'_>,
    candidates: Vec<ApiSymbolCandidate>,
    ambiguous_relation_keys: &HashSet<ApiRelationKey>,
    gitlinks: &[std::path::PathBuf],
) -> (
    Vec<ApiSymbolCandidate>,
    Vec<ApiSymbolCandidate>,
    Vec<UnresolvedApiRemoval>,
) {
    use crate::models::reference::RefKind;
    use std::collections::HashMap;

    if candidates.is_empty() {
        return (Vec::new(), Vec::new(), Vec::new());
    }

    // 候補から bare name を重複排除して集める
    let mut unique_bare: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for c in &candidates {
        let bare = bare_name(&c.name).to_string();
        if seen.insert(bare.clone()) {
            unique_bare.push(bare);
        }
        // 注釈の型から member を帰属させる前に、削除 owner の継承・別名化も
        // 確認する。既存 batch に加え、候補ごとの再走査を避ける。
        if super::removed_attribution::path_lang(&c.file) == Some(crate::language::LangId::Python)
            && let Some((owner, member)) = c.name.split_once('.')
            && !member.contains('.')
            && seen.insert(owner.to_owned())
        {
            unique_bare.push(owner.to_owned());
        }
    }

    let service = AppService::new();
    let mut batch_result = match service.find_symbol_references_batch(&unique_bare, dir, None) {
        Ok(r) => r,
        Err(_) => {
            // 検索失敗時は保守的にすべて removed に残す
            return (candidates, Vec::new(), Vec::new());
        }
    };
    let input_complete = batch_result.iter().all(|result| result.input_is_complete());

    // Initialized submodules belong to another repository. Keep refs occurrence
    // output unchanged; omit those files only from this repository's API proof.
    if !gitlinks.is_empty() {
        for result in &mut batch_result {
            result.references.retain(|reference| {
                !gitlinks
                    .iter()
                    .any(|path| std::path::Path::new(&reference.path).starts_with(path))
            });
        }
    }

    let member_names: HashSet<String> = candidates
        .iter()
        .filter(|c| {
            matches!(c.kind.as_str(), "method" | "function")
                && super::removed_attribution::path_lang(&c.file).is_some_and(|lang| {
                    super::removed_attribution::is_js_ts_family(lang)
                        || ((lang == crate::language::LangId::Rust
                            || (lang == crate::language::LangId::Java && input_complete))
                            && c.name.contains('.'))
                })
        })
        .map(|c| bare_name(&c.name).to_string())
        .collect();
    // (path, symbol) -> ファイル解析結果 (外部 import 事実 + 参照帰属の素材)
    let mut facts_cache: HashMap<(String, String), RefAttributionFacts> = HashMap::new();
    // import 先のモジュールが公開名をどう export しているかの判定 (候補ファイルごとに 1 回) と、
    // 相対でない指定子の解決 (tsconfig / jsconfig の別名と package.json の依存)。外部パッケージ
    // (例: tailwindcss の `Config` 型) から import した同名の束縛は、削除したローカルのシンボルとは
    // 別物なので参照に数えない。依存の名前でも paths / baseUrl でローカルへ差し替わり得るので、
    // 名前だけで外部とはしない。
    let mut export_cache = super::js_ref_sites::JsExportOriginCache::new(
        candidates
            .iter()
            .map(|candidate| candidate.file.clone())
            .collect(),
    );
    let mut python_members = super::python_member_origin::PythonMemberOrigins::default();
    let mut private_owners = super::python_private_owner::PrivateOwnerRemovals::default();
    let mut old_rust_functions: HashMap<String, Option<super::rust_ref_sites::ModuleFunctions>> =
        HashMap::new();
    let mut old_rust_members: HashMap<String, Option<super::removed_rust_members::RemovedOwners>> =
        HashMap::new();
    // 削除前の Python のファイルごとの、decorator の付いた関数の名前 (構文エラーなら None)。
    let mut python_decorated: HashMap<String, Option<HashSet<String>>> = HashMap::new();
    let mut rust_paths = super::removed_rust_paths::RustPathResolver::new(dir);
    let python_old_paths: HashSet<String> = candidates
        .iter()
        .filter(|candidate| candidate.file.ends_with(".py"))
        .map(|candidate| candidate.file.clone())
        .collect();

    // Pass 1: bare_name ごとの残存定義ファイル集合。参照帰属の照合先になる。
    let mut definition_paths: HashMap<String, HashSet<String>> = HashMap::new();
    for r in &batch_result {
        let entry = definition_paths.entry(r.symbol.clone()).or_default();
        for x in &r.references {
            if x.kind == Some(RefKind::Definition) {
                entry.insert(x.path.clone());
            }
        }
    }

    // Pass 2: bare_name -> (def_count, 参照ごとの帰属分類)
    let mut counts: HashMap<String, (usize, Vec<RefAttribution>)> = HashMap::new();
    let mut definition_attributions: HashMap<String, Vec<RefAttribution>> = HashMap::new();
    for r in &batch_result {
        let residual_defs = definition_paths.get(&r.symbol).cloned().unwrap_or_default();
        let mut def_count = 0usize;
        let mut attributions: Vec<RefAttribution> = Vec::new();
        for x in &r.references {
            let key = (x.path.clone(), r.symbol.clone());
            let facts = facts_cache.entry(key).or_insert_with(|| {
                analyze_ref_attribution_facts(
                    dir,
                    &x.path,
                    &r.symbol,
                    member_names.contains(&r.symbol),
                    &mut export_cache,
                    &mut rust_paths,
                )
            });
            let attr = attribution_for_ref(facts, &x.path, &residual_defs, (x.line, x.column));
            if x.kind == Some(RefKind::Definition) {
                // refs は各宣言を返す。残存する定義の数には実装だけを数える。
                if facts.ts_overloads.contains(&(x.line, x.column)) {
                    continue;
                }
                def_count += 1;
                definition_attributions
                    .entry(r.symbol.clone())
                    .or_default()
                    .push(attr);
                continue;
            }
            // 外部パッケージの import の中の出現 (`import { Config as X } from "pkg"` の
            // `Config`) と、その束縛の利用 (`import { Config } from "pkg"` の後の `Config`) は
            // 別モジュールのシンボルなので数えない。判定は出現の位置ごとに行う。ファイル単位で
            // 除外すると、同じファイルの `util.format` (削除元の名前空間のメンバー) まで数えない。
            if facts.is_external_reference((x.line, x.column)) {
                continue;
            }
            attributions.push(attr);
        }
        counts.insert(r.symbol.clone(), (def_count, attributions));
    }

    let empty_attrs: (usize, Vec<RefAttribution>) = (0, Vec::new());
    let ffi_evidence = super::removed_ffi::RustForeignBindingEvidence::new(dir, base_blobs);
    // 削除前のファイルで宣言名と違う公開名 (default export / 別名 export) だった JS/TS の宣言名。
    let mut published_names: HashMap<String, Option<super::js_public_name::PublishedNames>> =
        HashMap::new();
    let mut java_cache = ApiClosureCaches::default();
    let mut removed_kept = Vec::new();
    let mut removed_dead = Vec::new();
    let mut removed_unresolved = Vec::new();
    let references_by_name: HashMap<_, _> = batch_result
        .iter()
        .map(|result| (result.symbol.as_str(), result.references.as_slice()))
        .collect();
    for c in candidates {
        let bare = bare_name(&c.name).to_string();
        if c.kind == "method"
            && super::removed_attribution::path_lang(&c.file) == Some(crate::language::LangId::Java)
        {
            if input_complete
                && references_by_name.get(bare.as_str()).is_some_and(|refs| {
                    super::ref_index::java_constructor_closed(
                        dir,
                        &bare,
                        &c.signature,
                        refs,
                        None,
                        &mut java_cache,
                    )
                })
            {
                removed_dead.push(c);
            } else {
                removed_kept.push(c);
            }
            continue;
        }
        // `export default function formatPrice` / `export { formatPrice as price }` の利用者は
        // `import fmt from` / `import { price } from` と公開名で書くので、宣言名の参照集合は
        // 利用者を表さない。参照 0 件・全参照の帰属証明のどちらも「利用者がいない」根拠に
        // ならないので、removed (blocking) に残す。
        if !c.name.contains('.')
            && published_names
                .entry(c.file.clone())
                .or_insert_with(|| {
                    let lang = super::removed_attribution::path_lang(&c.file)
                        .filter(|lang| super::removed_attribution::is_js_ts_family(*lang))?;
                    let source = base_blobs.read(&c.file);
                    Some(match source {
                        Some(source) => super::js_public_name::published_names(&[&source], lang),
                        None => super::js_public_name::PublishedNames::uncertain(),
                    })
                })
                .as_ref()
                .is_some_and(|names| names.may_differ(&bare))
        {
            removed_kept.push(c);
            continue;
        }
        let (_, attributions) = counts.get(&bare).unwrap_or(&empty_attrs);
        // 全参照が「削除ファイル c.file ではなく残存シンボル由来」と証明できた候補は、
        // 削除シンボルへの残存参照ゼロとして removed_dead (informational) に降格する。
        // 同名定義が複数残る場合 (従来は無条件 kept) も、帰属証明があれば bare name
        // カウントの誤認 (Issue 2026-07-19-bulk-subsystem-removal の shell `usage` /
        // mjs `loadEnvFiles`) を解消できる。証明できない参照が 1 件でもあれば従来どおり
        // removed (blocking) に残す (fail-closed)。
        let rust_functions = (c.kind == "function"
            && !c.name.contains('.')
            && super::removed_attribution::path_lang(&c.file)
                == Some(crate::language::LangId::Rust))
        .then(|| {
            old_rust_functions
                .entry(c.file.clone())
                .or_insert_with(|| {
                    super::rust_ref_sites::ModuleFunctions::parse(&base_blobs.read(&c.file)?)
                })
                .as_ref()
        })
        .flatten();
        let candidate_ref = RemovedCandidateRef {
            old_path: &c.file,
            name: &c.name,
            kind: &c.kind,
            rust_module_function: rust_functions
                .and_then(|functions| functions.prove(&c.name, &c.signature)),
            rust_member_owner: (matches!(c.kind.as_str(), "function" | "method")
                && c.name.contains('.')
                && super::removed_attribution::path_lang(&c.file)
                    == Some(crate::language::LangId::Rust))
            .then(|| {
                old_rust_members
                    .entry(c.file.clone())
                    .or_insert_with(|| {
                        super::removed_rust_members::RemovedOwners::parse(
                            &base_blobs.read(&c.file)?,
                        )
                    })
                    .as_ref()
                    .and_then(|owners| owners.prove(&c.name))
            })
            .flatten(),
            python_undecorated: c.kind == "function"
                && !c.name.contains('.')
                && super::removed_attribution::path_lang(&c.file)
                    == Some(crate::language::LangId::Python)
                && python_decorated
                    .entry(c.file.clone())
                    .or_insert_with(|| {
                        super::removed_scope::python_decorated_functions(&base_blobs.read(&c.file)?)
                    })
                    .as_ref()
                    .is_some_and(|names| !names.contains(c.name.as_str())),
        };
        if input_complete
            && private_owners.proves_closed_removal(
                dir,
                base_blobs,
                &candidate_ref,
                &python_old_paths,
            )
        {
            removed_dead.push(c);
            continue;
        }
        if input_complete
            && references_by_name
                .get(bare.as_str())
                .is_some_and(|references| {
                    python_members.proves_unrelated_fields(
                        dir,
                        base_blobs,
                        &candidate_ref,
                        references,
                        c.name
                            .split_once('.')
                            .and_then(|(owner, _)| references_by_name.get(owner))
                            .copied()
                            .unwrap_or_default(),
                    )
                })
        {
            removed_dead.push(c);
            continue;
        }
        // 対応付けが曖昧な move は、この低確信度の分類に含めない。
        if input_complete
            && !ambiguous_relation_keys.contains(&api_relation_key(&c))
            && let Some(evidence) = references_by_name
                .get(bare.as_str())
                .and_then(|references| {
                    python_members.unresolved_type_demands(
                        dir,
                        base_blobs,
                        &candidate_ref,
                        references,
                        c.name
                            .split_once('.')
                            .and_then(|(owner, _)| references_by_name.get(owner))
                            .copied()
                            .unwrap_or_default(),
                    )
                })
        {
            removed_unresolved.push(UnresolvedApiRemoval {
                symbol: c.into_api_symbol(),
                reason: UnresolvedRemovalReason::UnresolvedReceiverTypeDemand,
                confidence: UnresolvedRemovalConfidence::Low,
                references: evidence.references,
                field_owners: evidence.field_owners,
            });
            continue;
        }
        let references: Vec<&RefAttribution> = attributions.iter().collect();
        let definitions: Vec<&RefAttribution> = definition_attributions
            .get(&bare)
            .into_iter()
            .flatten()
            .collect();
        // Rust の削除を Swift / JS / TS が同名で参照している場合だけ、旧ツリーの FFI・
        // バインディング生成の痕跡を調べる (言語表だけでは束縛の可否が決まらない)。
        let needs_foreign_evidence = c.file.ends_with(".rs")
            && references.iter().chain(&definitions).any(|a| {
                a.ref_lang
                    .is_some_and(super::removed_ffi::ForeignBindability::is_evidence_consumer)
            });
        let foreign_bindable = if needs_foreign_evidence {
            ffi_evidence.may_bind(&c.file)
        } else {
            super::removed_ffi::ForeignBindability::ANY
        };
        let mut dead = has_no_live_reference(
            &references,
            &definitions,
            &candidate_ref,
            foreign_bindable,
            needs_foreign_evidence,
        );
        // 削除元の package に Cargo の依存で届かない Rust の出現を除き、残りで判定し直す
        // (Issue #111)。FFI として公開した関数と属性の付いた関数は、Cargo の依存の外から
        // 使われうるので対象にしない。
        if !dead
            && rust_functions
                .is_some_and(|functions| functions.proves_package_local(&c.name, &c.signature))
        {
            let rust = |a: &RefAttribution| a.ref_lang == Some(crate::language::LangId::Rust);
            let live_references: Vec<&RefAttribution> = references
                .iter()
                .copied()
                .filter(|a| {
                    !(rust(a)
                        && rust_packages.excludes_reference(
                            &a.ref_path,
                            &c.file,
                            a.rust_binds_in_file,
                        ))
                })
                .collect();
            let live_definitions: Vec<&RefAttribution> = definitions
                .iter()
                .copied()
                .filter(|a| !(rust(a) && rust_packages.excludes_definition(&a.ref_path, &c.file)))
                .collect();
            dead = (live_references.len() < references.len()
                || live_definitions.len() < definitions.len())
                && has_no_live_reference(
                    &live_references,
                    &live_definitions,
                    &candidate_ref,
                    foreign_bindable,
                    needs_foreign_evidence,
                );
        }
        // 別の型の同じ名前のメソッドと、残したオーバーロードの呼び出しだけなら、消したメソッドは使われていない。
        let is_method = matches!(c.kind.as_str(), "function" | "method") && c.name.contains('.');
        let is_go_function = c.kind == "function" && c.file.ends_with(".go");
        if !dead && input_complete && (is_method || is_go_function) {
            let references = references_by_name.get(bare.as_str());
            dead = references.is_some_and(|references| {
                super::ref_index::has_no_removed_uses(
                    dir,
                    base_blobs,
                    (&c.file, &c.name),
                    references,
                    &mut java_cache,
                )
                .is_some()
            });
        }
        if dead {
            removed_dead.push(c);
        } else {
            removed_kept.push(c);
        }
    }

    // 第 2 パス: `Owner.member` 形式の removed 候補は、同一 file の型 owner が新ツリーから
    // 完全に消滅している (定義 0 件 かつ 参照 0 件) 場合に限り member も追従して removed_dead
    // へ移す。owner 型がリポジトリ内のどこにも存在しない以上、その owner を import / 生成して
    // member へ到達する静的経路も存在しない。member の bare name カウントだけでは、同一 diff
    // 内で切替先の別クラスが持つ同名メソッド (`listEvents` 等) への参照を「削除メソッドへの
    // 残存参照」と誤認し、owner は informational (rm_dead) なのに member だけ blocking (rm) に
    // 残って hook を止めていた (Issue 2026-07-15-ts-add-refactor-delete-chain-api-rm-fp)。
    //
    // 条件は「owner が removed_dead に居る」だけでは不十分。第 1 パスは def_count <= 1 かつ
    // ref_count == 0 を removed_dead にするため、partial class / open class / extension で
    // 新ツリーに owner の別定義が 1 つ残る (def_count == 1) ケースも removed_dead に入りうる。
    // その場合 owner 型は生存しており member 削除は破壊的変更なので降格してはならない。
    // よって counts が厳密に (0, 0) の owner だけを対象にする。counts に owner が無い
    // (参照検索の欠落) 場合も fail-closed で除外する (codex レビュー指摘)。
    // owner は型 kind (class/struct/trait/interface/enum/union) に限定し、同名の削除済み関数など
    // による誤降格を防ぐ。
    let dead_type_owner_keys: HashSet<(String, String)> = removed_dead
        .iter()
        .filter(|c| {
            matches!(
                c.kind.as_str(),
                "class" | "struct" | "trait" | "interface" | "enum" | "union"
            ) && counts
                .get(bare_name(&c.name))
                .is_some_and(|(def_count, attributions)| *def_count == 0 && attributions.is_empty())
        })
        .map(|c| (c.file.clone(), c.name.clone()))
        .collect();
    if !dead_type_owner_keys.is_empty() {
        let (follow, kept): (Vec<ApiSymbolCandidate>, Vec<ApiSymbolCandidate>) =
            removed_kept.into_iter().partition(|c| {
                matches!(c.kind.as_str(), "method" | "function")
                    && c.name.rsplit_once('.').is_some_and(|(owner, _member)| {
                        dead_type_owner_keys.contains(&(c.file.clone(), owner.to_string()))
                    })
            });
        removed_kept = kept;
        removed_dead.extend(follow);
    }

    (removed_kept, removed_dead, removed_unresolved)
}

/// 削除候補と同名の参照・残存定義の帰属から、削除した宣言を指す参照が残っていないと言えるか。
fn has_no_live_reference(
    references: &[&RefAttribution],
    definitions: &[&RefAttribution],
    candidate: &RemovedCandidateRef<'_>,
    foreign_bindable: super::removed_ffi::ForeignBindability,
    needs_foreign_evidence: bool,
) -> bool {
    // 新しい位置別証明では、未知の class / method / overload 等の残存定義も
    // 無視しない。既存 JS / Bash のファイル単位証明にはこの条件を広げない。
    let definitions_proven = definitions
        .iter()
        .all(|a| proves_independent_definition_with_ffi(a, candidate, foreign_bindable));
    let uses_scope_proof = references.iter().any(|a| {
        matches!(
            &a.origin,
            RefOrigin::IndependentDefinition { .. }
                | RefOrigin::LocalValue
                | RefOrigin::RustAssociatedMember
                | RefOrigin::RustInherentMember { .. }
                | RefOrigin::JavaOwnMethod { .. }
        )
    });
    if !references.is_empty()
        && (!uses_scope_proof || definitions_proven)
        && references
            .iter()
            .all(|a| proves_survivor_origin_with_ffi(a, candidate, foreign_bindable))
    {
        return true;
    }
    // 同名定義が複数残っている → 保守的に removed に残す
    let definitions_foreign = needs_foreign_evidence
        && !foreign_bindable.swift
        && !definitions.is_empty()
        && definitions
            .iter()
            .all(|a| a.ref_lang == Some(crate::language::LangId::Swift));
    if definitions.len() > 1
        && !(definitions_proven
            && (definitions_foreign
                || definitions
                    .iter()
                    .all(|a| matches!(a.origin, RefOrigin::JavaOwnMethod { .. }))
                || (candidate.kind == "function" && !candidate.name.contains('.'))))
    {
        return false;
    }
    references.is_empty()
}

/// 現在の index が所有する gitlink。取得失敗・未マージ・上限超過なら除外しない。
pub(super) fn current_gitlinks(dir: &str) -> Option<Vec<std::path::PathBuf>> {
    use std::process::Stdio;
    let mut child = crate::git_support::git_command_for_dir(dir)
        .args(["ls-files", "--stage", "-z"])
        .current_dir(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let output = crate::commands::common::read_bytes_limited_and_drain(
        child.stdout.take()?,
        2 * 1024 * 1024,
        "API submodule metadata",
    );
    if !child.wait().ok()?.success() {
        return None;
    }
    let data = output.ok()?;
    let mut paths = Vec::new();
    for entry in data
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        let (header, path) = std::str::from_utf8(entry).ok()?.split_once('\t')?;
        let fields: Vec<_> = header.split_whitespace().collect();
        if fields.len() != 3 || fields[2] != "0" {
            return None;
        }
        if fields[0] == "160000" && std::path::Path::new(dir).join(path).join(".git").exists() {
            paths.push(std::path::PathBuf::from(path));
        }
    }
    Some(paths)
}

/// 削除された bash 関数 `name` が、変更後ツリーの bash 系ファイル内のどこからも
/// 参照されていないかを判定する。CLI スクリプトを別言語に書き換えたときに、
/// 新言語側の同名定義/参照を「別物」として扱うため bash ファイル限定で判定する。
///
/// 参照は `detect_api_changes` の Phase 0 で構築済みの `index` から引く (削除 bash ファイルの
/// 関数名は Phase 0 で検索対象に入れる)。旧実装は関数ごとに `find_references` で全リポジトリを
/// 走査しており、削除関数 600 個で Stop hook の 120 秒制限に迫っていた。
/// 未収集 / 検索失敗の name は保守的に false を返してレビュー対象として残す。
///
/// 参照ファイルが bash かは refs と同じく拡張子 → shebang の順で判定する。拡張子だけで
/// 判定すると `bin/deploy` のような拡張子なしの bash スクリプトからの呼び出しを「bash 以外の
/// 同名参照」と誤認し、使われている関数の削除を何も報告しなくなる。読めない・判定できない
/// 拡張子なしファイルは bash の参照とみなす (保守側)。
pub(crate) fn is_removed_bash_symbol_unreferenced(
    index: &ApiRefIndex,
    dir: &str,
    name: &str,
) -> bool {
    let Some(refs) = index.refs_for(name) else {
        return false;
    };
    refs.iter()
        .all(|r| !is_bash_reference_file(dir, r.path.as_str()))
}

/// 参照ファイルが bash 系か。拡張子で決まらない場合は shebang まで見る。
fn is_bash_reference_file(dir: &str, path: &str) -> bool {
    if is_bash_script_path(path) {
        return true;
    }
    let relative = std::path::Path::new(path);
    if relative.extension().is_some() {
        return false;
    }
    let full = if relative.is_absolute() {
        relative.to_path_buf()
    } else {
        std::path::Path::new(dir).join(relative)
    };
    crate::engine::refs::detect_source_lang(&full)
        .is_none_or(|lang| lang == crate::language::LangId::Bash)
}

/// 拡張子から bash 系シェルスクリプトファイル（.sh / .bash / .zsh）かを判定する。
pub(crate) fn is_bash_script_path(file_path: &str) -> bool {
    std::path::Path::new(file_path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext, "sh" | "bash" | "zsh"))
}

/// `git show <base>:<file_path>` の内容から、`export -f` 等で明示的にエクスポートされた
/// bash 関数名の集合を返す。base 側の取得に失敗した場合は空集合 (= すべて未 export 扱い)。
///
/// 関数ごとに `git show` を起動しないよう、呼び出し側はファイル単位で 1 回だけ呼ぶ。
pub(crate) fn bash_exported_functions_in_git(
    dir: &str,
    base: &str,
    file_path: &str,
) -> HashSet<String> {
    let Some(blob) = git_show_blob(dir, base, file_path) else {
        return HashSet::new();
    };
    let Ok(text) = std::str::from_utf8(&blob) else {
        return HashSet::new();
    };
    bash_exported_function_names(text)
}

/// shell ソース文字列の `export -f <name>` / `declare -fx <name>` / `declare -xf <name>`
/// による関数エクスポート宣言から、エクスポートされた関数名を集める。
///
/// 各行を `trim_start()` してから先頭一致を見るため、インデント付きの宣言にも対応する。
/// 同一行に複数名を列挙する形式 (`export -f foo bar`) もサポートする。
pub(crate) fn bash_exported_function_names(source: &str) -> HashSet<String> {
    const PREFIXES: &[&str] = &["export -f ", "declare -fx ", "declare -xf "];
    let mut names = HashSet::new();
    for line in source.lines() {
        let trimmed = line.trim_start();
        for prefix in PREFIXES {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                names.extend(rest.split_whitespace().map(str::to_string));
            }
        }
    }
    names
}

/// shell ソース文字列で関数 `name` が `export -f` 等でエクスポートされているかを判定する。
#[cfg(test)]
pub(crate) fn bash_has_export_f(source: &str, name: &str) -> bool {
    bash_exported_function_names(source).contains(name)
}

/// Python のクラス内に存在するフィールド宣言 (`name: type` 形式) を集める。
///
/// `@property def x(self) -> T` から `@dataclass` フィールド `x: T` への置き換えを検出する
/// ために使う。tree-sitter で `class_definition` を走査し、`name` フィールドが `class_name`
/// と一致するクラスの body 直下にある `name: type` 宣言の左辺 identifier を返す。
pub(crate) fn extract_python_class_fields(
    dir: &str,
    file_path: &str,
    class_name: &str,
) -> std::collections::HashSet<String> {
    let mut fields = std::collections::HashSet::new();
    let full_path = std::path::Path::new(dir).join(file_path);
    let utf8_path = match camino::Utf8Path::from_path(&full_path) {
        Some(p) => p,
        None => return fields,
    };
    let lang_id = match crate::language::LangId::from_path(utf8_path) {
        Ok(l) => l,
        Err(_) => return fields,
    };
    if lang_id != crate::language::LangId::Python {
        return fields;
    }
    let source = match parser::read_file(utf8_path) {
        Ok(s) => s,
        Err(_) => return fields,
    };
    let tree = match parser::parse_source(&source, lang_id) {
        Ok(t) => t,
        Err(_) => return fields,
    };

    walk_python_class_for_fields(tree.root_node(), &source, class_name, &mut fields);
    fields
}

pub(crate) fn walk_python_class_for_fields(
    node: tree_sitter::Node<'_>,
    source: &[u8],
    class_name: &str,
    out: &mut std::collections::HashSet<String>,
) {
    // ファイル全体を辿るので、再帰せず木の深さに依存しない前順の走査で辿る。
    let _: std::ops::ControlFlow<()> = crate::engine::tree_walk::walk_preorder(
        node,
        crate::engine::tree_walk::Children::All,
        |node, _| {
            if node.kind() == "class_definition"
                && let Some(name_node) = node.child_by_field_name("name")
                && name_node.utf8_text(source).ok() == Some(class_name)
                && let Some(body) = node.child_by_field_name("body")
            {
                collect_python_dataclass_fields(body, source, out);
            }
            std::ops::ControlFlow::Continue(crate::engine::tree_walk::Walk::Descend)
        },
    );
}

/// Python のクラス body 直下にある `name: type` 形式の宣言の左辺 identifier を集める。
///
/// tree-sitter-python では `name: type` (右辺なし) は `expression_statement > assignment`
/// に展開され、`assignment.left = identifier` / `assignment.type` が存在する。`name: type = default`
/// の形式も同じく `assignment` ノードで `right` が追加されるだけなので同じハンドラで取れる。
pub(crate) fn collect_python_dataclass_fields(
    body: tree_sitter::Node<'_>,
    source: &[u8],
    out: &mut std::collections::HashSet<String>,
) {
    let mut cursor = body.walk();
    for stmt in body.children(&mut cursor) {
        if stmt.kind() != "expression_statement" {
            continue;
        }
        let mut sub_cursor = stmt.walk();
        for sub in stmt.children(&mut sub_cursor) {
            if sub.kind() != "assignment" {
                continue;
            }
            let Some(left) = sub.child_by_field_name("left") else {
                continue;
            };
            if left.kind() != "identifier" {
                continue;
            }
            // `type` フィールドが存在するもの（typed annotation）のみ対象
            if sub.child_by_field_name("type").is_none() {
                continue;
            }
            if let Ok(name) = left.utf8_text(source) {
                out.insert(name.to_string());
            }
        }
    }
}

/// Python の `@property def member(self) -> T` を `@dataclass` フィールド `member: T` に
/// 置き換えた変更を検出する (`obj.member` の属性アクセスは壊れない)。
///
/// `qualname` は `Container.member` 形式の文字列。次をすべて満たすときだけ置き換え先
/// (`new_path`) を返す:
/// - `old_path` が Python (他言語の `Container.member` 削除を .py の偶然の一致で降格しない)
/// - base 側の `Container.member` が property (`@property` / `@cached_property`、setter 等の
///   同名定義を含む) として定義されていた。素のメソッドをフィールドに置き換えると
///   `obj.member()` が TypeError になるため
/// - 変更後の**同じファイル** (`new_path`、rename なら新しいパス) の同名クラス `Container` に
///   `member: type` の typed annotation 宣言がある。別ファイルの同名クラスへのフィールド追加は
///   置き換えの根拠にならない
///
/// base 側を読めない・解析できない場合は None (removed として扱う側に倒す)。
pub(crate) fn detect_python_property_to_field(
    dir: &str,
    base: &str,
    old_path: &str,
    new_path: &str,
    qualname: &str,
) -> Option<String> {
    if !matches!(
        crate::language::LangId::from_path(camino::Utf8Path::new(old_path)),
        Ok(crate::language::LangId::Python)
    ) {
        return None;
    }
    let (container, member) = qualname.split_once('.')?;
    if container.is_empty() || member.is_empty() {
        return None;
    }
    // qualname がさらにネストしている場合 (`A.B.member`) は保守的に対象外とする。
    if member.contains('.') {
        return None;
    }
    if !std::path::Path::new(new_path)
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("py"))
    {
        return None;
    }
    if !extract_python_class_fields(dir, new_path, container).contains(member) {
        return None;
    }
    let old_source = git_show_blob(dir, base, old_path)?;
    let old_tree = parser::parse_source(&old_source, crate::language::LangId::Python).ok()?;
    python_member_is_property(old_tree.root_node(), &old_source, qualname)
        .then(|| new_path.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 修正前の再帰と同じ形の参照実装 (浅い入力でだけ使う)。
    fn walk_python_class_for_fields_recursive(
        node: tree_sitter::Node<'_>,
        source: &[u8],
        class_name: &str,
        out: &mut std::collections::HashSet<String>,
    ) {
        if node.kind() == "class_definition"
            && let Some(name_node) = node.child_by_field_name("name")
            && name_node.utf8_text(source).ok() == Some(class_name)
            && let Some(body) = node.child_by_field_name("body")
        {
            collect_python_dataclass_fields(body, source, out);
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            walk_python_class_for_fields_recursive(child, source, class_name, out);
        }
    }

    /// 反復版が、浅い入力で再帰版と同じフィールドを集める (入れ子のクラスも含む)。
    #[test]
    fn walk_python_class_for_fields_matches_recursive_version() {
        let src = "class User:\n    name: str\n    age: int = 0\n    def f(self): pass\n\
                   class Other:\n    x: int\n\
                   def g():\n    class User:\n        inner: str\n\
                   if True:\n    class User:\n        branch: bytes\n        class User:\n            deep: int\n";
        let tree = parser::parse_source(src.as_bytes(), crate::language::LangId::Python).unwrap();
        for class_name in ["User", "Other", "Missing"] {
            let mut iterative = std::collections::HashSet::new();
            let mut recursive = std::collections::HashSet::new();
            walk_python_class_for_fields(
                tree.root_node(),
                src.as_bytes(),
                class_name,
                &mut iterative,
            );
            walk_python_class_for_fields_recursive(
                tree.root_node(),
                src.as_bytes(),
                class_name,
                &mut recursive,
            );
            assert_eq!(iterative, recursive, "{class_name}");
        }
        let mut user = std::collections::HashSet::new();
        walk_python_class_for_fields(tree.root_node(), src.as_bytes(), "User", &mut user);
        let mut user: Vec<_> = user.into_iter().collect();
        user.sort();
        assert_eq!(user, ["age", "branch", "deep", "inner", "name"]);
    }
}
