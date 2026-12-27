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

/// 固定の組み込みクエリは、並列走査中も読み取りロックだけで再利用する。
pub(crate) fn builtin_query(
    lang_id: LangId,
    query_src: &str,
) -> Result<Arc<Query>, tree_sitter::QueryError> {
    if let Some(query) = BUILTINS
        .read()
        .expect("query cache poisoned")
        .get(&lang_id)
        .and_then(|per_lang| per_lang.get(query_src))
    {
        return Ok(Arc::clone(query));
    }

    let query = Arc::new(Query::new(&lang_id.ts_language(), query_src)?);

    let mut cache = BUILTINS.write().expect("query cache poisoned");
    let total: usize = cache.values().map(HashMap::len).sum();
    if total >= BUILTIN_CAPACITY {
        return Ok(query);
    }
    let entry = cache.entry(lang_id).or_default();
    Ok(Arc::clone(
        entry.entry(query_src.to_owned()).or_insert(query),
    ))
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
    if let Some(query) = cache.lock().expect("query cache poisoned").get(&key) {
        return Ok(Arc::clone(query));
    }

    // 重いコンパイルはロック外で行い、並行して登録された場合は先着の結果を共有する。
    let query = Arc::new(Query::new(&lang_id.ts_language(), query_src)?);
    let mut cache = cache.lock().expect("query cache poisoned");
    Ok(Arc::clone(cache.get_or_insert(key, || query)))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(cached_query(LangId::Rust, "(nonexistent_node_kind) @x").is_err());
    }

    #[test]
    fn cached_query_reuses_new_and_frequent_queries_after_saturation() {
        let cache = Mutex::new(CustomQueries::new(NonZeroUsize::new(2).unwrap()));
        let get = |src| custom_query(&cache, LangId::Python, src).unwrap();
        let frequent = get("(identifier) @frequent");
        let old = get("(identifier) @old");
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
        let barrier = std::sync::Barrier::new(5);
        std::thread::scope(|scope| {
            let workers = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        cached_query(LangId::Python, "(identifier) @concurrent").unwrap()
                    })
                })
                .collect::<Vec<_>>();
            barrier.wait();
            let expected = cached_query(LangId::Python, "(identifier) @concurrent").unwrap();
            for worker in workers {
                assert!(Arc::ptr_eq(&expected, &worker.join().unwrap()));
            }
        });
    }
}
