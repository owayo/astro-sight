//! 解析済みの参照に出力上限を適用する時間を測る。入力の生成・複製と最終出力の検証は計測外。

use std::time::{Duration, Instant};

use astro_sight::models::reference::{RefKind, RefsResult, SymbolReference};
use astro_sight::models::result_summary::ResultLimits;
use astro_sight::output::limit::{apply_refs_batch_limits_json, apply_refs_limits_json};

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> anyhow::Result<()> {
    let count_only = ResultLimits {
        token_budget: None,
        ..ResultLimits::DEFAULT
    };
    for (case, groups, per_group, limits, iterations) in [
        ("single", 1, 40_000, ResultLimits::DEFAULT, 20),
        ("batch", 4, 10_000, ResultLimits::DEFAULT, 20),
        ("count_only", 1, 40_000, count_only, 20),
        ("small", 1, 8, ResultLimits::DEFAULT, 2_000),
        ("empty_batch", 4, 0, ResultLimits::DEFAULT, 2_000),
    ] {
        let input: Vec<_> = (0..groups)
            .map(|group| RefsResult {
                symbol: format!("symbol_{group}"),
                references: (0..per_group)
                    .map(|i| SymbolReference {
                        path: format!("src/file{:03}.rs", i % 128),
                        line: i,
                        column: 0,
                        context: Some(format!("symbol_{group}();")),
                        kind: Some(RefKind::Reference),
                        confidence: None,
                    })
                    .collect(),
                skipped: None,
                truncations: Vec::new(),
                result_summary: None,
                failed_files: 0,
            })
            .collect();
        let mut elapsed = Duration::ZERO;
        for iteration in 1..=iterations {
            let mut results = input.clone();
            let start = Instant::now();
            if let [single] = results.as_mut_slice() {
                apply_refs_limits_json(single, limits)?;
            } else {
                apply_refs_batch_limits_json(&mut results, limits)?;
            }
            elapsed += start.elapsed();
            if iteration == iterations {
                println!(
                    "{}",
                    serde_json::json!({
                        "case": case, "iterations": iterations,
                        "ms": elapsed.as_secs_f64() * 1_000.0, "result": results,
                    })
                );
            }
        }
    }
    Ok(())
}
