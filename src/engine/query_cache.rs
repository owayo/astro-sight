//! tree-sitter Query のプロセス内キャッシュ。
//!
//! `Query::new` は文法サイズに比例するパターン解析 (`ts_query__perform_analysis`) を
//! 伴い、TypeScript 級の文法ではファイルの parse 本体より数倍重い (実測: `symbols --dir`
//! のプロファイルでクエリコンパイルがパースの約 7 倍)。クエリ文字列は言語毎に固定の
//! built-in が大半のため、(LangId, クエリ文字列) 単位でコンパイル結果をプロセス内で
//! 共有する。tree-sitter 0.26 の `Query` は Send + Sync (ビルド後 immutable) なので
//! Arc で全スレッド共有できる。`QueryCursor` は状態を持つため共有せず従来どおり
//! 呼び出し毎に作る。

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, LazyLock, Mutex, RwLock};

use lru::LruCache;
use tree_sitter::Query;

use crate::language::LangId;

const MAX_CACHED_QUERIES: usize = 512;
// 組み込みは言語ごとのシンボル・import と JS/TS の生存判定用で数十件。カスタムの入れ替えから守る。
const BUILTIN_CAPACITY: usize = 128;

type PerLangQueries = HashMap<String, Arc<Query>>;
static BUILTINS: LazyLock<RwLock<HashMap<LangId, PerLangQueries>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

type CustomQueries = LruCache<(LangId, String), Arc<Query>>;
static CUSTOM: LazyLock<Mutex<CustomQueries>> = LazyLock::new(|| {
    let capacity = NonZeroUsize::new(MAX_CACHED_QUERIES - BUILTIN_CAPACITY).unwrap();
    Mutex::new(LruCache::new(capacity))
});

type PendingQuery = Arc<Mutex<Option<Arc<Query>>>>;
type PendingQueries = HashMap<(LangId, String), PendingQuery>;
static PENDING: LazyLock<Mutex<PendingQueries>> = LazyLock::new(Mutex::default);

fn get_or_compile(
    lang_id: LangId,
    query_src: &str,
    lookup: impl Fn() -> Option<Arc<Query>>,
    store: impl FnOnce(&Arc<Query>),
) -> Result<Arc<Query>, tree_sitter::QueryError> {
    if let Some(query) = lookup() {
        return Ok(query);
    }
    #[cfg(test)]
    tests::after_miss();

    // コンパイル中のキーだけを共有する。失敗しても LRU の既存エントリを追い出さない。
    let key = (lang_id, query_src.to_owned());
    let slot = {
        let mut pending = PENDING.lock().expect("query cache poisoned");
        Arc::clone(pending.entry(key.clone()).or_default())
    };
    let result = {
        let mut current = slot.lock().expect("query slot poisoned");
        // 初回の検索とスロットの確保の間に登録済みになった場合も拾う。
        if let Some(query) = lookup() {
            Ok(query)
        } else {
            let query = current.clone().map_or_else(
                || {
                    #[cfg(test)]
                    tests::COMPILES.set(tests::COMPILES.get() + 1);
                    Query::new(&lang_id.ts_language(), query_src).map(Arc::new)
                },
                Ok,
            );
            if let Ok(query) = &query {
                store(query);
                *current = Some(Arc::clone(query));
            }
            query
        }
    };
    // この呼び出しと表のほかに待ち手がなければ、スロットを解放する。
    let mut pending = PENDING.lock().expect("query cache poisoned");
    if Arc::strong_count(&slot) == 2 {
        pending.remove(&key);
    }
    drop(slot);
    result
}

/// 固定の組み込みクエリは、並列走査中も読み取りロックだけで再利用する。
pub(crate) fn builtin_query(
    lang_id: LangId,
    query_src: &str,
) -> Result<Arc<Query>, tree_sitter::QueryError> {
    get_or_compile(
        lang_id,
        query_src,
        || {
            BUILTINS
                .read()
                .expect("query cache poisoned")
                .get(&lang_id)?
                .get(query_src)
                .cloned()
        },
        |query| {
            let mut cache = BUILTINS.write().expect("query cache poisoned");
            if cache.values().map(HashMap::len).sum::<usize>() < BUILTIN_CAPACITY {
                cache
                    .entry(lang_id)
                    .or_default()
                    .insert(query_src.to_owned(), Arc::clone(query));
            }
        },
    )
}

/// `symbols --query` と lint のカスタムクエリを言語ごとに区別し、最近使ったものを残す。
/// lexer-only 言語は呼び出し元で除く。
pub fn cached_query(
    lang_id: LangId,
    query_src: &str,
) -> Result<Arc<Query>, tree_sitter::QueryError> {
    custom_query(&CUSTOM, lang_id, query_src)
}

