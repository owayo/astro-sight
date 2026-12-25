//! 変数の名前が見える範囲。

use std::cmp::Reverse;
use std::ops::Range;

/// 宣言した名前が指すもの。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Bound {
    Variable,
    /// 変えた関数を入れた変数か、関数そのものかもしれない。
    Unknown,
}

/// 1 つの名前が見える範囲 (どれもバイト位置) と、宣言した値。範囲どうしは、入れ子になるか、重ならない。
pub(crate) struct NameRanges<T>(Vec<Span<T>>);

struct Span<T> {
    range: Range<usize>,
    bound: T,
    /// すぐ外側の範囲の番号。
    outer: Option<usize>,
}

impl<T> Default for NameRanges<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: Copy + Ord> NameRanges<T> {
    pub(crate) fn add(&mut self, range: Range<usize>, bound: T) {
        self.0.push(Span {
            range,
            bound,
            outer: None,
        });
    }

    /// [`Self::bound`] の前に、1 度だけ呼ぶ。同じ範囲の宣言は、大きい方を内側とみなす。
    pub(crate) fn sort(&mut self) {
        self.0
            .sort_unstable_by_key(|span| (span.range.start, Reverse(span.range.end), span.bound));
        let mut open: Vec<usize> = Vec::new();
        for index in 0..self.0.len() {
            let start = self.0[index].range.start;
            while open
                .last()
                .is_some_and(|&last| self.0[last].range.end <= start)
            {
                open.pop();
            }
            self.0[index].outer = open.last().copied();
            open.push(index);
        }
    }

    /// `at` の名前が指す、`from` 以降に始まった範囲のいちばん内側の宣言。
    pub(crate) fn bound(&self, from: usize, at: usize) -> Option<T> {
        let started = self.0.partition_point(|span| span.range.start <= at);
        let mut next = started.checked_sub(1);
        while let Some(span) = next.map(|index| &self.0[index]) {
            if at < span.range.end {
                return (span.range.start >= from).then_some(span.bound);
            }
            next = span.outer;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_innermost_declaration_decides() {
        let mut ranges = NameRanges::default();
        for (range, bound) in [
            (40..60, Bound::Variable),
            (10..100, Bound::Variable),
            (20..30, Bound::Unknown),
            (22..25, Bound::Variable),
            (40..60, Bound::Unknown),
        ] {
            ranges.add(range, bound);
        }
        ranges.sort();
        let variable = Some(Bound::Variable);
        let unknown = Some(Bound::Unknown);
        for (from, at, expected) in [
            (0, 9, None),
            (0, 10, variable),
            (0, 20, unknown),
            (0, 22, variable),
            (0, 25, unknown),
            (0, 30, variable),
            (0, 50, unknown),
            (0, 60, variable),
            (0, 100, None),
            // 外側の範囲は、途中から見えなくなる。
            (15, 35, None),
            (15, 24, variable),
        ] {
            assert_eq!(ranges.bound(from, at), expected, "{from} {at}");
        }
    }
}
