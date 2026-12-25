//! 検出 1 回の間、版のファイルの中身・構文木・索引を使い回す (Issue #863)。
//!
//! lib crate の版 ([`super::crates::CrateVersion`]) は用途ごとに作り、不透明な戻り値の比較 (`rust_opaque_return`) は
//! 同じファイルをもう一度読む。それぞれが読んで解析すると、大きい crate では同じファイルの解析を何度も繰り返す。
//! 差分に無いパスは旧新で同じ中身なので、旧新でも 1 つにまとめる。ここに置いた結果は読み直しと解析し直しを
//! 省くだけで、開くファイル・開く順・大きさの上限の数え方は版が決める。

use super::*;
use crate::engine::parse_budget::{ParseBudget, map_with_budget};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;

/// 開いたファイルの鍵 (パス・module の経路・`mod.rs` と同じ扱いか)。
pub(super) type FileKey = (String, Vec<String>, bool);

/// パスの中身を読む版。差分に無いパスは旧新で同じ中身。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Side {
    Both,
    Old,
    New,
}

/// 版のファイルの、読んだ中身・構文木と、開いた索引。
pub(crate) struct ParsedFiles<'a> {
    dir: &'a str,
    /// 差分の旧い版のパス。
    old: Rc<HashSet<String>>,
    /// 差分の新しい版のパス。
    new: Rc<HashSet<String>>,
    files: RefCell<HashMap<(Side, String), ParsedFile>>,
    /// 作業ツリーに無いと確かめた、差分に無いパス。
    missing: RefCell<HashSet<String>>,
    /// 構文エラーのファイルは None。
    indexes: RefCell<HashMap<(Side, FileKey), Option<File>>>,
}

impl Drop for ParsedFiles<'_> {
    fn drop(&mut self) {
        use rayon::prelude::*;

        // 大きい crate の構文木は、解放にも解析の数分の 1 の時間がかかる。索引を先に捨て、木を並列に解放する。
        self.indexes.get_mut().clear();
        let files = std::mem::take(self.files.get_mut());
        if files.len() > 1 {
            files.into_par_iter().for_each(drop);
        }
    }
}

/// 並列に開くファイル 1 つ。
struct Request {
    side: Side,
    key: FileKey,
    source: RequestSource,
}

enum RequestSource {
    Parsed(ParsedFile),
    Read(std::sync::Arc<Vec<u8>>),
    /// 作業ツリーから読む。
    Worktree,
}

impl<'a> ParsedFiles<'a> {
    /// `old`・`new` は差分の旧新のパス。
    pub(super) fn new(dir: &'a str, old: Rc<HashSet<String>>, new: Rc<HashSet<String>>) -> Self {
        Self {
            dir,
            old,
            new,
            files: RefCell::default(),
            missing: RefCell::default(),
            indexes: RefCell::default(),
        }
    }

    /// 作業ツリーのパス `path` の中身を、新しい版が読む側。差分で消した・移したパスは新しい版に無いので None。
    fn worktree_side(&self, path: &str) -> Option<Side> {
        match (self.old.contains(path), self.new.contains(path)) {
            (_, true) => Some(Side::New),
            (true, false) => None,
            (false, false) => Some(Side::Both),
        }
    }

    /// 作業ツリーのパス `path` の、解析済みの中身。
    pub(crate) fn worktree(&self, path: &str) -> Option<ParsedFile> {
        self.file(self.worktree_side(path)?, path)
    }

    /// base のパス `path` の、解析済みの中身。
    pub(crate) fn base(&self, path: &str) -> Option<ParsedFile> {
        self.old
            .contains(path)
            .then(|| self.file(Side::Old, path))
            .flatten()
    }

    /// 作業ツリーのパス `path` を解析した結果を覚える。
    pub(crate) fn keep_worktree(&self, path: &str, file: &ParsedFile) {
        if let Some(side) = self.worktree_side(path) {
            self.keep(side, path, file);
        }
    }

    /// base のパス `path` を解析した結果を覚える (差分に無いパスは作業ツリーの中身を読むので、覚えない)。
    pub(crate) fn keep_base(&self, path: &str, file: &ParsedFile) {
        if self.old.contains(path) {
            self.keep(Side::Old, path, file);
        }
    }

    /// パス `path` の中身と構文木を忘れる。
    pub(crate) fn forget(&self, path: &str) {
        let mut files = self.files.borrow_mut();
        for side in [Side::Both, Side::Old, Side::New] {
            files.remove(&(side, path.to_owned()));
        }
    }

    fn keep(&self, side: Side, path: &str, file: &ParsedFile) {
        self.files
            .borrow_mut()
            .insert((side, path.to_owned()), file.clone());
    }