fn custom_query(
    cache: &Mutex<CustomQueries>,
    lang_id: LangId,
    query_src: &str,
) -> Result<Arc<Query>, tree_sitter::QueryError> {
    let key = (lang_id, query_src.to_owned());
    get_or_compile(
        lang_id,
        query_src,
        || {
            cache
                .lock()
                .expect("query cache poisoned")
                .get(&key)
                .cloned()
        },
        |query| {
            cache
                .lock()
                .expect("query cache poisoned")
                .put(key.clone(), Arc::clone(query));
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, OnceCell};
    use std::sync::Barrier;

    thread_local! {
        static MISS_BARRIER: OnceCell<Arc<Barrier>> = const { OnceCell::new() };
        pub(super) static COMPILES: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn after_miss() {
        MISS_BARRIER.with(|slot| {
            if let Some(barrier) = slot.get() {
                barrier.wait();
            }
        });
    }

    /// 同一 (lang, query) は同一 Arc を返し、再コンパイルしない。
    #[test]
    fn cached_query_returns_shared_instance() {
        let src = "(function_item name: (identifier) @function.name)";
        let a = cached_query(LangId::Rust, src).expect("compile");
        let b = cached_query(LangId::Rust, src).expect("compile");
        assert!(Arc::ptr_eq(&a, &b));
    }

    /// 言語が違えば別エントリになる (同一クエリ文字列でも混線しない)。
    #[test]
    fn cached_query_is_keyed_by_language() {
        let src = "(identifier) @c";
        let rust = cached_query(LangId::Rust, src).expect("compile rust");
        let python = cached_query(LangId::Python, src).expect("compile python");
        assert!(!Arc::ptr_eq(&rust, &python));
    }

    /// 不正クエリはキャッシュされずエラーを返す。
    #[test]
    fn cached_query_propagates_compile_errors() {
        for get in [builtin_query, cached_query] {
            let before = COMPILES.get();
            for _ in 0..2 {
                assert!(get(LangId::Rust, "(nonexistent_node_kind) @x").is_err());
            }
            assert_eq!(COMPILES.get() - before, 2);
        }
    }

    #[test]
    fn cached_query_reuses_new_and_frequent_queries_after_saturation() {
        let cache = Mutex::new(CustomQueries::new(NonZeroUsize::new(2).unwrap()));
        let get = |src| custom_query(&cache, LangId::Python, src).unwrap();
        let frequent = get("(identifier) @frequent");
        let old = get("(identifier) @old");
        assert!(custom_query(&cache, LangId::Python, "(nonexistent_node_kind) @x").is_err());
        assert!(Arc::ptr_eq(&frequent, &get("(identifier) @frequent")));
        let new = get("(identifier) @new");
        assert!(Arc::ptr_eq(&new, &get("(identifier) @new")));
        assert!(Arc::ptr_eq(&frequent, &get("(identifier) @frequent")));
        assert!(!Arc::ptr_eq(&old, &get("(identifier) @old")));
        assert_eq!(old.capture_names(), &["old"]);
        assert_eq!(cache.lock().unwrap().len(), 2);
    }

    #[test]
    fn builtin_queries_do_not_take_custom_slots() {
        let lang = LangId::Python;
        let src = "(identifier) @builtin";
        let builtin = builtin_query(lang, src).unwrap();
        let hit = builtin_query(lang, src).unwrap();
        assert!(Arc::ptr_eq(&builtin, &hit));
        let cache = CUSTOM.lock().unwrap();
        assert!(!cache.contains(&(lang, src.to_owned())));
        assert_eq!(cache.cap().get() + BUILTIN_CAPACITY, MAX_CACHED_QUERIES);
    }

    #[test]
    fn concurrent_queries_share_the_first_compilation() {
        for get in [builtin_query, cached_query] {
            // 全員が初回の検索を終えるまでコンパイルを始めない。
            let barrier = Arc::new(Barrier::new(4));
            let workers = (0..4)
                .map(|_| {
                    let barrier = Arc::clone(&barrier);
                    std::thread::spawn(move || {
                        MISS_BARRIER.with(|slot| slot.set(barrier).unwrap());
                        let query = get(LangId::Python, "(identifier) @concurrent").unwrap();
                        (query, COMPILES.get())
                    })
                })
                .collect::<Vec<_>>();
            let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
            assert_eq!(results.iter().map(|r| r.1).sum::<usize>(), 1);
            assert!(results.iter().all(|r| Arc::ptr_eq(&r.0, &results[0].0)));
        }
    }
}
