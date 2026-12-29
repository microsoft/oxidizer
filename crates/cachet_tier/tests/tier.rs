// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for `CacheTier` trait default implementations.

use std::collections::HashMap;
use std::future::ready;
use std::sync::Mutex;

#[cfg(feature = "test-util")]
use cachet_tier::MockCache;
use cachet_tier::{CacheEntry, CacheTier, DynamicCache, Error, InsertOutcome, SizeErrorKind};

/// Minimal implementation that only provides required methods
struct MinimalCache<K, V> {
    data: Mutex<HashMap<K, CacheEntry<V>>>,
}

impl<K, V> MinimalCache<K, V> {
    fn new() -> Self {
        Self {
            data: Mutex::new(HashMap::new()),
        }
    }
}

impl<K, V> CacheTier<K, V> for MinimalCache<K, V>
where
    K: Clone + Eq + std::hash::Hash + Send + Sync,
    V: Clone + Send + Sync,
{
    fn get(&self, key: &K) -> impl Future<Output = Result<Option<CacheEntry<V>>, Error>> + Send {
        ready(Ok(self.data.lock().expect("lock poisoned").get(key).cloned()))
    }

    fn insert(&self, key: K, entry: CacheEntry<V>) -> impl Future<Output = Result<InsertOutcome, Error>> + Send {
        self.data.lock().expect("lock poisoned").insert(key, entry);
        ready(Ok(InsertOutcome::Accepted))
    }

    fn invalidate(&self, key: &K) -> impl Future<Output = Result<(), Error>> + Send {
        self.data.lock().expect("lock poisoned").remove(key);
        ready(Ok(()))
    }

    fn clear(&self) -> impl Future<Output = Result<(), Error>> + Send {
        self.data.lock().expect("lock poisoned").clear();
        ready(Ok(()))
    }
}

#[test]
fn minimal_cachet_get_miss() {
    futures::executor::block_on(async {
        let cache = MinimalCache::<String, i32>::new();
        let result: Option<CacheEntry<i32>> = cache.get(&"key".to_string()).await.expect("error on get");
        assert!(result.is_none());
    });
}

#[test]
fn minimal_cachet_get_hit() {
    futures::executor::block_on(async {
        let cache = MinimalCache::<String, i32>::new();
        let outcome = cache.insert("key".to_string(), CacheEntry::new(42)).await.expect("error on insert");
        assert_eq!(outcome, InsertOutcome::Accepted);
        let result: Option<CacheEntry<i32>> = cache.get(&"key".to_string()).await.expect("error on get");
        assert!(result.is_some());
        assert_eq!(*result.unwrap().value(), 42);
    });
}

#[test]
fn insert_returns_accepted() {
    futures::executor::block_on(async {
        let cache = MinimalCache::<String, i32>::new();
        let outcome = cache.insert("key".to_string(), CacheEntry::new(42)).await.expect("error on insert");
        assert_eq!(outcome, InsertOutcome::Accepted);
        let result: Option<CacheEntry<i32>> = cache.get(&"key".to_string()).await.expect("error on get");
        assert!(result.is_some());
    });
}

#[test]
fn default_invalidate_returns_ok() {
    futures::executor::block_on(async {
        let cache = MinimalCache::<String, i32>::new();

        // Should return Ok even for nonexistent keys
        let _: () = cache.invalidate(&"nonexistent".to_string()).await.unwrap();

        // Should return Ok for existing keys
        let _ = cache.insert("key".to_string(), CacheEntry::new(42)).await.expect("error on insert");
        let _: () = cache.invalidate(&"key".to_string()).await.unwrap();
    });
}

#[test]
fn default_clear_returns_ok() {
    futures::executor::block_on(async {
        let cache = MinimalCache::<String, i32>::new();

        // Should return Ok for empty cache
        let _: () = cache.clear().await.unwrap();

        // Should return Ok even with entries
        let _ = cache.insert("key".to_string(), CacheEntry::new(42)).await.expect("error on insert");
        let _: () = cache.clear().await.unwrap();
    });
}

#[test]
fn default_len_returns_unsupported() {
    futures::executor::block_on(async {
        let cache: MinimalCache<String, i32> = MinimalCache::new();
        let err = cache.len().await.unwrap_err();
        assert_eq!(err.kind, SizeErrorKind::Unsupported);
    });
}

#[test]
fn default_is_empty_returns_unsupported_when_len_unsupported() {
    futures::executor::block_on(async {
        let cache: MinimalCache<String, i32> = MinimalCache::new();
        let err = cache.is_empty().await.unwrap_err();
        assert_eq!(err.kind, SizeErrorKind::Unsupported);
    });
}

#[test]
#[cfg(feature = "test-util")]
fn is_empty_returns_true_for_empty_cache() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::new();
        assert!(cache.is_empty().await.unwrap());
    });
}

#[test]
#[cfg(feature = "test-util")]
fn is_empty_returns_false_after_insert() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::new();
        cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();
        assert!(!cache.is_empty().await.unwrap());
    });
}

// MockCache tests

#[test]
#[cfg(feature = "test-util")]
fn mock_cache_len_empty() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::new();
        assert_eq!(cache.len().await.unwrap(), 0);
    });
}

#[test]
#[cfg(feature = "test-util")]
fn mock_cache_len_after_multiple_inserts() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::new();
        cache.insert("a".to_string(), CacheEntry::new(1)).await.unwrap();
        cache.insert("b".to_string(), CacheEntry::new(2)).await.unwrap();
        assert_eq!(cache.len().await.unwrap(), 2);
    });
}

