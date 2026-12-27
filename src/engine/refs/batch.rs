//! 参照検索のファイル別・ワーカー別の集計。名前の番号は入力順のまま扱う。

use super::RefBucket;
use std::collections::HashMap;

pub(super) trait BucketStore {
    fn bucket(&mut self, index: usize) -> &mut RefBucket;
}

impl BucketStore for [RefBucket] {
    fn bucket(&mut self, index: usize) -> &mut RefBucket {
        &mut self[index]
    }
}

#[derive(Default)]
pub(super) enum BatchBuckets {
    #[default]
    Empty,
    Sparse {
        limit: Option<usize>,
        hits: HashMap<usize, RefBucket>,
    },
    Dense(Vec<RefBucket>),
}

impl BatchBuckets {
    pub(super) fn new(names: usize, candidates: usize, limit: Option<usize>) -> Self {
        if candidates == 0 {
            Self::Empty
        } else if candidates > names / 2 {
            // 大半の名前が候補なら、ヒットのたびにハッシュを引かない。
            Self::Dense(vec![RefBucket::new(limit); names])
        } else {
            Self::Sparse {
                limit,
                hits: HashMap::new(),
            }
        }
    }

    pub(super) fn merge(&mut self, other: Self) {
        if matches!(self, Self::Empty) {
            *self = other;
            return;
        }
        match other {
            Self::Empty => {}
            Self::Sparse { hits, .. } => {
                for (index, bucket) in hits {
                    self.bucket(index).merge(bucket);
                }
            }
            Self::Dense(buckets) => {
                if let Self::Sparse { limit, hits } = self {
                    let mut dense = vec![RefBucket::new(*limit); buckets.len()];
                    for (index, bucket) in hits.drain() {
                        dense[index] = bucket;
                    }
                    *self = Self::Dense(dense);
                }
                for (index, bucket) in buckets.into_iter().enumerate() {
                    self.bucket(index).merge(bucket);
                }
            }
        }
    }

    /// 名前の並びを要求する呼び出し側に渡す直前だけ、入力順に並べる。
    pub(super) fn into_ordered(self, names: usize, limit: Option<usize>) -> Vec<RefBucket> {
        if let Self::Dense(buckets) = self {
            return buckets;
        }
        let mut buckets = vec![RefBucket::new(limit); names];
        if let Self::Sparse { hits, .. } = self {
            for (index, bucket) in hits {
                buckets[index] = bucket;
            }
        }
        buckets
    }
}

impl BucketStore for BatchBuckets {
    fn bucket(&mut self, index: usize) -> &mut RefBucket {
        match self {
            Self::Empty => unreachable!("no matching names"),
            Self::Dense(buckets) => &mut buckets[index],
            Self::Sparse { limit, hits } => {
                hits.entry(index).or_insert_with(|| RefBucket::new(*limit))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::reference::RefKind;

    #[test]
    fn empty_sparse_and_dense_merges_keep_original_indices_and_omissions() {
        let mut all = BatchBuckets::default();
        all.merge(BatchBuckets::new(10_000, 0, None));
        assert!(matches!(all, BatchBuckets::Empty));

        let mut sparse = BatchBuckets::new(10_000, 2, Some(1));
        sparse
            .bucket(9999)
            .push("b.rs", 1, 0, RefKind::Reference, String::new);
        all.merge(sparse);
        assert!(matches!(&all, BatchBuckets::Sparse { hits, .. } if hits.len() == 1));
        let mut dense = BatchBuckets::new(10_000, 10_000, Some(1));
        assert!(matches!(dense, BatchBuckets::Dense(_)));
        dense
            .bucket(9999)
            .push("c.rs", 2, 0, RefKind::Definition, String::new);
        all.merge(dense);
        let mut sparse = BatchBuckets::new(10_000, 1, Some(1));
        sparse
            .bucket(0)
            .push("a.rs", 0, 0, RefKind::Reference, String::new);
        all.merge(sparse);
        let ordered = all.into_ordered(10_000, Some(1));
        assert_eq!(ordered[0].references[0].path, "a.rs");
        assert_eq!(ordered[9999].references[0].path, "c.rs");
        assert_eq!(ordered[9999].omitted.as_ref().unwrap().total, 1);
    }
}
