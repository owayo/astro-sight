//! lexer-only 言語 (現状 Xojo) 向けの参照検索経路。
//!
//! tree-sitter parse を持たない言語のため、手書き lexer の identifier 走査結果を
//! 定義ヘッダ行と突き合わせて Definition / Reference に分類する。

use super::RefBucket;
use super::batch::{BatchBuckets, BucketStore};
use crate::models::reference::RefKind;

use super::line_index::{LineIndex, extract_line_context_bytes_indexed};

/// lexer-only ファイル向けの参照検索。
///
/// identifier トークン位置を列挙し、定義ヘッダ行 (Class/Sub/Function 等) と
/// 一致するものを Definition、それ以外を Reference として返す。
pub(crate) fn find_refs_via_lexer(
    symbol_name: &str,
    source: &[u8],
    path: &camino::Utf8Path,
    lexer_lang: crate::language::LexerLang,
    limit: Option<usize>,
) -> RefBucket {
    use crate::engine::lexer;

    // profile はシンボル毎に不変なのでループ外で 1 度だけ引く (batch 版と同形)。
    let profile = lexer::profile_for(lexer_lang);
    // 定義ヘッダ位置 (行番号) のセット。lexer profile 経由で抽出。
    let def_lines: std::collections::HashSet<usize> = lexer::extract_symbols(source, lexer_lang)
        .iter()
        .filter(|s| {
            // 大小無視で名前一致するもののみ抽出 (Xojo は case-insensitive)。
            if profile.case_insensitive {
                s.name.eq_ignore_ascii_case(symbol_name)
            } else {
                s.name == symbol_name
            }
        })
        .map(|s| s.range.start.line)
        .collect();

    let names = vec![symbol_name.to_string()];
    let bucket = lexer::find_identifier_refs(source, &names, lexer_lang);
    let matches = bucket
        .into_iter()
        .next()
        .map(|(_, v)| v)
        .unwrap_or_default();

    // 同一 source 内で M 件の line context を取り出すため、改行 index を 1 度だけ構築する。
    let line_index = LineIndex::new(source);
    // lexer 経路は 0-indexed line で統一済み (tree-sitter::Point と同じ)。
    let mut result = RefBucket::new(limit);
    for m in matches {
        let kind = if def_lines.contains(&m.line) {
            RefKind::Definition
        } else {
            RefKind::Reference
        };
        result.push(path.as_str(), m.line, m.column, kind, || {
            extract_line_context_bytes_indexed(source, &line_index, m.line)
        });
    }
    result
}

/// lexer 専用の入力では、参照がある名前の件数だけを元の添字で返す。
pub(crate) fn count_refs_in_file_via_lexer(
    symbol_names: &[String],
    present_indices: &std::collections::HashSet<usize>,
    source: &[u8],
    lexer_lang: crate::language::LexerLang,
) -> std::collections::HashMap<usize, super::NameCount> {
    // AC で hit した names だけを lexer 走査対象に絞る。
    let active_indices: Vec<usize> = present_indices.iter().copied().collect();
    let active_names: Vec<String> = active_indices
        .iter()
        .map(|&i| symbol_names[i].clone())
        .collect();

    let partial =
        crate::engine::lexer::count_non_definition_refs(source, &active_names, lexer_lang);

    active_indices
        .into_iter()
        .zip(partial)
        .filter(|(_, count)| *count != 0)
        .map(|(ix, production)| {
            (
                ix,
                super::NameCount {
                    production,
                    ..Default::default()
                },
            )
        })
        .collect()
}

/// batch 経路向け lexer fallback。複数 symbol の参照を一度の走査で集める。
pub(super) fn find_refs_batch_via_lexer(
    symbol_names: &[String],
    present_indices: &std::collections::HashSet<usize>,
    source: &[u8],
    path: &camino::Utf8Path,
    lexer_lang: crate::language::LexerLang,
    limit: Option<usize>,
) -> BatchBuckets {
    use crate::engine::lexer;

    let mut result = BatchBuckets::new(symbol_names.len(), present_indices.len(), limit);

    // AC で存在を確認できた names のみ走査する (CI 言語でも safe: AC は ASCII CI 構築済)。
    let active_indices: Vec<usize> = present_indices.iter().copied().collect();
    if active_indices.is_empty() {
        return result;
    }

    let active_names: Vec<String> = active_indices
        .iter()
        .map(|&i| symbol_names[i].clone())
        .collect();

    // 定義ヘッダ行を 1 回だけ抽出してキャッシュする (case_insensitive 正規化キー → 行集合)。
    let profile = lexer::profile_for(lexer_lang);
    let normalize = |s: &str| -> String {
        if profile.case_insensitive {
            s.to_ascii_lowercase()
        } else {
            s.to_string()
        }
    };
    let mut def_lines: std::collections::HashMap<String, std::collections::HashSet<usize>> =
        std::collections::HashMap::new();
    for sym in lexer::extract_symbols(source, lexer_lang) {
        def_lines
            .entry(normalize(&sym.name))
            .or_default()
            .insert(sym.range.start.line);
    }

    // 同一 source 内で M 件の line context を取り出すため、改行 index を 1 度だけ構築する。
    let line_index = LineIndex::new(source);
    let bucket = lexer::find_identifier_refs(source, &active_names, lexer_lang);
    for (i, (name, matches)) in active_indices.iter().zip(bucket).enumerate() {
        let normalized = normalize(&active_names[i]);
        let def_set = def_lines.get(&normalized).cloned().unwrap_or_default();
        for m in matches.1 {
            let kind = if def_set.contains(&m.line) {
                RefKind::Definition
            } else {
                RefKind::Reference
            };
            result
                .bucket(*name)
                .push(path.as_str(), m.line, m.column, kind, || {
                    extract_line_context_bytes_indexed(source, &line_index, m.line)
                });
        }
    }

    result
}
