//! コンストラクターの引数を変えたクラスの、生成の呼び出しの集約。

use tree_sitter::Node;

use super::{CallerRoute, ImpactCollector, confidence_filter_disabled};
use crate::engine::calls::EnclosingCallers;
use crate::engine::impact::constructors::{CallerFile, js::Modules};
use crate::engine::impact::stale_calls::RejectedCall;
use crate::engine::impact::test_context::is_in_test_context;
use crate::language::LangId;
use crate::models::location::{Point, Range};

impl ImpactCollector<'_> {
    /// 引数の合わなくなった生成の呼び出しを、変更したクラスの影響に加える (Java は `java_constructors`)。
    pub(super) fn collect_constructor_calls(
        &mut self,
        root: Node<'_>,
        source: &[u8],
        lang: LangId,
    ) {
        let constructors = self.constructors;
        // クラスの名前が現れないファイルは、構文木をたどらない。
        let is_mentioned = |name| {
            self.changed_names
                .get(name)
                .is_some_and(|&symbol| self.ref_hit[symbol])
        };
        if constructors.is_empty() || !constructors.names_in(lang).any(is_mentioned) {
            return;
        }
        let file = CallerFile {
            root,
            source,
            lang,
            path: self.path_str,
        };
        let mut modules = Modules {
            dir: self.dir,
            barrels: self.import_modules,
            facts: &mut *self.import_facts_cache,
        };
        let sites = constructors.sites(&file, &mut modules);
        if sites.is_empty() {
            return;
        }
        let callers = EnclosingCallers::collect(root, source, lang);
        for site in sites {
            let change = constructors.change(site.change);
            if self.is_hidden(&self.file_contexts[change.context], change.name()) {
                continue;
            }
            let point = Point {
                line: site.row,
                column: site.column,
            };
            let range = Range {
                start: point,
                end: point,
            };
            if is_in_test_context(root, source, &range, lang, self.path_str) {
                continue;
            }
            let caller = callers.at(site.row, site.column).map_or(u32::MAX, |name| {
                self.pool
                    .lock()
                    .expect("string pool mutex poisoned")
                    .intern(name)
            });
            let route = if site.is_unproven && !confidence_filter_disabled() {
                CallerRoute::Low
            } else {
                CallerRoute::Normal
            };
            if let Some(operation) = site.rejected
                && !site.is_unproven
            {
                self.rejected_calls.push(RejectedCall {
                    operation,
                    context: change.context,
                    path: self.path_str.to_owned(),
                    name: change.symbol.clone(),
                    at: tree_sitter::Point::new(site.row, site.column),
                    bytes: site.bytes,
                    rows: site.row..=site.end_row,
                });
            }
            self.record_caller(
                self.changed_names[&change.symbol] as u32,
                site.row,
                caller,
                change.context,
                route,
            );
        }
    }
}