#[test]
#[cfg(feature = "test-util")]
fn mock_cache_len_after_insert() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::new();
        cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();
        assert_eq!(cache.len().await.unwrap(), 1);
    });
}

#[test]
#[cfg(feature = "test-util")]
fn mock_cache_entry_count() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::new();
        assert_eq!(cache.entry_count(), 0);

        cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();
        assert_eq!(cache.entry_count(), 1);
    });
}

#[test]
#[cfg(feature = "test-util")]
fn mock_cache_contains_key() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::new();
        assert!(!cache.contains_key(&"key".to_string()));

        cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();
        assert!(cache.contains_key(&"key".to_string()));
    });
}

#[test]
#[cfg(feature = "test-util")]
fn mock_cache_clear_failures() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::new();
        cache.fail_when(|_| true);
        cache.get(&"key".to_string()).await.unwrap_err();

        cache.clear_failures();
        cache.get(&"key".to_string()).await.unwrap();
    });
}

#[test]
#[cfg(feature = "test-util")]
fn mock_cache_operations_recording() {
    futures::executor::block_on(async {
        use cachet_tier::CacheOp;

        let cache = MockCache::<String, i32>::new();
        cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();
        cache.get(&"key".to_string()).await.unwrap();

        let ops = cache.operations();
        assert_eq!(ops.len(), 2);
        assert!(matches!(&ops[0], CacheOp::Insert { .. }));
        assert!(matches!(&ops[1], CacheOp::Get(_)));

        cache.clear_operations();
        assert!(cache.operations().is_empty());
    });
}

#[test]
#[cfg(feature = "test-util")]
fn mock_cache_debug_contains_name() {
    let cache = MockCache::<String, i32>::new();
    let debug = format!("{cache:?}");
    assert!(debug.contains("MockCache"));
}

#[test]
#[cfg(feature = "test-util")]
fn mock_cache_clone_shares_state() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::new();
        cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

        let cloned = cache.clone();
        let entry = cloned.get(&"key".to_string()).await.unwrap().unwrap();
        assert_eq!(*entry.value(), 42);
    });
}

#[test]
#[cfg(feature = "test-util")]
fn mock_cache_default_creates_empty() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::default();
        assert_eq!(cache.len().await.unwrap(), 0);
    });
}

#[test]
#[cfg(feature = "test-util")]
fn mock_cache_with_data_prepopulates() {
    futures::executor::block_on(async {
        let mut data = HashMap::new();
        data.insert("key".to_string(), CacheEntry::new(42));
        let cache = MockCache::with_data(data);
        let entry = cache.get(&"key".to_string()).await.unwrap().unwrap();
        assert_eq!(*entry.value(), 42);
    });
}

#[test]
#[cfg(feature = "test-util")]
fn mock_cache_invalidate_removes_entry() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::new();
        cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();
        assert!(cache.contains_key(&"key".to_string()));

        cache.invalidate(&"key".to_string()).await.unwrap();
        assert!(!cache.contains_key(&"key".to_string()));
    });
}

#[test]
#[cfg(feature = "test-util")]
fn mock_cache_clear_removes_all() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::new();
        cache.insert("a".to_string(), CacheEntry::new(1)).await.unwrap();
        cache.insert("b".to_string(), CacheEntry::new(2)).await.unwrap();
        assert_eq!(cache.entry_count(), 2);

        cache.clear().await.unwrap();
        assert_eq!(cache.entry_count(), 0);
    });
}

// DynamicCache tests

#[test]
#[cfg(feature = "test-util")]
fn dynamic_cache_debug() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::new();
        let dynamic = DynamicCache::new(cache);
        let debug = format!("{dynamic:?}");
        assert!(debug.contains("DynamicCache"));
    });
}

#[test]
#[cfg(feature = "test-util")]
fn dynamic_cache_clone_shares_state() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::new();
        let dynamic = DynamicCache::new(cache);
        let clone = dynamic.clone();

        dynamic.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

        let entry = clone.get(&"key".to_string()).await.unwrap().unwrap();
        assert_eq!(*entry.value(), 42);
    });
}

#[test]
#[cfg(feature = "test-util")]
fn dynamic_cache_invalidate() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::new();
        let dynamic = DynamicCache::new(cache);

        dynamic.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();
        dynamic.invalidate(&"key".to_string()).await.unwrap();

        assert!(dynamic.get(&"key".to_string()).await.unwrap().is_none());
    });
}

#[test]
#[cfg(feature = "test-util")]
fn dynamic_cache_clear() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::new();
        let dynamic = DynamicCache::new(cache);

        dynamic.insert("a".to_string(), CacheEntry::new(1)).await.unwrap();
        dynamic.insert("b".to_string(), CacheEntry::new(2)).await.unwrap();

        dynamic.clear().await.unwrap();

        assert!(dynamic.get(&"a".to_string()).await.unwrap().is_none());
        assert!(dynamic.get(&"b".to_string()).await.unwrap().is_none());
    });
}

#[test]
#[cfg(feature = "test-util")]
fn dynamic_cache_len() {
    futures::executor::block_on(async {
        let cache = MockCache::<String, i32>::new();
        let dynamic = DynamicCache::new(cache);

        assert_eq!(dynamic.len().await.unwrap(), 0);
        dynamic.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();
        assert_eq!(dynamic.len().await.unwrap(), 1);
    });
}