    /// 解析済みの中身。
    pub(super) fn file(&self, side: Side, path: &str) -> Option<ParsedFile> {
        self.files.borrow().get(&(side, path.to_owned())).cloned()
    }

    /// パスの有無 (まだ確かめていなければ None)。
    pub(super) fn exists(&self, side: Side, path: &str) -> Option<bool> {
        if self.files.borrow().contains_key(&(side, path.to_owned())) {
            return Some(true);
        }
        (side == Side::Both && self.missing.borrow().contains(path)).then_some(false)
    }

    /// 読んだ中身 `source` を解析して覚える。
    pub(super) fn parse(&self, side: Side, path: &str, source: Vec<u8>) -> ParsedFile {
        let file = ParsedFile::parse(std::sync::Arc::new(source));
        self.keep(side, path, &file);
        file
    }

    /// 中身 `file` を鍵 `key` のファイルとして開いた索引 (構文エラーなら None)。
    pub(super) fn index(&self, side: Side, key: &FileKey, file: &ParsedFile) -> Option<File> {
        if let Some(known) = self.indexes.borrow().get(&(side, key.clone())) {
            return known.clone();
        }
        let index = open(file, key).map(Rc::new);
        self.indexes
            .borrow_mut()
            .insert((side, key.clone()), index.clone());
        index
    }

    /// `mod` の宣言ごとの置き場の候補 `declarations` を並列に開き、候補が 1 つだけあるものの索引を返す。`read` は差分の
    /// 中のパスを読む (作業ツリーのほかのパスは並列に読む)。
    pub(super) fn open_all(
        &self,
        declarations: Vec<Vec<(Side, FileKey)>>,
        read: impl Fn(&str) -> Option<Vec<u8>>,
    ) -> Vec<File> {
        // 予算は同時に解析する量だけを決め、結果を変えない。
        let budget = ParseBudget::from_env().unwrap_or_default();
        let mut requests = Vec::new();
        for (side, key) in declarations.iter().flatten() {
            if self.indexes.borrow().contains_key(&(*side, key.clone()))
                || self.exists(*side, &key.0) == Some(false)
            {
                continue;
            }
            let source = match (self.file(*side, &key.0), side) {
                (Some(file), _) => RequestSource::Parsed(file),
                (None, Side::Both) => RequestSource::Worktree,
                (None, Side::Old | Side::New) => match read(&key.0) {
                    Some(source) => RequestSource::Read(std::sync::Arc::new(source)),
                    None => continue,
                },
            };
            requests.push(Request {
                side: *side,
                key: key.clone(),
                source,
            });
        }
        let dir = self.dir;
        let size = |request: &Request| match &request.source {
            RequestSource::Parsed(file) => file.source.len() as u64,
            RequestSource::Read(source) => source.len() as u64,
            RequestSource::Worktree => std::fs::metadata(Path::new(dir).join(&request.key.0))
                .map_or(0, |metadata| metadata.len()),
        };
        let opened = map_with_budget(&requests, budget, size, |request| {
            let file = match &request.source {
                RequestSource::Parsed(file) => file.clone(),
                RequestSource::Read(source) => ParsedFile::parse(source.clone()),
                RequestSource::Worktree => {
                    let source = super::super::source_pair::load_new_source(dir, &request.key.0)?;
                    ParsedFile::parse(std::sync::Arc::new(source.to_vec()))
                }
            };
            let index = open(&file, &request.key);
            Some((file, index))
        });
        // 失敗しても、版が 1 つずつ開き直す。
        let Ok(opened) = opened else {
            return Vec::new();
        };
        for (request, opened) in requests.into_iter().zip(opened) {
            match opened {
                Some((file, index)) => {
                    self.keep(request.side, &request.key.0, &file);
                    self.indexes
                        .borrow_mut()
                        .insert((request.side, request.key), index.map(Rc::new));
                }
                // `.rs` のほかは、部分展開した木に無いだけのことがある (版が読み直す)。
                None if request.key.0.ends_with(".rs") => {
                    self.missing.borrow_mut().insert(request.key.0);
                }
                None => {}
            }
        }
        let indexes = self.indexes.borrow();
        declarations
            .into_iter()
            .filter_map(|places| {
                let mut found = places.into_iter().filter_map(|place| indexes.get(&place));
                let index = found.next()?;
                found.next().is_none().then(|| index.clone())?
            })
            .collect()
    }
}

/// 中身 `file` を、鍵 `key` のファイルとして開く。
fn open(file: &ParsedFile, (path, module, mod_rs): &FileKey) -> Option<DependencyIndex> {
    DependencyIndex::of_parsed(file, path, Some(module.clone()), *mod_rs)
}
