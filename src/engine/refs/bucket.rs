//! 参照の表示候補と、その後ろに確定した出現の分布。

use crate::models::reference::{RefKind, SymbolReference};
use crate::models::result_summary::{RollupCounts, RollupRecord};

/// 同じ行は安定ソートでウォーカーの出現順を保つ。
fn key(kind: Option<RefKind>, path: &str, line: usize) -> (bool, &str, usize) {
    (kind != Some(RefKind::Definition), path, line)
}

fn sort(references: &mut [SymbolReference]) {
    references.sort_by(|a, b| key(a.kind, &a.path, a.line).cmp(&key(b.kind, &b.path, b.line)));
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RefBucket {
    limit: Option<usize>,
    pub(crate) references: Vec<SymbolReference>,
    pub(crate) omitted: Option<Box<RollupCounts>>,
}

impl RefBucket {
    pub(super) fn new(limit: Option<usize>) -> Self {
        Self {
            limit,
            ..Default::default()
        }
    }

    /// 名前間の表示枠がまだ決まらないため、各名前で上限まで残す。
    pub(super) fn push(
        &mut self,
        path: &str,
        line: usize,
        column: usize,
        kind: RefKind,
        context: impl FnOnce() -> String,
    ) {
        let mut at = self.references.len();
        if self.limit == Some(at) {
            if self.omitted.is_none() {
                sort(&mut self.references);
            }
            let omitted = self.omitted.get_or_insert_with(Default::default);
            let rank = key(Some(kind), path, line);
            let insert = self
                .references
                .partition_point(|r| key(r.kind, &r.path, r.line) <= rank);
            if insert == at {
                omitted.record(path, Some(kind.rollup_name()));
                return;
            }
            let last = self.references.pop().unwrap();
            omitted.record(&last.path, last.rollup_kind());
            at = insert;
        }
        self.references.insert(
            at,
            SymbolReference {
                path: path.to_owned(),
                line,
                column,
                kind: Some(kind),
                context: Some(context()),
                confidence: None,
            },
        );
    }

    pub(super) fn merge(&mut self, mut other: Self) {
        if let Some(tail) = other.omitted {
            if let Some(own) = &mut self.omitted {
                own.merge(*tail);
            } else {
                self.omitted = Some(tail);
            }
        }
        self.append(&mut other.references);
    }

    pub(super) fn append(&mut self, other: &mut Vec<SymbolReference>) {
        if other.is_empty() {
            return;
        }
        self.references.append(other);
        if let Some(limit) = self.limit
            && self.references.len() > limit
        {
            sort(&mut self.references);
            let tail = self.omitted.get_or_insert_with(Default::default);
            for reference in self.references.drain(limit..) {
                tail.record(&reference.path, reference.rollup_kind());
            }
        }
    }

    pub(super) fn finish(&mut self) {
        sort(&mut self.references);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_definitions_replace_references_without_building_omitted_context() {
        let mut bucket = RefBucket::new(Some(2));
        for col in 0..2 {
            bucket.push("b.rs", 5, col, RefKind::Reference, || col.to_string());
        }
        for col in 2..10_000 {
            bucket.push("b.rs", 5, col, RefKind::Reference, || panic!("omitted"));
        }
        bucket.push("b.rs", 9, 3, RefKind::Definition, || "def".to_string());
        let mut other = RefBucket::new(Some(2));
        other.push("a.rs", 8, 1, RefKind::Reference, || "ref".to_string());
        bucket.merge(other);
        bucket.finish();
        assert_eq!(bucket.references[0].kind, Some(RefKind::Definition));
        assert_eq!(bucket.references[1].path, "a.rs");
        let tail = bucket.omitted.unwrap();
        assert_eq!(tail.total, 10_000);
        assert_eq!(tail.per_file["b.rs"], 10_000);
    }
}
