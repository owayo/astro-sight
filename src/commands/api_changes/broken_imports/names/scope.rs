//! 名前の現れ方と、ファイルの取り込みから、指しうる修飾名を作る。

use std::collections::HashMap;

use super::Candidate;

/// 修飾に並べて読む名前の数。長く続く式は、名前空間の経路ではない。
pub(super) const MAX_NAMES: usize = 64;

/// 名前の現れた所。
pub(super) enum Place {
    /// 手元の宣言の名前。
    Declared,
    /// 値の属性・引数の名前など、名前空間の宣言を指さないもの。
    Value,
    /// 名前。修飾に書いた名前を持つ。
    Named(Vec<String>),
}

/// ファイルの取り込み。
#[derive(Default)]
pub(super) struct Imports {
    /// 手元の名前から、修飾名へ。
    pub(super) names: HashMap<String, String>,
    /// 中の名前をすべて取り込む名前空間と、その行。
    pub(super) spaces: Vec<(String, usize)>,
}

impl Imports {
    /// `left` で修飾した `name` が指しうるもの。`prefixes` は、囲む名前空間を内側から並べたもの。
    pub(super) fn candidates(
        &self,
        prefixes: &[String],
        left: &[String],
        name: &str,
    ) -> Vec<Candidate> {
        let first = left.first().map_or(name, String::as_str);
        if let Some(target) = self.names.get(first) {
            // 取り込んだ名前そのものは、取り込みの行で決まる。
            let rest = left.iter().skip(1).map(String::as_str);
            let mut path: Vec<&str> = std::iter::once(target.as_str()).chain(rest).collect();
            path.push(name);
            let full = path.join(".");
            let is_member = !left.is_empty();
            return is_member
                .then_some(Candidate { full, via: None })
                .into_iter()
                .collect();
        }
        let left = left.iter().map(String::as_str);
        let path = left.chain([name]).collect::<Vec<_>>().join(".");
        let own = prefixes.iter().map(|prefix| Candidate {
            full: format!("{prefix}{path}"),
            via: None,
        });
        let imported = self.spaces.iter().map(|(space, line)| Candidate {
            full: format!("{space}.{path}"),
            via: Some(*line),
        });
        own.chain(imported).collect()
    }
}

/// 囲む名前空間。
#[derive(Default)]
pub(super) struct Spaces {
    /// 本体の無い名前空間の宣言。
    pub(super) file: Vec<String>,
    /// 深さと、その名前。
    open: Vec<(usize, Vec<String>)>,
}

impl Spaces {
    /// 深さ `depth` に戻ったので、そこまでに終わったものを閉じる。
    pub(super) fn leave(&mut self, depth: usize) {
        while self.open.last().is_some_and(|(opened, _)| *opened >= depth) {
            self.open.pop();
        }
    }

    pub(super) fn enter(&mut self, depth: usize, names: Vec<String>) {
        self.open.push((depth, names));
    }

    /// 内側から並べた、囲む名前空間の接頭辞。`splits` なら、`a.b` と書いた 1 つの宣言を `a` にも分ける。
    pub(super) fn prefixes(&self, splits: bool) -> Vec<String> {
        let mut prefixes = vec![String::new()];
        let mut path = String::new();
        for names in std::iter::once(&self.file).chain(self.open.iter().map(|(_, names)| names)) {
            for (index, name) in names.iter().enumerate() {
                path.push_str(name);
                path.push('.');
                if splits || index + 1 == names.len() {
                    prefixes.push(path.clone());
                }
            }
        }
        prefixes.reverse();
        prefixes
    }
}
